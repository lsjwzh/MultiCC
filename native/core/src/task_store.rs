//! 任务仓储：连接、事务、JSON、派生索引与缓存失效均由 Rust 持有。
use crate::task_domain::MAX_TASKS_PER_DIRECTORY;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[cfg(unix)]
type StoreIdentity = (u64, u64);
#[cfg(not(unix))]
type StoreIdentity = ();

fn store_identity(file: &Path) -> Option<StoreIdentity> {
    let meta = std::fs::metadata(file).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some((meta.dev(), meta.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        None
    }
}

#[cfg(unix)]
fn initialized_stores() -> &'static std::sync::Mutex<HashSet<StoreIdentity>> {
    static INIT: std::sync::OnceLock<std::sync::Mutex<HashSet<StoreIdentity>>> =
        std::sync::OnceLock::new();
    INIT.get_or_init(|| std::sync::Mutex::new(HashSet::new()))
}

struct PooledReader {
    #[cfg_attr(not(unix), allow(dead_code))]
    identity: StoreIdentity,
    store: TaskStore,
}

#[cfg(unix)]
const MAX_POOLED_READERS_PER_PATH: usize = 4;
#[cfg(unix)]
const MAX_POOLED_READERS_TOTAL: usize = 16;

#[cfg(unix)]
fn task_reader_pool() -> &'static std::sync::Mutex<HashMap<PathBuf, Vec<PooledReader>>> {
    static POOL: std::sync::OnceLock<std::sync::Mutex<HashMap<PathBuf, Vec<PooledReader>>>> =
        std::sync::OnceLock::new();
    POOL.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

#[cfg(unix)]
fn take_pooled_reader(file: &Path, identity: StoreIdentity) -> Option<PooledReader> {
    let mut map = task_reader_pool().lock().ok()?;
    let matched = if let Some(bucket) = map.get_mut(file) {
        let mut found = None;
        while let Some(entry) = bucket.pop() {
            if entry.identity == identity {
                found = Some(entry);
                break;
            }
        }
        let empty = bucket.is_empty();
        (found, empty)
    } else {
        return None;
    };
    if matched.1 {
        map.remove(file);
    }
    matched.0
}

#[cfg(unix)]
fn return_pooled_reader(file: &Path, entry: PooledReader) {
    let Ok(mut map) = task_reader_pool().lock() else {
        return;
    };
    let total: usize = map.values().map(Vec::len).sum();
    if total >= MAX_POOLED_READERS_TOTAL {
        return;
    }
    let bucket = map.entry(file.to_path_buf()).or_default();
    if bucket.len() < MAX_POOLED_READERS_PER_PATH {
        bucket.push(entry);
    }
}
mod chat_delivery;
mod context;
mod delivery;
mod delivery_flow;
mod employee_assignment;
mod employee_assignment_projection;
mod employee_assignment_sync;
mod registry;
mod retention_activity;
mod rules;
mod schedule;
mod workspace_assignment;
mod workspace_permit;
type Result<T> = std::result::Result<T, String>;
/// v2：引用列 task_ref/receipt_ref（仓储写入时维护）+ 台账独立成类 + 上下文记录分层。
pub const SCHEMA_VERSION: i64 = 2;
pub const RELATION_KINDS: &[&str] = &["related", "group"];
fn items(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or(&[])
}
fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}
fn parse(s: &str) -> Result<Value> {
    crate::json_lenient::from_str(s).map_err(err)
}
fn text(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
struct Cached {
    epoch: String,
    token: u64,
    rows: Value,
}
// 整页权限判断用的内存映射（见 rules.rs access_batch），随 link/link-task/shell 的读数失效。
pub(crate) struct AccessMaps {
    epoch: String,
    links: HashMap<String, Value>,
    index: HashMap<String, Value>,
    pub(crate) shells: HashMap<String, Value>,
}
impl AccessMaps {
    // Some(link 行或 Null=否定缓存)；None=索引缺失或失效，交回 link_by_task。
    pub(crate) fn link_for(&self, task: &str) -> Option<Value> {
        let indexed = self.index.get(task)?;
        let link_id = text(&indexed["linkId"]);
        if link_id.is_empty() {
            return Some(Value::Null);
        }
        self.links.get(link_id).cloned()
    }
}
pub struct TaskStore {
    db: Option<Connection>,
    writes: HashMap<String, u64>,
    cache: HashMap<String, Cached>,
    sequence: u64,
    frames: Vec<String>,
    migration: Value,
    access: Option<AccessMaps>,
    fence_failures: HashSet<String>,
    progress: Option<Progress>,
}

// 迁移进度写在库旁的 <库>.migration.json（先写临时文件再改名），供启动期的「正在升级」
// 页面与启动器读取；只有阶段、计数和字节数，不含用户数据。同一阶段内最多 4 次/秒。
struct Progress {
    path: String,
    state: Value,
    written: u64,
}
impl Progress {
    fn write(&mut self) {
        self.state["updatedAt"] = json!(now());
        let tmp = format!("{}.tmp", self.path);
        if std::fs::write(&tmp, self.state.to_string()).is_ok() {
            let _ = std::fs::rename(&tmp, &self.path);
        }
        self.written = now();
    }
}
pub fn migration_progress_file(file: &str) -> String {
    format!("{file}.migration.json")
}
// 打开前的只读探测：库已存在、版本低于当前且有数据时才需要迁移。探测失败按「不需要」
// 处理，交给正式打开去报错。
pub fn migration_pending(file: &str) -> bool {
    use rusqlite::OpenFlags;
    if file == ":memory:" || !Path::new(file).exists() {
        return false;
    }
    let Ok(db) = Connection::open_with_flags(file, OpenFlags::SQLITE_OPEN_READ_ONLY) else {
        return false;
    };
    let _ = db.busy_timeout(Duration::from_millis(5000));
    let version: i64 = db
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap_or(SCHEMA_VERSION);
    version < SCHEMA_VERSION
        && db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='shell_records') AND EXISTS(SELECT 1 FROM shell_records)",
                [],
                |r| r.get::<_, bool>(0),
            )
            .unwrap_or(false)
}
// 同一库只留一份迁移前备份：之前被打断的那次留下的备份和半成品一律删掉（库还是旧版本、
// 迁移没提交，库本身就是最新的原样数据）。
fn remove_stale_backups(file: &str, from: i64) -> Result<()> {
    let path = Path::new(file);
    let dir = path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let prefix = format!(
        "{}.v{from}-backup-",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
    );
    for entry in std::fs::read_dir(dir).map_err(err)?.flatten() {
        if entry
            .file_name()
            .to_str()
            .is_some_and(|n| n.starts_with(&prefix))
        {
            std::fs::remove_file(entry.path()).map_err(err)?;
        }
    }
    Ok(())
}
impl TaskStore {
    fn with_connection(db: Connection) -> Self {
        Self {
            db: Some(db),
            writes: HashMap::new(),
            cache: HashMap::new(),
            sequence: 0,
            frames: vec![],
            migration: Value::Null,
            access: None,
            fence_failures: HashSet::new(),
            progress: None,
        }
    }

    pub fn open(file: &str) -> Result<Self> {
        let is_memory = file == ":memory:";
        if !is_memory {
            if let Some(p) = Path::new(file).parent() {
                std::fs::create_dir_all(p).map_err(err)?;
            }
        }
        #[cfg(unix)]
        let already_init = !is_memory
            && store_identity(Path::new(file)).is_some_and(|id| {
                initialized_stores()
                    .lock()
                    .is_ok_and(|set| set.contains(&id))
            });
        #[cfg(not(unix))]
        let already_init = false;
        let db = Connection::open(file).map_err(err)?;
        db.busy_timeout(Duration::from_millis(5000)).map_err(err)?;
        db.set_prepared_statement_cache_capacity(64);
        if already_init {
            return Ok(Self::with_connection(db));
        }
        let version: i64 = db
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .map_err(err)?;
        if version > SCHEMA_VERSION {
            return Err("unsupported task-shell schema".into());
        }
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; CREATE TABLE IF NOT EXISTS shell_records(kind TEXT NOT NULL,id TEXT NOT NULL,body TEXT NOT NULL,task_ref TEXT,receipt_ref TEXT,PRIMARY KEY(kind,id));").map_err(err)?;
        let mut store = Self::with_connection(db);
        if version < SCHEMA_VERSION {
            let result = store.migrate(file, version);
            if let Some(mut p) = store.progress.take() {
                match &result {
                    Ok(()) => {
                        let _ = std::fs::remove_file(&p.path);
                    }
                    Err(e) => {
                        p.state["phase"] = json!("failed");
                        p.state["error"] = json!(e);
                        p.write();
                    }
                }
            }
            result?;
        }
        store
            .db()?
            .execute_batch(
                "CREATE INDEX IF NOT EXISTS shell_records_writer_barrier_turn ON shell_records(json_extract(body, '$.turnId')) WHERE kind='task-first:writer-barrier';
                 CREATE INDEX IF NOT EXISTS shell_records_integration_run ON shell_records(json_extract(body, '$.runId')) WHERE kind='task-first:integration';
                 CREATE INDEX IF NOT EXISTS shell_records_separation_app_turn ON shell_records(json_extract(body, '$.turnId')) WHERE kind='task-first:separation-application';
                 CREATE INDEX IF NOT EXISTS shell_records_delivery_merge_session ON shell_records(json_extract(body, '$.sessionId')) WHERE kind='delivery:merge';",
            )
            .map_err(err)?;
        #[cfg(unix)]
        if !is_memory {
            use std::os::unix::fs::PermissionsExt;
            let backup = store.migration["backup"].as_str().map(|b| b.to_string());
            for path in ["", "-wal", "-shm"]
                .iter()
                .map(|suffix| format!("{file}{suffix}"))
                .chain(backup)
            {
                match std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
                    Ok(()) => (),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                    Err(e) => return Err(err(e)),
                }
            }
            if let Some(id) = store_identity(Path::new(file)) {
                if let Ok(mut set) = initialized_stores().lock() {
                    if set.len() >= 64 {
                        set.clear();
                    }
                    set.insert(id);
                }
            }
        }
        Ok(store)
    }

    /// Borrow a pooled thread-local read-only `TaskStore` snapshot for `file`
    /// inside a `BEGIN DEFERRED` transaction (always rolled back on return).
    /// Returns `Ok(None)` when `file` does not exist.
    pub fn with_pooled_reader<T>(
        file: &Path,
        read: impl FnOnce(&Self) -> Result<T>,
    ) -> Result<Option<T>> {
        if !file.try_exists().map_err(err)? {
            return Ok(None);
        }
        let identity = store_identity(file);
        #[cfg(unix)]
        let cached = identity.and_then(|id| take_pooled_reader(file, id));
        #[cfg(not(unix))]
        let cached: Option<PooledReader> = None;

        let entry = match cached {
            Some(entry) => entry,
            None => {
                let db =
                    Connection::open_with_flags(file, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                        .map_err(err)?;
                db.busy_timeout(Duration::from_millis(5000)).map_err(err)?;
                db.set_prepared_statement_cache_capacity(64);
                PooledReader {
                    identity: identity.unwrap_or_default(),
                    store: Self::with_connection(db),
                }
            }
        };
        let result = (|| {
            let db = entry.store.db()?;
            db.execute_batch("BEGIN DEFERRED").map_err(err)?;
            let out = read(&entry.store);
            let _ = db.execute_batch("ROLLBACK");
            out
        })();
        #[cfg(unix)]
        {
            // Only reuse healthy connections; drop errored/half-open handles
            // (e.g. EMFILE when lazily opening WAL) instead of caching them.
            if result.is_ok()
                && entry
                    .store
                    .db
                    .as_ref()
                    .is_some_and(Connection::is_autocommit)
                && identity.is_some()
            {
                return_pooled_reader(file, entry);
            }
        }
        result.map(Some)
    }

    /// Use one read snapshot for the shell, its links and any transcript
    /// attribution lookups performed by the caller. Neither reading an old
    /// database nor opening a chat socket runs a task-store migration.
    pub fn with_chat_scope<T>(
        file: &Path,
        shell_id: &str,
        session_id: &str,
        session_in_directory: impl Fn(&str, Option<&Value>) -> bool,
        read: impl FnOnce(&Self, Vec<String>) -> Result<T>,
    ) -> Result<T> {
        Self::validate_chat_shell_id(shell_id)?;
        Self::with_pooled_reader(file, |store| {
            let session_ids = store.chat_scope(shell_id, session_id, session_in_directory)?;
            read(store, session_ids)
        })?
        .ok_or_else(|| "shell_not_found".to_owned())
    }

    /// Resolve document task names from a single read-only snapshot. A fresh
    /// deployment has no task database until a shell is created.
    pub fn document_task_titles(
        file: &Path,
        ids: &HashSet<String>,
    ) -> Result<serde_json::Map<String, Value>> {
        let mut titles = serde_json::Map::new();
        if ids.is_empty() {
            return Ok(titles);
        }
        if let Some(found) = Self::with_pooled_reader(file, |store| {
            let mut out = serde_json::Map::new();
            for id in ids {
                let task = store.get("task", id)?;
                if let Some(title) = task["title"].as_str().filter(|s| !s.is_empty()) {
                    out.insert(id.clone(), Value::String(title.to_owned()));
                }
            }
            Ok(out)
        })? {
            titles = found;
        }
        Ok(titles)
    }

    pub fn document_session_task(file: &Path, session: &str) -> Result<Option<String>> {
        Ok(Self::with_pooled_reader(file, |store| {
            let task = store.chat_task_for_session(session)?;
            Ok(task["id"].as_str().map(str::to_owned))
        })?
        .flatten())
    }

    fn open_chat_reader(file: &Path) -> Result<Option<Self>> {
        if !file.try_exists().map_err(err)? {
            return Ok(None);
        }
        let db = Connection::open_with_flags(file, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(err)?;
        db.busy_timeout(Duration::from_millis(5000)).map_err(err)?;
        db.execute_batch("BEGIN DEFERRED").map_err(err)?;
        Ok(Some(Self::with_connection(db)))
    }

    fn validate_chat_shell_id(shell_id: &str) -> Result<()> {
        if shell_id.is_empty()
            || shell_id.len() > 160
            || !shell_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_.:-".contains(&byte))
        {
            return Err("invalid shellId".into());
        }
        Ok(())
    }

    fn chat_scope(
        &self,
        shell_id: &str,
        session_id: &str,
        session_in_directory: impl Fn(&str, Option<&Value>) -> bool,
    ) -> Result<Vec<String>> {
        Self::validate_chat_shell_id(shell_id)?;
        let shell = self.get("shell", shell_id)?;
        if shell.is_null() {
            return Err("shell_not_found".into());
        }
        let directory = shell.get("dirId");
        let mut session_ids = Vec::new();
        let mut seen = HashSet::new();
        let mut include = |id: &str| {
            if !id.is_empty() && session_in_directory(id, directory) && seen.insert(id.to_owned()) {
                session_ids.push(id.to_owned());
            }
        };
        let source = text(&shell["sourceSessionId"]);
        include(source);
        let prefix_lo = format!("{shell_id}:");
        let prefix_hi = format!("{shell_id};");
        let mut link_stmt = self
            .db()?
            .prepare_cached(
                "SELECT body FROM shell_records WHERE kind='link' AND id >= ?1 AND id < ?2",
            )
            .map_err(err)?;
        let linked: HashSet<String> = link_stmt
            .query_map([&prefix_lo, &prefix_hi], |row| row.get::<_, String>(0))
            .map_err(err)?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(err)?
            .into_iter()
            .filter_map(|body| {
                let link = parse(&body).ok()?;
                (link["shellId"] == shell_id)
                    .then(|| link["taskId"].as_str().map(ToOwned::to_owned))
                    .flatten()
            })
            .collect();
        let mut tasks = Vec::with_capacity(linked.len());
        let mut statement = self
            .db()?
            .prepare_cached("SELECT rowid,body FROM shell_records WHERE kind='task' AND id=?")
            .map_err(err)?;
        for id in linked {
            let task = statement
                .query_row([&id], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                })
                .optional()
                .map_err(err)?;
            if let Some((row_id, body)) = task {
                let value = parse(&body)?;
                if value["id"] == id {
                    tasks.push((row_id, value));
                }
            }
        }
        tasks.sort_unstable_by_key(|(row_id, _)| *row_id);
        for (_, task) in tasks {
            include(text(&task["sessionId"]));
        }
        if !session_ids.iter().any(|id| id == session_id) {
            return Err("Execution is outside this shell".into());
        }
        let mut target = source.to_owned();
        if let Some(task_id) = shell["currentTaskId"].as_str().filter(|id| !id.is_empty()) {
            let task = self.get("task", task_id)?;
            if task.is_null() {
                return Err("task_not_found".into());
            }
            if task.get("dirId") != directory {
                return Err("Tasks must belong to the same project".into());
            }
            if self
                .get("link", &format!("{shell_id}:{task_id}"))?
                .is_null()
            {
                return Err("task_not_linked".into());
            }
            if crate::js::serde::truthy(&task["ready"]) {
                target = text(&task["sessionId"]).to_owned();
            }
        }
        if !session_in_directory(&target, directory) {
            return Err("source_session_missing".into());
        }
        Ok(session_ids)
    }

    pub fn chat_turn_attribution(&self, session_id: &str, turn_id: &str) -> Result<Value> {
        self.get("turn-attr", &format!("{session_id}:{turn_id}"))
    }
    // v1→v2 一次性迁移：先整库备份（VACUUM INTO，空间不够直接拒绝、不改任何数据），
    // 再在单个事务里补引用列、建索引、搬台账、压缩上下文记录；崩溃即整体回滚，
    // 下次启动重来。最后 VACUUM 回收空间（失败不影响数据）。
    fn migrate(&mut self, file: &str, from: i64) -> Result<()> {
        let started = now();
        let db = self.db()?;
        let has_rows: bool = db
            .query_row("SELECT EXISTS(SELECT 1 FROM shell_records)", [], |r| {
                r.get(0)
            })
            .map_err(err)?;
        let columns = db
            .prepare("SELECT name FROM pragma_table_info('shell_records')")
            .and_then(|mut stmt| {
                stmt.query_map([], |r| r.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()
            })
            .map_err(err)?;
        let durable = has_rows && file != ":memory:";
        let mut backup = Value::Null;
        if durable {
            let size: u64 = ["", "-wal"]
                .iter()
                .filter_map(|s| std::fs::metadata(format!("{file}{s}")).ok())
                .map(|m| m.len())
                .sum();
            let path = format!("{file}.v{from}-backup-{started}");
            self.progress = Some(Progress {
                path: migration_progress_file(file),
                state: json!({"pid":std::process::id(),"from":from,"to":SCHEMA_VERSION,
                    "startedAt":started,"phase":"backup","done":0,"total":0,"dbBytes":size,
                    "backupPartial":format!("{path}.partial")}),
                written: 0,
            });
            self.report("backup", 0, 0);
            remove_stale_backups(file, from)?;
            let dir = Path::new(file).parent().unwrap_or(Path::new("."));
            let free = fs2::available_space(dir).map_err(err)?;
            let need = size.saturating_mul(3) + (256 << 20);
            if free < need {
                if let Some(p) = self.progress.as_mut() {
                    p.state["needBytes"] = json!(need);
                    p.state["freeBytes"] = json!(free);
                }
                return Err(format!(
                    "task_store_migration_needs_space: need {need} bytes free, have {free}"
                ));
            }
            // 先写半成品再改名：被打断时留下的只会是 .partial，不会被当成完整备份。
            let partial = format!("{path}.partial");
            self.db()?
                .execute("VACUUM INTO ?1", [&partial])
                .map_err(err)?;
            std::fs::rename(&partial, &path).map_err(err)?;
            self.report("backup", 1, 1);
            backup = json!(path);
        }
        let backed = now();
        let stats = self.atomic(|s| {
            for column in ["task_ref", "receipt_ref"] {
                if !columns.iter().any(|c| c == column) {
                    s.db()?
                        .execute_batch(&format!("ALTER TABLE shell_records ADD COLUMN {column} TEXT"))
                        .map_err(err)?;
                }
            }
            s.db()?.execute_batch("CREATE INDEX IF NOT EXISTS shell_records_task_ref ON shell_records(kind,task_ref); CREATE INDEX IF NOT EXISTS shell_records_receipt_ref ON shell_records(kind,receipt_ref);").map_err(err)?;
            let stats = s.migrate_rows()?;
            s.db()?
                .execute_batch(&format!("PRAGMA user_version={SCHEMA_VERSION}"))
                .map_err(err)?;
            Ok(stats)
        })?;
        let migrated = now();
        self.report("vacuum", 0, 0);
        let vacuumed = durable && self.db()?.execute_batch("VACUUM").is_ok();
        self.cache.clear();
        self.migration = json!({"from":from,"to":SCHEMA_VERSION,"backup":backup,"vacuumed":vacuumed,
            "ms":now().saturating_sub(started),"backupMs":backed.saturating_sub(started),
            "migrateMs":migrated.saturating_sub(backed),"vacuumMs":now().saturating_sub(migrated),"stats":stats});
        Ok(())
    }
    // 换阶段立刻写；同一阶段内节流（最后一条总会在下一次换阶段时被覆盖）。
    fn report(&mut self, phase: &str, done: usize, total: usize) {
        let Some(p) = self.progress.as_mut() else {
            return;
        };
        let same = p.state["phase"] == phase;
        if same && done != 0 && done != total && now().saturating_sub(p.written) < 250 {
            return;
        }
        p.state["phase"] = json!(phase);
        p.state["done"] = json!(done);
        p.state["total"] = json!(total);
        p.write();
    }
    fn db(&self) -> Result<&Connection> {
        self.db.as_ref().ok_or_else(|| "task_store_closed".into())
    }
    fn body(&self, kind: &str, id: &str) -> Result<Option<String>> {
        self.db()?
            .prepare_cached("SELECT body FROM shell_records WHERE kind=? AND id=?")
            .map_err(err)?
            .query_row(params![kind, id], |r| r.get(0))
            .optional()
            .map_err(err)
    }
    fn get(&self, kind: &str, id: &str) -> Result<Value> {
        self.body(kind, id)?
            .map(|s| parse(&s))
            .unwrap_or(Ok(Value::Null))
    }
    fn rows(&self, kind: &str, ordered: bool) -> Result<Vec<(i64, String, Value)>> {
        let sql = if ordered {
            "SELECT rowid,id,body FROM shell_records WHERE kind=? ORDER BY rowid"
        } else {
            "SELECT rowid,id,body FROM shell_records WHERE kind=?"
        };
        let mut stmt = self.db()?.prepare_cached(sql).map_err(err)?;
        let rows = stmt
            .query_map([kind], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })
            .map_err(err)?;
        rows.map(|r| {
            let (rid, id, body) = r.map_err(err)?;
            Ok((rid, id, parse(&body)?))
        })
        .collect()
    }
    // 引用列只收字符串，与旧 JS 用字符串 Set 比对的口径一致。
    fn put_row(&mut self, kind: &str, id: &str, body: &str, value: &Value) -> Result<()> {
        self.db()?.prepare_cached("INSERT INTO shell_records(kind,id,body,task_ref,receipt_ref) VALUES(?,?,?,?,?) ON CONFLICT(kind,id) DO UPDATE SET body=excluded.body,task_ref=excluded.task_ref,receipt_ref=excluded.receipt_ref").map_err(err)?
            .execute(params![kind,id,body,value["taskId"].as_str(),value["receiptId"].as_str()]).map_err(err)?;
        *self.writes.entry(kind.into()).or_default() += 1;
        Ok(())
    }
    fn put(&mut self, kind: &str, id: &str, value: &Value) -> Result<()> {
        self.put_row(kind, id, &value.to_string(), value)
    }
    fn ids_where(&self, sql: &str, args: &[&dyn rusqlite::ToSql]) -> Result<Vec<String>> {
        let mut stmt = self.db()?.prepare_cached(sql).map_err(err)?;
        let rows = stmt.query_map(args, |r| r.get(0)).map_err(err)?;
        rows.collect::<rusqlite::Result<_>>().map_err(err)
    }
    fn remove(&mut self, kind: &str, id: &str) -> Result<u64> {
        let changes = self
            .db()?
            .prepare_cached("DELETE FROM shell_records WHERE kind=? AND id=?")
            .map_err(err)?
            .execute(params![kind, id])
            .map_err(err)?;
        *self.writes.entry(kind.into()).or_default() += 1;
        Ok(changes as u64)
    }
    fn epoch(&self, kinds: &[Value]) -> Result<String> {
        let version: u64 = self
            .db()?
            .pragma_query_value(None, "data_version", |r| r.get(0))
            .map_err(err)?;
        Ok(format!(
            "{}:{}",
            version,
            kinds
                .iter()
                .map(|k| self.writes.get(text(k)).unwrap_or(&0).to_string())
                .collect::<Vec<_>>()
                .join(",")
        ))
    }
    pub fn cached_read(&mut self, kind: &str, shape: &str, token: Option<u64>) -> Result<String> {
        let key = format!("{shape}:{kind}");
        self.refresh_cache(kind, shape, &key)?;
        let cached = &self.cache[&key];
        #[derive(serde::Serialize)]
        struct Reply<'a> {
            token: u64,
            #[serde(skip_serializing_if = "Option::is_none")]
            rows: Option<&'a Value>,
        }
        serde_json::to_string(&Reply {
            token: cached.token,
            rows: (Some(cached.token) != token).then_some(&cached.rows),
        })
        .map_err(err)
    }
    fn refresh_cache(&mut self, kind: &str, shape: &str, key: &str) -> Result<()> {
        let epoch = self.epoch(&[json!(kind)])?;
        if self
            .cache
            .get(key)
            .is_some_and(|cached| cached.epoch == epoch)
        {
            return Ok(());
        }
        let entries = shape == "entries";
        let rows = self
            .rows(kind, !entries)?
            .into_iter()
            .map(|(_, id, value)| if entries { json!([id, value]) } else { value })
            .collect::<Vec<_>>();
        self.sequence += 1;
        self.cache.insert(
            key.to_owned(),
            Cached {
                epoch,
                token: self.sequence,
                rows: Value::Array(rows),
            },
        );
        Ok(())
    }
    fn begin(&mut self) -> Result<String> {
        self.sequence += 1;
        let frame = format!("task_frame_{}", self.sequence);
        let sql = if self.frames.is_empty() {
            "BEGIN IMMEDIATE".into()
        } else {
            format!("SAVEPOINT {frame}")
        };
        self.db()?.execute_batch(&sql).map_err(err)?;
        self.frames.push(frame.clone());
        Ok(frame)
    }
    fn finish(&mut self, frame: &str, commit: bool) -> Result<()> {
        if self.frames.last().map(String::as_str) != Some(frame) {
            return Err("task_store_transaction_order".into());
        }
        let sql = match (self.frames.len() == 1, commit) {
            (true, true) => "COMMIT".into(),
            (true, false) => "ROLLBACK".into(),
            (false, true) => format!("RELEASE {frame}"),
            (false, false) => format!("ROLLBACK TO {frame}; RELEASE {frame}"),
        };
        self.db()?.execute_batch(&sql).map_err(err)?;
        self.frames.pop();
        if !commit {
            self.cache.clear();
            self.sequence += 1;
        }
        Ok(())
    }
    fn atomic<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        let frame = self.begin()?;
        match f(self) {
            Ok(value) => match self.finish(&frame, true) {
                Ok(()) => Ok(value),
                Err(e) => {
                    let _ = self.finish(&frame, false);
                    Err(e)
                }
            },
            Err(e) => {
                self.finish(&frame, false)?;
                Err(e)
            }
        }
    }
    fn drop_task_index(&mut self, id: &str, session: &str) -> Result<()> {
        if !session.is_empty() && self.get("task-session", session)?["taskId"] == id {
            self.remove("task-session", session)?;
        }
        Ok(())
    }
    fn drop_link_index(&mut self, id: &str) -> Result<()> {
        let link = self.get("link", id)?;
        let task = text(&link["taskId"]);
        if !task.is_empty() && self.get("link-task", task)?["linkId"] == id {
            self.remove("link-task", task)?;
        }
        Ok(())
    }
    fn receipt_items(&self, shell: &str) -> Result<Vec<Value>> {
        Ok(self.get("receipt-shell", shell)?["items"]
            .as_array()
            .cloned()
            .unwrap_or_default())
    }
    fn write_receipt_items(&mut self, shell: &str, items: Vec<Value>) -> Result<()> {
        self.put(
            "receipt-shell",
            shell,
            &json!({"shellId":shell,"items":items}),
        )
    }
    fn receipt_watermark(&self) -> Result<i64> {
        self.db()?
            .query_row(
                "SELECT coalesce(max(rowid),0) FROM shell_records WHERE kind='receipt'",
                [],
                |r| r.get(0),
            )
            .map_err(err)
    }
    fn drop_receipt(&mut self, shell: &str, id: &str) -> Result<()> {
        if shell.is_empty() {
            return Ok(());
        }
        let mut items = self.receipt_items(shell)?;
        let before = items.len();
        items.retain(|v| v["id"] != id);
        if before != items.len() {
            self.write_receipt_items(shell, items)?;
        }
        Ok(())
    }
    fn add_receipt(&mut self, shell: &str, id: &str) -> Result<()> {
        let rid: i64 = self
            .db()?
            .query_row(
                "SELECT rowid FROM shell_records WHERE kind='receipt' AND id=?",
                [id],
                |r| r.get(0),
            )
            .map_err(err)?;
        let mut items = self.receipt_items(shell)?;
        if let Some(item) = items.iter_mut().find(|v| v["id"] == id) {
            if item["rowid"] == rid {
                return Ok(());
            }
            item["rowid"] = json!(rid);
        } else {
            items.push(json!({"id":id,"rowid":rid}));
        }
        self.write_receipt_items(shell, items)?;
        let mut meta = self.get("receipt-index-meta", "v1")?;
        if meta.is_object() && rid > meta["watermark"].as_i64().unwrap_or(0) {
            meta["watermark"] = json!(rid);
            self.put("receipt-index-meta", "v1", &meta)?;
        }
        Ok(())
    }
    fn build_receipts(&mut self) -> Result<()> {
        let mut grouped: HashMap<String, Vec<Value>> = HashMap::new();
        for (rid, id, row) in self.rows("receipt", true)? {
            let shell = text(&row["shellId"]);
            if !shell.is_empty() {
                grouped
                    .entry(shell.into())
                    .or_default()
                    .push(json!({"id":id,"rowid":rid}));
            }
        }
        let count = grouped.len();
        for (shell, items) in grouped {
            self.write_receipt_items(&shell, items)?;
        }
        self.put(
            "receipt-index-meta",
            "v1",
            &json!({"builtAt":now(),"watermark":self.receipt_watermark()?,"shells":count}),
        )
    }
    fn set(&mut self, kind: &str, id: &str, body: &str) -> Result<()> {
        let value = parse(body)?;
        self.atomic(|s|{let old=s.body(kind,id)?;
            if old.as_deref()==Some(body){return Ok(());}
            if kind=="snapshot"&&old.is_some(){return Err("immutable snapshot conflict".into());}
            let before=match &old{Some(b)=>parse(b)?,None=>Value::Null};s.put_row(kind,id,body,&value)?;
            match kind{
                "task"=>{s.touch_imports(id,&before,&value)?;let old=text(&before["sessionId"]);let next=text(&value["sessionId"]);if old!=next{s.drop_task_index(id,old)?;}
if !next.is_empty(){s.put("task-session",next,&json!({"taskId":value.get("id").cloned().unwrap_or(json!(id)),"sessionId":next}))?;}},
                "link"=>{let task=text(&value["taskId"]);if !task.is_empty()&&text(&s.get("link-task",task)?["linkId"]).is_empty(){s.put("link-task",task,&json!({"taskId":task,"shellId":value["shellId"],"linkId":id}))?;}},
                "receipt"=>{let old=text(&before["shellId"]);let next=text(&value["shellId"]);if old!=next{s.drop_receipt(old,id)?;}
if !next.is_empty(){s.add_receipt(next,id)?;}},_=>()
            }Ok(())})
    }
    // link-task 索引协议：命中即 PK 查 link 行，索引指向已删 link 时清索引，
    // 未命中全表扫一次并回填（含否定缓存）。ownerPlan 与 linkByTask op 必须共用，
    // 否则规则路径每次全表扫描且永不回填。
    // 删除扫描只要三个引用字段。收据行平均约 80KB（整类数百 MB），整行解析一次删除
    // 就要数秒；在 SQL 里投影，与迁移前的口径相同。SQLite 拒绝的行（宽松解码才能读的
    // 脏数据）退回整行解析，结果不变。
    fn remove_row(&mut self, kind: &str, id: &str) -> Result<u64> {
        let before = self.get(kind, id)?;
        match kind {
            "task" => {
                self.drop_task_index(id, text(&before["sessionId"]))?;
                self.remove("retention-activity", id)?;
            }
            "link" => self.drop_link_index(id)?,
            "receipt" => self.drop_receipt(text(&before["shellId"]), id)?,
            _ => (),
        }
        self.remove(kind, id)
    }
    // 删任务的关联行：存储键是任务 id、正文 taskId 指向任务、或 receiptId 指向这些任务
    // 的收据。走引用列索引，只碰命中的行，耗时与历史总量无关。
    fn purge_task_refs(&mut self, kinds: &[&str], task_ids: &[&str]) -> Result<Value> {
        let mut receipts = vec![];
        for chunk in task_ids.chunks(400) {
            let marks = vec!["?"; chunk.len()].join(",");
            let sql = format!(
                "SELECT body FROM shell_records WHERE kind='receipt' AND task_ref IN ({marks})"
            );
            let mut stmt = self.db()?.prepare(&sql).map_err(err)?;
            let bodies = stmt
                .query_map(rusqlite::params_from_iter(chunk.iter()), |r| {
                    r.get::<_, String>(0)
                })
                .map_err(err)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(err)?;
            for body in bodies {
                if let Some(id) = parse(&body)?["id"].as_str() {
                    receipts.push(id.to_string());
                }
            }
        }
        let mut removed = 0;
        for kind in kinds {
            let mut targets = std::collections::BTreeSet::new();
            for chunk in task_ids.chunks(400) {
                let marks = vec!["?"; chunk.len()].join(",");
                let sql = format!("SELECT id FROM shell_records WHERE kind=? AND (id IN ({marks}) OR task_ref IN ({marks}))");
                let args = std::iter::once(*kind)
                    .chain(chunk.iter().copied())
                    .chain(chunk.iter().copied());
                let mut stmt = self.db()?.prepare(&sql).map_err(err)?;
                for id in stmt
                    .query_map(rusqlite::params_from_iter(args), |r| r.get::<_, String>(0))
                    .map_err(err)?
                {
                    targets.insert(id.map_err(err)?);
                }
            }
            for chunk in receipts.chunks(400) {
                let marks = vec!["?"; chunk.len()].join(",");
                let sql = format!(
                    "SELECT id FROM shell_records WHERE kind=? AND receipt_ref IN ({marks})"
                );
                let args = std::iter::once(*kind).chain(chunk.iter().map(String::as_str));
                let mut stmt = self.db()?.prepare(&sql).map_err(err)?;
                for id in stmt
                    .query_map(rusqlite::params_from_iter(args), |r| r.get::<_, String>(0))
                    .map_err(err)?
                {
                    targets.insert(id.map_err(err)?);
                }
            }
            for id in targets {
                removed += self.remove_row(kind, &id)?;
            }
        }
        Ok(json!({"removed":removed,"receipts":receipts.len()}))
    }
    fn access_maps(&mut self) -> Result<AccessMaps> {
        let epoch = self.epoch(&[json!("link"), json!("link-task"), json!("shell")])?;
        if let Some(maps) = self.access.take().filter(|m| m.epoch == epoch) {
            return Ok(maps);
        }
        let map =
            |rows: Vec<(i64, String, Value)>| rows.into_iter().map(|(_, id, v)| (id, v)).collect();
        Ok(AccessMaps {
            links: map(self.rows("link", false)?),
            index: map(self.rows("link-task", false)?),
            shells: map(self.rows("shell", false)?),
            epoch,
        })
    }
    fn link_by_task(&mut self, task_id: &str) -> Result<Value> {
        if task_id.is_empty() {
            return Ok(Value::Null);
        }
        let indexed = self.get("link-task", task_id)?;
        if !indexed.is_null() {
            let link_id = text(&indexed["linkId"]);
            let found = self.get("link", link_id)?;
            if !link_id.is_empty() && found.is_null() {
                self.remove("link-task", task_id)?;
            }
            return Ok(found);
        }
        let found = self
            .rows("link", true)?
            .into_iter()
            .find(|(_, _, value)| value["taskId"] == task_id);
        let index = match &found {
            Some((_, key, value)) => {
                json!({"taskId":task_id,"shellId":value["shellId"],"linkId":key})
            }
            None => json!({"taskId":task_id,"shellId":null,"linkId":null}),
        };
        self.put("link-task", task_id, &index)?;
        Ok(found.map(|(_, _, v)| v).unwrap_or(Value::Null))
    }
    // panic 穿越 addon 边界后恢复：回滚遗留事务并丢弃持有态缓存。
    pub fn recover_after_panic(&mut self) {
        if self.frames.is_empty() {
            return;
        }
        if let Some(db) = &self.db {
            let _ = db.execute_batch("ROLLBACK");
        }
        self.frames.clear();
        self.cache.clear();
        self.access = None;
    }
    fn receipts_for_shell(&mut self, id: &str, limit: i64) -> Result<Vec<Value>> {
        if id.is_empty() {
            return Ok(Vec::new());
        }
        let meta = self.get("receipt-index-meta", "v1")?;
        if meta.is_null() || self.receipt_watermark()? > meta["watermark"].as_i64().unwrap_or(0) {
            self.atomic(|s| s.build_receipts())?;
        }
        let mut items = self.receipt_items(id)?;
        items.sort_by_key(|v| v["rowid"].as_i64().unwrap_or(0));
        let start = if limit > 0 {
            items.len().saturating_sub(limit as usize)
        } else {
            0
        };
        let mut out = vec![];
        let mut stale = false;
        for item in &items[start..] {
            let row = self.get("receipt", text(&item["id"]))?;
            if row.is_null() {
                stale = true;
            } else {
                out.push(row);
            }
        }
        if stale {
            let mut alive = vec![];
            for item in items {
                if self.body("receipt", text(&item["id"]))?.is_some() {
                    alive.push(item);
                }
            }
            self.write_receipt_items(id, alive)?;
        }
        Ok(out)
    }

    pub fn run(&mut self, input: &str) -> Result<String> {
        let v = parse(input)?;
        let op = text(&v["op"]);
        let kind = text(&v["kind"]);
        let id = text(&v["id"]);
        if op == "rule" && v["action"] == "deliveryStep" {
            return self.delivery_step_wire(&v);
        }
        let out = match op {
            "writerFenceActivity" => self.writer_fence_activity(&v)?,
            "writerFenceSnapshot" => self.writer_fence_snapshot(&v)?,
            "writerFenceRelease" => self.writer_fence_release(&v)?,
            "writerLeaseAcquire" => self.writer_lease_acquire(&v)?,
            "writerLeaseRelease" => self.writer_lease_release(&v)?,
            "writerLeaseAnnotatePid" => self.writer_lease_annotate_pid(&v)?,
            "writerLeaseList" => self.writer_lease_list(&v)?,
            "writerLeaseAssertEmpty" => self.writer_lease_assert_empty(&v)?,
            "workspaceAvailable" => json!(self.workspace_available(&v)?),
            "workspaceAcquire" => self.workspace_acquire(&v)?,
            "workspaceTransition" => self.workspace_transition(&v)?,
            "finalizeStoppedDelivery" => self.finalize_stopped_delivery(&v)?,
            "finalizeDelivery" => self.finalize_delivery(&v)?,
            "deliveryEvidenceSummary" => self.delivery_evidence_summary(&v)?,
            "deliveryLatestPublishedMerge" => self.delivery_latest_published_merge(&v)?,
            "rule" => self.rule(&v)?,
            "get" => self.get(kind, id)?,
            "list" => json!(self
                .rows(kind, true)?
                .into_iter()
                .map(|(_, _, v)| v)
                .collect::<Vec<_>>()),
            "entries" => json!(self
                .rows(kind, false)?
                .into_iter()
                .map(|(_, id, v)| json!([id, v]))
                .collect::<Vec<_>>()),
            "set" => {
                self.set(kind, id, text(&v["body"]))?;
                Value::Null
            }
            "remove" => {
                let changes = self.atomic(|s| s.remove_row(kind, id))?;
                json!({"changes":changes})
            }
            "purgeTaskRefs" => {
                let kinds = items(&v["kinds"]).iter().map(text).collect::<Vec<_>>();
                let ids = items(&v["ids"])
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>();
                self.atomic(|s| s.purge_task_refs(&kinds, &ids))?
            }
            "contextCommitted" => self.context_committed(text(&v["taskId"]), id)?,
            "retentionStart" => json!(self.retention_start(now())?),
            "retentionActivity" => self.retention_activity(id)?,
            "retentionVisit" => {
                self.atomic(|s| s.touch_retention(id, "visitedAt", now()))?;
                Value::Null
            }
            "retentionReferences" => {
                self.atomic(|s| {
                    for id in items(&v["ids"]).iter().filter_map(Value::as_str) {
                        if id != text(&v["taskId"]) {
                            s.touch_retention(id, "referencedAt", now())?;
                        }
                    }
                    Ok(())
                })?;
                Value::Null
            }
            "contextTrace" => self.context_trace(id, v["includeMessages"] == true)?,
            "shellContextTrace" => self.shell_context_trace(&v)?,
            "shellContextSeed" => {
                let fallback = text(&v["fallback"]);
                let seed = self.shell_context_seed(id, v["first"] == true, fallback, || {
                    crate::js::json_parse(text(&v["snapshotJson"])).map_err(err)
                })?;
                json!(seed + &crate::task_shell::reference::lazy_context_prompt(id))
            }
            "migration" => self.migration.clone(),
            "epoch" => json!(self.epoch(v["kinds"].as_array().ok_or("invalid_task_store_kinds")?)?),
            "cached" => {
                if ![
                    "task",
                    "link",
                    "shell",
                    "task-first:indexed",
                    "workspace:record",
                    "workspace:lease",
                ]
                .contains(&kind)
                {
                    return Err(format!("row cache not allowed for kind {kind}"));
                }
                let shape = text(&v["shape"]);
                return self.cached_read(kind, shape, v["token"].as_u64());
            }
            "taskBySession" => {
                if id.is_empty() {
                    Value::Null
                } else {
                    let indexed = self.get("task-session", id)?;
                    if !indexed.is_null() {
                        let found = self.get("task", text(&indexed["taskId"]))?;
                        if !text(&indexed["taskId"]).is_empty() && found.is_null() {
                            self.remove("task-session", id)?;
                        }
                        found
                    } else {
                        let found = self
                            .rows("task", true)?
                            .into_iter()
                            .find(|(_, _, value)| value["sessionId"] == id);
                        let index = if let Some((_, key, value)) = &found {
                            json!({"taskId":value.get("id").cloned().unwrap_or(json!(key)),"sessionId":id})
                        } else {
                            json!({"taskId":null,"sessionId":id})
                        };
                        self.put("task-session", id, &index)?;
                        found.map(|(_, _, v)| v).unwrap_or(Value::Null)
                    }
                }
            }
            "linkByTask" => self.link_by_task(id)?,
            "registerChatShell" => self.register_chat_shell(&v)?,
            "adoptChatShell" => self.adopt_chat_shell(&v)?,
            "openChatShell" => self.open_chat_shell(&v)?,
            "shellView" => self.shell_view(id, &v["record"])?,
            "selectChatShellTarget" => self.select_chat_shell_target(&v)?,
            "receiptsForShell" => {
                json!(self.receipts_for_shell(id, v["limit"].as_i64().unwrap_or(100))?)
            }
            "begin" => json!(self.begin()?),
            "commit" | "rollback" => {
                self.finish(text(&v["frame"]), op == "commit")?;
                Value::Null
            }
            "close" => {
                if let Some(db) = self.db.take() {
                    match db.close() {
                        Ok(()) => (),
                        Err((db, e)) => {
                            self.db = Some(db);
                            return Err(err(e));
                        }
                    }
                }
                self.cache.clear();
                self.frames.clear();
                Value::Null
            }
            _ => return Err("invalid_task_store_command".into()),
        };
        Ok(out.to_string())
    }
}

#[cfg(all(test, unix))]
mod reader_pool_tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Barrier,
    };

    fn unique_db(label: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "multicc-task-pool-{}-{}-{}.sqlite",
            std::process::id(),
            label,
            id
        ))
    }

    fn cleanup_db(path: &Path) {
        let _ = std::fs::remove_file(path);
        for suffix in ["-wal", "-shm", "-journal"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
    }

    fn pooled_count_for(path: &Path) -> usize {
        task_reader_pool()
            .lock()
            .unwrap()
            .get(path)
            .map_or(0, Vec::len)
    }

    #[test]
    fn pooled_reader_caps_per_path_and_drops_on_error() {
        let path = unique_db("cap-and-err");
        let _writer = TaskStore::open(path.to_str().unwrap()).unwrap();

        // Trigger a query error with an empty pool: failed connection must not be cached.
        let err: Result<()> = TaskStore::with_pooled_reader(&path, |_| Err("boom".into()))
            .and_then(|opt| opt.unwrap_or(Ok(())));
        assert!(err.is_err());
        assert_eq!(pooled_count_for(&path), 0);

        // Concurrent borrows from more threads than MAX_POOLED_READERS_PER_PATH.
        let workers = MAX_POOLED_READERS_PER_PATH + 4;
        let barrier = Arc::new(Barrier::new(workers));
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                let p = path.clone();
                let b = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    TaskStore::with_pooled_reader(&p, |_store| {
                        b.wait();
                        Ok(())
                    })
                    .unwrap()
                    .unwrap()
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        assert!(pooled_count_for(&path) <= MAX_POOLED_READERS_PER_PATH);
        assert!(pooled_count_for(&path) > 0);

        // Drain via error path: wait, each call checks out one pooled reader and drops it on error.
        let before = pooled_count_for(&path);
        let _ = TaskStore::with_pooled_reader(&path, |_| Err::<(), _>("drop me".into()));
        assert_eq!(pooled_count_for(&path), before - 1);

        // Clean up global pool entry for this temp file.
        task_reader_pool().lock().unwrap().remove(&path);
        cleanup_db(&path);
    }
}

//! Durable per-row byte ledger for JSONL transcripts.
//!
//! The transcript stays the single source of truth; this index only records
//! *where* each row lives (`off`/`len`) and both its physical and logical size
//! (`bytes`). Display windows can then charge serialized bytes straight from
//! SQLite instead of re-running `JSON.stringify` over every visible message on
//! each read.
//!
//! The ledger is strictly best-effort: every function returns an error instead
//! of panicking, and callers treat a stale or missing index as "no hint". A
//! mismatch between the recorded `file_bytes` / `file_mtime` and the actual
//! file invalidates the whole session's rows; the next writer rebuilds them.

use crate::chat_history_cache::{file_stamp, FileStamp, LruBudget};
use crate::chat_history_file::{
    safe_stem, scan_jsonl_projected_offsets, transcript_path, visit_jsonl_tail_reverse_projected,
    visit_transcript, visit_transcript_fields,
};
use crate::js::{json_project_object, JsValue};
use crate::message_page::IndexedMeta;
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::HashMap;
use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::UNIX_EPOCH;

pub const INDEX_FILE: &str = "index.sqlite";

static MUTATION_GENERATION: AtomicU64 = AtomicU64::new(0);

/// Monotonic in-process counter bumped whenever any transcript or its index is
/// mutated through Rust helpers, allowing read models to invalidate caches
/// immediately without waiting for directory mtime granularity.
pub fn mutation_generation() -> u64 {
    MUTATION_GENERATION.load(Ordering::Acquire)
}

pub fn note_mutation() {
    MUTATION_GENERATION.fetch_add(1, Ordering::Release);
}

#[derive(Clone, Debug, PartialEq)]
pub struct RowMeta {
    pub off: u64,
    pub len: u64,
    /// Logical serialized size (`JSON.stringify(message)` bytes) used for the
    /// display budget. Equal to `len` until blob externalization splits them.
    pub bytes: u64,
    pub ts: Option<f64>,
    pub role: Option<String>,
    page: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowRow {
    pub seq: u64,
    pub off: u64,
    pub len: u64,
    pub bytes: u64,
}

pub fn index_path(root: &Path) -> PathBuf {
    root.join(INDEX_FILE)
}

/// `(file_bytes, mtime_nanos)` for the freshness check.
pub fn stamp(metadata: &Metadata) -> (u64, i64) {
    let mtime = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos().min(i64::MAX as u128) as i64)
        .unwrap_or(0);
    (metadata.len(), mtime)
}

pub fn path_stamp(path: &Path) -> Option<(u64, i64)> {
    std::fs::metadata(path)
        .ok()
        .map(|metadata| stamp(&metadata))
}

fn configure(db: &Connection) -> Result<(), String> {
    db.busy_timeout(std::time::Duration::from_secs(5))
        .map_err(|error| error.to_string())?;
    db.set_prepared_statement_cache_capacity(64);
    db.execute_batch(
        "PRAGMA journal_mode=WAL;
         PRAGMA synchronous=NORMAL;
         PRAGMA temp_store=MEMORY;
         PRAGMA foreign_keys=ON;
         CREATE TABLE IF NOT EXISTS entries(
            session_id TEXT NOT NULL,
            seq INTEGER NOT NULL,
            off INTEGER NOT NULL,
            len INTEGER NOT NULL,
            bytes INTEGER NOT NULL,
            ts REAL,
            role TEXT,
            PRIMARY KEY(session_id, seq)
         ) WITHOUT ROWID;
         CREATE TABLE IF NOT EXISTS sessions(
            session_id TEXT PRIMARY KEY,
            file_bytes INTEGER NOT NULL,
            file_mtime INTEGER NOT NULL,
            rows INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS page_state(
            session_id TEXT PRIMARY KEY REFERENCES sessions(session_id)
                ON DELETE CASCADE ON UPDATE CASCADE,
            revision TEXT NOT NULL
         ) WITHOUT ROWID;
         CREATE TABLE IF NOT EXISTS page_entries(
            session_id TEXT NOT NULL,
            seq INTEGER NOT NULL,
            metadata TEXT NOT NULL,
            PRIMARY KEY(session_id, seq),
            FOREIGN KEY(session_id, seq) REFERENCES entries(session_id, seq)
                ON DELETE CASCADE ON UPDATE CASCADE
         ) WITHOUT ROWID;",
    )
    .map_err(|error| error.to_string())
}

/// Opens (and creates) the writable index next to the transcript root.
pub fn open(root: &Path) -> Result<Connection, String> {
    std::fs::create_dir_all(root).map_err(|error| error.to_string())?;
    let path = index_path(root);
    if !path.exists() {
        // Match transcript privacy (0600) instead of SQLite's umask default.
        let mut options = std::fs::OpenOptions::new();
        options.create(true).write(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options.open(&path).map_err(|error| error.to_string())?;
    }
    let db = Connection::open(&path).map_err(|error| error.to_string())?;
    configure(&db)?;
    Ok(db)
}

/// Read-write handle that never creates the database. Mutation paths (remove /
/// rename) must not conjure an index for sessions that never had one.
fn open_if_present(root: &Path) -> Option<Connection> {
    if !index_path(root).is_file() {
        return None;
    }
    let db = Connection::open(index_path(root)).ok()?;
    configure(&db).ok()?;
    Some(db)
}

fn open_existing(root: &Path) -> Option<Connection> {
    if !index_path(root).is_file() {
        return None;
    }
    // Read-only: a display read must never create journal files or take a
    // write lock. WAL readers still see committed rows.
    let db =
        Connection::open_with_flags(index_path(root), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .ok()?;
    db.busy_timeout(std::time::Duration::from_secs(5)).ok()?;
    db.set_prepared_statement_cache_capacity(32);
    Some(db)
}

type WriterPoolMap = std::collections::HashMap<std::path::PathBuf, ((u64, u64), Connection)>;

static WRITER_POOL: std::sync::LazyLock<std::sync::Mutex<WriterPoolMap>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

fn with_writer<R>(
    root: &Path,
    f: impl FnOnce(&Connection) -> Result<R, String>,
) -> Result<R, String> {
    let mut pool = WRITER_POOL.lock().unwrap_or_else(|e| e.into_inner());
    let idx = index_path(root);
    let current_id = crate::chat_history_cache::file_stamp(&idx)
        .ok()
        .map(|s| s.file_id());
    let needs_open = match (pool.get(root), current_id) {
        (Some((saved_id, _)), Some(cur)) => *saved_id != cur,
        _ => true,
    };
    if needs_open {
        let conn = open(root)?;
        let id = crate::chat_history_cache::file_stamp(&idx)
            .ok()
            .map(|s| s.file_id())
            .unwrap_or((0, 0));
        if pool.len() >= 32 && !pool.contains_key(root) {
            pool.clear();
        }
        pool.insert(root.to_path_buf(), (id, conn));
    }
    let (_, conn) = pool.get(root).expect("writer connection just opened");
    f(conn)
}

fn insert_rows(
    db: &Connection,
    session: &str,
    start_seq: u64,
    rows: &[RowMeta],
) -> rusqlite::Result<()> {
    let mut stmt = db.prepare_cached(
        "INSERT OR REPLACE INTO entries(session_id,seq,off,len,bytes,ts,role) VALUES(?,?,?,?,?,?,?)",
    )?;
    let mut page =
        db.prepare_cached("INSERT INTO page_entries(session_id,seq,metadata) VALUES(?,?,?)")?;
    for (index, row) in rows.iter().enumerate() {
        let seq = (start_seq + index as u64) as i64;
        stmt.execute(params![
            session,
            seq,
            row.off as i64,
            row.len as i64,
            row.bytes as i64,
            row.ts,
            row.role.as_deref(),
        ])?;
        if let Some(metadata) = &row.page {
            page.execute(params![session, seq, metadata])?;
        }
    }
    Ok(())
}

fn record_revision(
    db: &Connection,
    file: &Path,
    session: &str,
    expected: (u64, i64),
) -> rusqlite::Result<()> {
    if let Ok(metadata) = std::fs::metadata(file) {
        if stamp(&metadata) == expected {
            db.execute(
                "INSERT OR REPLACE INTO page_state(session_id,revision) VALUES(?,?)",
                params![session, identity(&metadata)],
            )?;
        }
    }
    Ok(())
}

fn write_session(
    db: &Connection,
    file: &Path,
    session: &str,
    file_bytes: u64,
    mtime: i64,
    rows: &[RowMeta],
) -> Result<(), String> {
    let tx = db
        .unchecked_transaction()
        .map_err(|error| error.to_string())?;
    tx.execute("DELETE FROM entries WHERE session_id=?1", [session])
        .map_err(|error| error.to_string())?;
    insert_rows(&tx, session, 0, rows).map_err(|error| error.to_string())?;
    tx.execute(
        "INSERT OR REPLACE INTO sessions(session_id,file_bytes,file_mtime,rows) VALUES(?,?,?,?)",
        params![session, file_bytes as i64, mtime, rows.len() as i64],
    )
    .map_err(|error| error.to_string())?;
    record_revision(&tx, file, session, (file_bytes, mtime)).map_err(|error| error.to_string())?;
    tx.commit().map_err(|error| error.to_string())?;
    note_mutation();
    Ok(())
}

/// Replaces every row for one session after a full snapshot rewrite.
pub fn replace_session(
    root: &Path,
    session: &str,
    file_bytes: u64,
    mtime: i64,
    rows: &[RowMeta],
) -> Result<(), String> {
    let res = with_writer(root, |db| {
        write_session(
            db,
            &crate::chat_history_file::transcript_path(root, session),
            session,
            file_bytes,
            mtime,
            rows,
        )
    });
    if res.is_ok() {
        note_mutation();
    }
    res
}

/// Appends a tail after `keep_from`, dropping the rows it replaced. When the
/// stored base no longer matches `expected_base` the session is rebuilt from
/// the file instead of trusting a stale ledger.
#[allow(clippy::too_many_arguments)]
pub fn append_session(
    root: &Path,
    session: &str,
    base: &Metadata,
    keep_from: u64,
    file_bytes: u64,
    mtime: i64,
    rows: &[RowMeta],
    file: &Path,
) -> Result<(), String> {
    with_writer(root, |db| {
        let tx = db
            .unchecked_transaction()
            .map_err(|error| error.to_string())?;
        if fresh_count(&tx, session, base).is_none() {
            drop(tx);
            return rebuild_with(db, session, file);
        }
        tx.execute(
            "DELETE FROM entries WHERE session_id=?1 AND off>=?2",
            params![session, keep_from as i64],
        )
        .map_err(|error| error.to_string())?;
        let next: i64 = tx
            .query_row(
                "SELECT COALESCE(MAX(seq)+1,0) FROM entries WHERE session_id=?1",
                [session],
                |row| row.get(0),
            )
            .map_err(|error| error.to_string())?;
        insert_rows(&tx, session, next.max(0) as u64, rows).map_err(|error| error.to_string())?;
        tx.execute(
            "INSERT OR REPLACE INTO sessions(session_id,file_bytes,file_mtime,rows) VALUES(?,?,?,?)",
            params![
                session,
                file_bytes as i64,
                mtime,
                (next.max(0) as u64 + rows.len() as u64) as i64
            ],
        )
        .map_err(|error| error.to_string())?;
        record_revision(&tx, file, session, (file_bytes, mtime))
            .map_err(|error| error.to_string())?;
        tx.commit().map_err(|error| error.to_string())?;
        note_mutation();
        Ok(())
    })
}

/// Logical serialized sizes ordered oldest to newest, or `None` when the
/// ledger does not describe the file currently on disk.
pub fn sizes_if_fresh(root: &Path, session: &str, file_bytes: u64, mtime: i64) -> Option<Vec<u64>> {
    let db = open_existing(root)?;
    let stored: Option<(i64, i64, i64)> = db
        .query_row(
            "SELECT file_bytes,file_mtime,rows FROM sessions WHERE session_id=?1",
            [session],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .ok()?;
    let (stored_bytes, stored_mtime, stored_rows) = stored?;
    if stored_bytes != file_bytes as i64 || stored_mtime != mtime {
        return None;
    }
    let mut stmt = db
        .prepare_cached("SELECT bytes FROM entries WHERE session_id=?1 ORDER BY seq ASC")
        .ok()?;
    let mut rows = stmt.query([session]).ok()?;
    let mut sizes = Vec::with_capacity(stored_rows.max(0) as usize);
    while let Some(row) = rows.next().ok()? {
        let bytes: i64 = row.get(0).ok()?;
        sizes.push(bytes.max(0) as u64);
    }
    if sizes.len() != stored_rows.max(0) as usize {
        return None;
    }
    Some(sizes)
}

/// Newest-first window chosen by accumulating logical bytes, returned oldest
/// first. `None` means the ledger is stale (callers fall back to scanning).
pub fn window_if_fresh(
    root: &Path,
    session: &str,
    file_bytes: u64,
    mtime: i64,
    max_rows: usize,
    max_bytes: u64,
) -> Option<Vec<WindowRow>> {
    let db = open_existing(root)?;
    let stored: Option<(i64, i64)> = db
        .query_row(
            "SELECT file_bytes,file_mtime FROM sessions WHERE session_id=?1",
            [session],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .ok()?;
    if stored != Some((file_bytes as i64, mtime)) {
        return None;
    }
    let mut stmt = db
        .prepare_cached(
            "SELECT seq,off,len,bytes FROM entries WHERE session_id=?1 ORDER BY seq DESC",
        )
        .ok()?;
    let mut rows = stmt.query([session]).ok()?;
    let mut picked: Vec<WindowRow> = Vec::new();
    let mut used = 0u64;
    while let Some(row) = rows.next().ok()? {
        let entry = WindowRow {
            seq: row.get::<_, i64>(0).ok()?.max(0) as u64,
            off: row.get::<_, i64>(1).ok()?.max(0) as u64,
            len: row.get::<_, i64>(2).ok()?.max(0) as u64,
            bytes: row.get::<_, i64>(3).ok()?.max(0) as u64,
        };
        if !picked.is_empty()
            && (picked.len() >= max_rows || used.saturating_add(entry.bytes) > max_bytes)
        {
            break;
        }
        used = used.saturating_add(entry.bytes);
        picked.push(entry);
    }
    picked.reverse();
    Some(picked)
}

fn identity(metadata: &Metadata) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        format!(
            "{}:{}:{}:{}",
            metadata.dev(),
            metadata.ino(),
            metadata.ctime(),
            metadata.ctime_nsec()
        )
    }
    #[cfg(not(unix))]
    {
        format!("{:?}", metadata.created().ok())
    }
}

fn fresh_count(db: &Connection, session: &str, revision: &Metadata) -> Option<u32> {
    let (bytes, mtime) = stamp(revision);
    db.query_row(
        "SELECT rows FROM sessions JOIN page_state USING(session_id)
         WHERE session_id=?1 AND file_bytes=?2 AND file_mtime=?3 AND revision=?4",
        params![session, bytes, mtime, identity(revision)],
        |row| row.get(0),
    )
    .optional()
    .ok()?
}

pub(crate) fn page_if_fresh(
    root: &Path,
    session: &str,
    revision: &Metadata,
) -> Option<Vec<(u64, usize, IndexedMeta)>> {
    let db = open_existing(root)?;
    let tx = db.unchecked_transaction().ok()?;
    let count = fresh_count(&tx, session, revision)?;
    let bytes = revision.len();
    let mut statement = tx.prepare(
        "SELECT e.seq,e.off,e.len,p.metadata FROM entries e JOIN page_entries p USING(session_id,seq)
         WHERE e.session_id=?1 ORDER BY e.seq",
    ).ok()?;
    let mut query = statement.query([session]).ok()?;
    let mut result = Vec::new();
    let mut offset = 0_u64;
    while let Some(row) = query.next().ok()? {
        let (seq, off, len, text) = (
            row.get::<_, u32>(0).ok()?,
            row.get::<_, u64>(1).ok()?,
            row.get::<_, usize>(2).ok()?,
            row.get::<_, String>(3).ok()?,
        );
        if seq as usize != result.len() || off != offset || len == 0 {
            return None;
        }
        offset = off.checked_add(len as u64)?;
        result.push((off, len - 1, serde_json::from_str(&text).ok()?));
    }
    (result.len() == count as usize && offset == bytes).then_some(result)
}

/// `(end, [(offset, length)], tail_offsets)` for a fresh range read.
pub type PhysicalRange = (u32, Vec<(u64, u64)>, Vec<u64>);

/// For current JSONL files, return only the requested positions and the tail
/// ledger. The JOIN restricts the shortcut to ranges from validated encoding.
#[allow(clippy::too_many_arguments)]
pub fn physical_range_if_fresh(
    root: &Path,
    session: &str,
    revision: &Metadata,
    start: u32,
    end: u32,
) -> Option<PhysicalRange> {
    let db = open_existing(root)?;
    let tx = db.unchecked_transaction().ok()?;
    let count = fresh_count(&tx, session, revision)?;
    let bytes = revision.len();
    if end > count || start > end || count == 0 {
        return None;
    }
    let mut statement = tx
        .prepare(
            "SELECT e.off, e.len FROM entries e JOIN page_entries p USING(session_id,seq)
         WHERE e.session_id=?1 AND e.seq>=?2 AND e.seq<?3 ORDER BY e.seq",
        )
        .ok()?;
    let mut positions = |start, end| -> Option<Vec<(u64, u64)>> {
        let mut rows = statement.query(params![session, start, end]).ok()?;
        let mut result = Vec::new();
        while let Some(row) = rows.next().ok()? {
            let off = row.get::<_, u64>(0).ok()?;
            let end = off.checked_add(row.get(1).ok()?)?;
            if off >= end
                || end > bytes
                || result.last().is_some_and(|(_, prev_end)| *prev_end != off)
            {
                return None;
            }
            result.push((off, end));
        }
        (result.len() as u32 == end - start).then_some(result)
    };
    let tail = positions(count.saturating_sub(64), count)?;
    if tail.last()?.1 != bytes {
        return None;
    }
    Some((
        count,
        positions(start, end)?,
        tail.into_iter().map(|(_, end)| end).collect(),
    ))
}

pub fn same_revision(before: &Metadata, after: &Metadata) -> bool {
    stamp(before) == stamp(after) && identity(before) == identity(after)
}

/// Rebuilds one session by scanning the transcript once. Legacy JSON arrays are
/// left unindexed (readers keep their existing array path).
pub fn rebuild(root: &Path, session: &str, file: &Path) -> Result<(), String> {
    let db = open(root)?;
    let res = rebuild_with(&db, session, file);
    if res.is_ok() {
        note_mutation();
    }
    res
}

fn rebuild_with(db: &Connection, session: &str, file: &Path) -> Result<(), String> {
    let (file_bytes, mtime) = match path_stamp(file) {
        Some(stamp) => stamp,
        None => {
            db.execute("DELETE FROM entries WHERE session_id=?1", [session])
                .map_err(|error| error.to_string())?;
            db.execute("DELETE FROM sessions WHERE session_id=?1", [session])
                .map_err(|error| error.to_string())?;
            return Ok(());
        }
    };
    let records = match scan_jsonl_projected_offsets(file, &["ts", "role"]) {
        Ok(Some(records)) => records,
        Ok(None) => return Ok(()),
        Err(error) => return Err(error.to_string()),
    };
    let rows: Vec<RowMeta> = records
        .iter()
        .map(|record| {
            let (ts, role) = project_meta(&record.value);
            RowMeta {
                off: record.start,
                len: record.end - record.start,
                bytes: record.end - record.start,
                ts,
                role,
                page: None,
            }
        })
        .collect();
    write_session(db, file, session, file_bytes, mtime, &rows)
}

pub fn remove_session(root: &Path, session: &str) {
    if let Some(db) = open_if_present(root) {
        let _ = db.execute("DELETE FROM entries WHERE session_id=?1", [session]);
        let _ = db.execute("DELETE FROM sessions WHERE session_id=?1", [session]);
    }
    note_mutation();
}

pub fn rename_session(root: &Path, from: &str, to: &str) {
    if let Some(db) = open_if_present(root) {
        let _ = db.execute("DELETE FROM entries WHERE session_id=?1", [to]);
        let _ = db.execute("DELETE FROM sessions WHERE session_id=?1", [to]);
        let _ = db.execute(
            "UPDATE entries SET session_id=?2 WHERE session_id=?1",
            params![from, to],
        );
        let _ = db.execute(
            "UPDATE sessions SET session_id=?2 WHERE session_id=?1",
            params![from, to],
        );
    }
    note_mutation();
}

/// Extracts a positive millisecond timestamp from any persisted transcript row,
/// regardless of role (`user`, `assistant`, `system`, `tool`, `error`, etc.).
pub fn row_timestamp_ms(value: &JsValue) -> Option<f64> {
    for key in ["ts", "timestamp", "createdAt"] {
        match value.get(key) {
            Some(JsValue::Number(n)) if n.is_finite() && *n > 0.0 => return Some(*n),
            Some(JsValue::String(raw)) => {
                let text = raw.to_string_lossy();
                let trimmed = text.trim();
                if let Ok(n) = trimmed.parse::<f64>() {
                    if n.is_finite() && n > 0.0 {
                        return Some(n);
                    }
                }
                if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(trimmed) {
                    let ms = dt.timestamp_millis() as f64;
                    if ms.is_finite() && ms > 0.0 {
                        return Some(ms);
                    }
                }
            }
            _ => {}
        }
    }
    None
}

fn query_last_ts_if_fresh(
    db: &Connection,
    session: &str,
    file_bytes: u64,
    mtime: i64,
) -> Option<Option<f64>> {
    let stored: Option<(i64, i64, i64)> = db
        .query_row(
            "SELECT file_bytes,file_mtime,rows FROM sessions WHERE session_id=?1",
            [session],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .ok()?;
    let (stored_bytes, stored_mtime, stored_rows) = stored?;
    if stored_bytes != file_bytes as i64 || stored_mtime != mtime {
        return None;
    }
    if stored_rows <= 0 {
        return Some(None);
    }
    let last: Option<f64> = db
        .query_row(
            "SELECT ts FROM entries WHERE session_id=?1 AND ts IS NOT NULL ORDER BY seq DESC LIMIT 1",
            [session],
            |row| row.get(0),
        )
        .optional()
        .ok()?;
    match last {
        Some(ts) if ts.is_finite() && ts > 0.0 => Some(Some(ts)),
        // Rows exist in the ledger without projected `ts` (e.g. `rows_from_ends`
        // or rows using `timestamp`/`createdAt`), so fall back to transcript scan.
        _ => None,
    }
}

const TIME_FIELDS: &[&str] = &["ts", "timestamp", "createdAt"];

type Summary = (usize, Option<f64>);
type SummaryCache = LruBudget<PathBuf, (FileStamp, Summary)>;

// Cache only counts and timestamps. A cold legacy ledger may include scalar
// JSONL rows, so its row count alone is not evidence of a valid transcript.
static SUMMARIES: std::sync::LazyLock<std::sync::Mutex<SummaryCache>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(SummaryCache::new(256, 256 * 1024)));

fn indexed_object_count(db: &Connection, session: &str, revision: &Metadata) -> Option<u32> {
    let tx = db.unchecked_transaction().ok()?;
    let count = fresh_count(&tx, session, revision)?;
    // Only validated object rows carry page metadata. A truncated or
    // mismatched ledger must fall back to normal streaming validation.
    let complete: bool = tx
        .query_row(
            "SELECT (SELECT count(*) FROM page_entries WHERE session_id=?1)=?2
             AND (SELECT off+len FROM entries WHERE session_id=?1 AND seq=?2-1)=?3",
            params![session, count, revision.len()],
            |r| r.get(0),
        )
        .ok()?;
    complete.then_some(count)
}

/// Reuse one read-only ledger handle on cache misses within a task-index request.
pub struct TranscriptSummaries<'a> {
    root: &'a Path,
    db: std::cell::OnceCell<Option<Connection>>,
}

impl<'a> TranscriptSummaries<'a> {
    pub fn new(root: &'a Path) -> Self {
        Self {
            root,
            db: std::cell::OnceCell::new(),
        }
    }

    pub fn count_and_last_timestamp(&self, session: &str) -> std::io::Result<Summary> {
        let path = transcript_path(self.root, session);
        let before = match file_stamp(&path) {
            Ok(stamp) => stamp,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((0, None)),
            Err(e) => return Err(e),
        };
        if let Ok(mut cache) = SUMMARIES.lock() {
            if let Some((stamp, summary)) = cache.get_touch(&path) {
                if *stamp == before {
                    return Ok(*summary);
                }
            }
        }
        let summary = self.read_summary(&path, session)?;
        if file_stamp(&path).is_ok_and(|after| after == before) {
            if let Ok(mut cache) = SUMMARIES.lock() {
                let cost =
                    path.as_os_str().len() + std::mem::size_of::<(PathBuf, FileStamp, Summary)>();
                cache.insert(path.clone(), (before, summary), cost as u64);
                cache.evict_excluding(&path);
            }
        }
        Ok(summary)
    }

    fn read_summary(&self, path: &Path, session: &str) -> std::io::Result<Summary> {
        if let Some(db) = self.db.get_or_init(|| open_existing(self.root)) {
            if let Ok(revision) = path.metadata() {
                if let Some(count) = indexed_object_count(db, session, &revision) {
                    // Older ledgers only project numeric ts. Newer rows using
                    // timestamp or createdAt take precedence.
                    let mut last = None;
                    let read = visit_jsonl_tail_reverse_projected(path, TIME_FIELDS, |row| {
                        last = row_timestamp_ms(&row);
                        last.is_none()
                    });
                    if matches!(read, Ok(true))
                        && path.metadata().is_ok_and(|now| {
                            stamp(&now) == stamp(&revision) && identity(&now) == identity(&revision)
                        })
                    {
                        return Ok((count as usize, last));
                    }
                }
            }
        }
        let mut count = 0;
        let mut last = None;
        visit_transcript_fields(path, Some(TIME_FIELDS), |row| {
            if matches!(row, JsValue::Object(_)) {
                count += 1;
                last = row_timestamp_ms(&row).or(last);
            }
        })?;
        Ok((count, last))
    }
}

fn scan_last_message_ts(path: &Path) -> Option<f64> {
    let mut found = None;
    let tail_ok = visit_jsonl_tail_reverse_projected(path, TIME_FIELDS, |row| {
        if let Some(ts) = row_timestamp_ms(&row) {
            found = Some(ts);
            return false;
        }
        true
    });
    if matches!(tail_ok, Ok(true)) {
        return found;
    }
    let mut last = None;
    if visit_transcript(path, |row| {
        if let Some(ts) = row_timestamp_ms(&row) {
            last = Some(ts);
        }
    })
    .is_ok()
    {
        return last;
    }
    None
}

/// Stamp-validated in-memory cache for resolving the last persisted message
/// timestamp of chat transcripts without re-reading unchanged files.
#[derive(Default)]
pub struct LastMessageTsCache {
    entries: HashMap<String, ((u64, i64), Option<f64>)>,
}

impl LastMessageTsCache {
    pub fn last_message_ts(
        &mut self,
        history_root: &Path,
        session_id: &str,
        db: &mut Option<Option<Connection>>,
    ) -> Option<f64> {
        if session_id.is_empty() || safe_stem(session_id.encode_utf16()) != session_id {
            return None;
        }
        let path = transcript_path(history_root, session_id);
        let Some(current_stamp) = path_stamp(&path) else {
            self.entries.remove(session_id);
            return None;
        };
        if current_stamp.0 == 0 {
            self.entries
                .insert(session_id.to_owned(), (current_stamp, None));
            return None;
        }
        if let Some((cached_stamp, cached_ts)) = self.entries.get(session_id) {
            if *cached_stamp == current_stamp {
                return *cached_ts;
            }
        }
        let conn = db.get_or_insert_with(|| open_existing(history_root));
        let resolved = conn
            .as_ref()
            .and_then(|c| query_last_ts_if_fresh(c, session_id, current_stamp.0, current_stamp.1))
            .unwrap_or_else(|| scan_last_message_ts(&path));
        self.entries
            .insert(session_id.to_owned(), (current_stamp, resolved));
        resolved
    }

    pub fn retain_sessions(&mut self, keep: &std::collections::HashSet<String>) {
        self.entries.retain(|sid, _| keep.contains(sid));
    }
}

/// One-shot lookup of the last persisted message timestamp across all roles
/// for a single session transcript.
pub fn last_message_ts(history_root: &Path, session_id: &str) -> Option<f64> {
    let mut cache = LastMessageTsCache::default();
    let mut db = None;
    cache.last_message_ts(history_root, session_id, &mut db)
}

/// Projects `ts`/`role` from one parsed row without retaining its body.
fn project_meta(value: &JsValue) -> (Option<f64>, Option<String>) {
    let ts = match value.get("ts") {
        Some(JsValue::Number(number)) => Some(*number),
        Some(JsValue::String(text)) => text.to_string_lossy().trim().parse::<f64>().ok(),
        _ => None,
    };
    let role = match value.get("role") {
        Some(JsValue::String(role)) => Some(role.to_string_lossy()),
        _ => None,
    };
    (ts, role)
}

fn meta_from_line(line: &str) -> (Option<f64>, Option<String>) {
    match json_project_object(line, &["ts", "role"]) {
        Ok(value) => project_meta(&value),
        Err(_) => (None, None),
    }
}

/// Builds row metadata from an encoded JSONL batch. `ends` are cumulative
/// byte offsets relative to the batch; `base_off` is the batch's absolute
/// position in the file.
pub fn rows_from_encoded(bytes: &[u8], ends: &[u64], base_off: u64) -> Vec<RowMeta> {
    let mut rows = Vec::with_capacity(ends.len());
    let mut start = 0usize;
    for (index, end) in ends.iter().enumerate() {
        let end = (*end).min(bytes.len() as u64) as usize;
        if end < start {
            break;
        }
        let mut body = &bytes[start..end];
        if body.last() == Some(&b'\n') {
            body = &body[..body.len() - 1];
        }
        let text = String::from_utf8_lossy(body);
        let text = if index == 0 {
            text.strip_prefix('\u{feff}').unwrap_or(&text)
        } else {
            &text
        };
        let page = if bytes.get(end.wrapping_sub(1)) == Some(&b'\n') && text.starts_with('{') {
            IndexedMeta::encode(text)
        } else {
            None
        };
        let (ts, role, page) = match page {
            Some((ts, role, page)) => (ts, role, Some(page)),
            None => {
                let (ts, role) = meta_from_line(text);
                (ts, role, None)
            }
        };
        rows.push(RowMeta {
            off: base_off + start as u64,
            len: (end - start) as u64,
            bytes: (end - start) as u64,
            ts,
            role,
            page,
        });
        start = end;
    }
    rows
}

/// Builds metadata from line ends alone. Used by the synchronous repository,
/// which keeps offsets but not the serialized bodies; `ts`/`role` stay empty
/// until a rebuild can project them.
pub fn rows_from_ends(ends: &[u64], base_off: u64) -> Vec<RowMeta> {
    let mut rows = Vec::with_capacity(ends.len());
    let mut previous = 0u64;
    for end in ends {
        if *end < previous {
            break;
        }
        rows.push(RowMeta {
            off: base_off + previous,
            len: *end - previous,
            bytes: *end - previous,
            ts: None,
            role: None,
            page: None,
        });
        previous = *end;
    }
    rows
}

/// Same as [`rows_from_ends`] but for the legacy `f64` line-end ledger.
pub fn rows_from_f64_ends(ends: &[f64], base_off: u64, total_bytes: u64) -> Vec<RowMeta> {
    let mut normalized = Vec::with_capacity(ends.len());
    let mut previous = 0.0_f64;
    for end in ends {
        if !end.is_finite() || *end < previous || *end > total_bytes as f64 {
            break;
        }
        normalized.push(*end as u64);
        previous = *end;
    }
    rows_from_ends(&normalized, base_off)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "multicc-history-index-db-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn body() -> (Vec<u8>, Vec<u64>) {
        let mut bytes = Vec::new();
        let mut ends = Vec::new();
        for (role, text, ts) in [
            ("user", "一", 1700000000000.0_f64),
            ("assistant", "二😀", 1700000001000.0),
            ("user", "三", 1700000002000.0),
        ] {
            bytes.extend_from_slice(
                format!("{{\"role\":\"{role}\",\"content\":\"{text}\",\"ts\":{ts}}}\n").as_bytes(),
            );
            ends.push(bytes.len() as u64);
        }
        (bytes, ends)
    }

    #[test]
    fn task_summary_preserves_object_count_timestamp_precedence_and_corruption_rules() {
        let root = temp_root("task-summary");
        let file = transcript_path(&root, "s");
        let read = || TranscriptSummaries::new(&root).count_and_last_timestamp("s");
        assert_eq!(read().unwrap(), (0, None));
        fs::write(&file, "[false,{\"ts\":7},null,{\"timestamp\":\"9\"}]").unwrap();
        assert_eq!(read().unwrap(), (2, Some(9.0)));
        let body = concat!(
            "{\"ts\":99,\"tools\":{\"$blob\":\"missing\"}}\n",
            "{\"ts\":0,\"createdAt\":\"1970-01-01T00:00:01Z\"}\n",
            "{\"content\":\"no timestamp\"}\n"
        );
        fs::write(&file, body).unwrap();
        assert_eq!(read().unwrap(), (3, Some(1000.0)));
        rebuild(&root, "s", &file).unwrap();
        assert_eq!(read().unwrap(), (3, Some(1000.0)));
        fs::write(&file, format!("{body}{{\"timestamp\":\"123\"}}\n{{")).unwrap();
        assert_eq!(read().unwrap(), (4, Some(123.0)));
        fs::write(&file, "{}\n{bad}\n{}\n").unwrap();
        assert!(read().is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn summary_rejects_non_object_rows_even_with_fresh_ledger() {
        let root = temp_root("summary-index");
        let file = transcript_path(&root, "s");
        let bad = b"null\n{\"ts\":123}\n";
        fs::write(&file, bad).unwrap();
        let rows = rows_from_encoded(bad, &[5, bad.len() as u64], 0);
        let (len, mtime) = path_stamp(&file).unwrap();
        replace_session(&root, "s", len, mtime, &rows).unwrap();
        let summaries = TranscriptSummaries::new(&root);
        assert!(summaries.count_and_last_timestamp("s").is_err());
        for ts in [123, 456] {
            let next = root.join("new");
            fs::write(&next, format!("{{\"ts\":{ts}}}\n")).unwrap();
            fs::rename(next, &file).unwrap();
            assert_eq!(
                summaries.count_and_last_timestamp("s").unwrap(),
                (1, Some(ts as f64))
            );
        }
        drop(summaries);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rows_match_the_encoded_batch() {
        let (bytes, ends) = body();
        let rows = rows_from_encoded(&bytes, &ends, 0);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].off, 0);
        assert_eq!(rows[0].len, ends[0]);
        assert_eq!(rows[1].role.as_deref(), Some("assistant"));
        assert_eq!(rows[2].off, ends[1]);
        assert_eq!(rows[2].ts, Some(1700000002000.0));
    }

    #[test]
    fn sizes_are_fresh_only_for_the_recorded_file() {
        let root = temp_root("fresh");
        let (bytes, ends) = body();
        let file = root.join("s.json");
        fs::write(&file, &bytes).unwrap();
        let (file_bytes, mtime) = path_stamp(&file).unwrap();
        let rows = rows_from_encoded(&bytes, &ends, 0);
        replace_session(&root, "s", file_bytes, mtime, &rows).unwrap();
        assert_eq!(
            sizes_if_fresh(&root, "s", file_bytes, mtime),
            Some(vec![ends[0], ends[1] - ends[0], ends[2] - ends[1]])
        );
        assert_eq!(sizes_if_fresh(&root, "s", file_bytes, mtime + 1), None);
        assert_eq!(sizes_if_fresh(&root, "missing", file_bytes, mtime), None);
    }

    #[test]
    fn window_accumulates_logical_bytes_newest_first() {
        let root = temp_root("window");
        let (bytes, ends) = body();
        let file = root.join("s.json");
        fs::write(&file, &bytes).unwrap();
        let (file_bytes, mtime) = path_stamp(&file).unwrap();
        let rows = rows_from_encoded(&bytes, &ends, 0);
        replace_session(&root, "s", file_bytes, mtime, &rows).unwrap();
        let all = window_if_fresh(&root, "s", file_bytes, mtime, 100, u64::MAX).unwrap();
        assert_eq!(all.len(), 3);
        assert_eq!(all[2].seq, 2);
        let newest = window_if_fresh(&root, "s", file_bytes, mtime, 1, u64::MAX).unwrap();
        assert_eq!(newest.len(), 1);
        assert_eq!(newest[0].seq, 2);
        // Budget 0 still keeps exactly the newest row.
        let one = window_if_fresh(&root, "s", file_bytes, mtime, 100, 0).unwrap();
        assert_eq!(one.len(), 1);
    }

    #[test]
    fn append_drops_replaced_tail_and_rebuilds_on_stale_base() {
        let root = temp_root("append");
        let (bytes, ends) = body();
        let file = root.join("s.json");
        fs::write(&file, &bytes).unwrap();
        let (file_bytes, mtime) = path_stamp(&file).unwrap();
        replace_session(
            &root,
            "s",
            file_bytes,
            mtime,
            &rows_from_encoded(&bytes, &ends, 0),
        )
        .unwrap();

        // Replace the last row: keep the first two lines.
        let base = fs::metadata(&file).unwrap();
        let keep = ends[1];
        let mut next = bytes[..keep as usize].to_vec();
        let tail = "{\"role\":\"assistant\",\"content\":\"新\",\"ts\":1700000003000}\n";
        next.extend_from_slice(tail.as_bytes());
        fs::write(&file, &next).unwrap();
        let (file_bytes, mtime) = path_stamp(&file).unwrap();
        let rows = rows_from_encoded(tail.as_bytes(), &[tail.len() as u64], keep);
        append_session(&root, "s", &base, keep, file_bytes, mtime, &rows, &file).unwrap();
        let sizes = sizes_if_fresh(&root, "s", file_bytes, mtime).unwrap();
        assert_eq!(sizes.len(), 3);
        assert_eq!(sizes[2], tail.len() as u64);

        // A stale expected base forces a rebuild from disk rather than a guess.
        let (fresh_bytes, fresh_mtime) = path_stamp(&file).unwrap();
        append_session(&root, "s", &base, 0, fresh_bytes, fresh_mtime, &[], &file).unwrap();
        assert_eq!(
            sizes_if_fresh(&root, "s", fresh_bytes, fresh_mtime)
                .unwrap()
                .len(),
            3
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn last_message_ts_uses_latest_persisted_row_across_all_roles_and_fallbacks() {
        let root = temp_root("last-ts");
        let file = root.join("s1.json");
        let rows_text = concat!(
            "{\"role\":\"user\",\"content\":\"hi\",\"ts\":1700000001000}\n",
            "{\"role\":\"assistant\",\"content\":\"err\",\"error\":true,\"ts\":1700000002500}\n",
            "{\"role\":\"system\",\"kind\":\"auto_route\",\"ts\":1700000003800}\n"
        );
        fs::write(&file, rows_text).unwrap();
        let (file_bytes, mtime) = path_stamp(&file).unwrap();
        let ends: Vec<u64> = rows_text
            .match_indices('\n')
            .map(|(i, _)| (i + 1) as u64)
            .collect();
        replace_session(
            &root,
            "s1",
            file_bytes,
            mtime,
            &rows_from_encoded(rows_text.as_bytes(), &ends, 0),
        )
        .unwrap();

        let mut cache = LastMessageTsCache::default();
        let mut db = None;
        assert_eq!(
            cache.last_message_ts(&root, "s1", &mut db),
            Some(1700000003800.0)
        );

        // Append an unindexed trailing row and a row without `ts` to test
        // stamp invalidation + reverse tail fallback.
        let updated = format!(
            "{rows_text}{{\"role\":\"tool\",\"timestamp\":1700000004900}}\n{{\"role\":\"system\",\"content\":\"no-ts\"}}\n"
        );
        fs::write(&file, &updated).unwrap();
        assert_eq!(
            cache.last_message_ts(&root, "s1", &mut db),
            Some(1700000004900.0)
        );

        // Legacy JSON array fallback.
        let legacy = root.join("legacy.json");
        fs::write(
            &legacy,
            "[{\"role\":\"user\",\"ts\":1700000010000},{\"role\":\"assistant\",\"ts\":1700000020000}]",
        )
        .unwrap();
        assert_eq!(last_message_ts(&root, "legacy"), Some(1700000020000.0));

        let _ = fs::remove_dir_all(&root);
    }
}

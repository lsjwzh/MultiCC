//! Message search over the existing v2 search database and transcript corpus.

use crate::{
    chat_history_file, chat_history_index, chat_history_index_db, js, search_diversity,
    search_tokens,
};
use rusqlite::{params, params_from_iter, Connection, OptionalExtension, Statement};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha1::{Digest, Sha1};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs::{self, File},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use unicode_normalization::UnicodeNormalization;

use super::{objects, text};

const SIGNATURE: &str = "bigram-v1|unicode61 tokenchars '_-.$+'";
const MARKER: &str = "native-message:";
const TAIL_MARKER: &str = "native-message-tail:";
const TAIL_STATE_VERSION: u32 = 1;
const LAG_LINES: usize = 3;
const HEAD_BYTES: u64 = 4096;
const WINDOW_BYTES: u64 = 16 * 1024;
const FULL_RECHECK_MS: i64 = 24 * 60 * 60 * 1000;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TailState {
    v: u32,
    off: u64,
    ord: i64,
    win: String,
    dir: String,
    dev: Option<u64>,
    ino: Option<u64>,
    full_at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SyncFileOutcome {
    updated: bool,
    incremental: bool,
}

enum StageOutcome {
    Skipped,
    Staged {
        incremental: bool,
        start_ord: i64,
        next_tail: Option<TailState>,
    },
}

enum ScanResult {
    Ok(VecDeque<(u64, i64)>),
    Failed(String),
}

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

fn folded(value: &str) -> String {
    value.nfkc().collect::<String>().to_lowercase()
}

fn is_searchable_session_id(id: &str) -> bool {
    !id.is_empty()
        && id != "_default"
        && id != "__gateway__"
        && !id.contains("__aux__")
        && chat_history_file::safe_stem(id.encode_utf16()) == id
}

#[cfg(unix)]
fn file_dev_ino(metadata: &fs::Metadata) -> (Option<u64>, Option<u64>) {
    use std::os::unix::fs::MetadataExt;
    (Some(metadata.dev()), Some(metadata.ino()))
}

#[cfg(not(unix))]
fn file_dev_ino(_metadata: &fs::Metadata) -> (Option<u64>, Option<u64>) {
    (None, None)
}

fn file_stamp(metadata: &fs::Metadata, dir: &str) -> (u64, i64, String) {
    let (size, modified) = chat_history_index_db::stamp(metadata);
    #[cfg(unix)]
    let stamp = {
        use std::os::unix::fs::MetadataExt;
        json!([size, modified, dir, metadata.dev(), metadata.ino()]).to_string()
    };
    #[cfg(not(unix))]
    let stamp = json!([size, modified, dir]).to_string();
    (size, modified, stamp)
}

fn read_slice(file: &mut File, pos: u64, len: usize) -> io::Result<Vec<u8>> {
    file.seek(SeekFrom::Start(pos))?;
    let mut buf = vec![0_u8; len];
    let mut got = 0;
    while got < len {
        let n = file.read(&mut buf[got..])?;
        if n == 0 {
            break;
        }
        got += n;
    }
    buf.truncate(got);
    Ok(buf)
}

/// Fingerprint of the file head and the window immediately preceding `offset`.
/// Proves the append-only prefix has not been shifted or rewritten before `offset`.
fn window_digest(file: &mut File, offset: u64) -> io::Result<String> {
    let mut hasher = Sha1::new();
    let head_len = HEAD_BYTES.min(offset) as usize;
    if head_len > 0 {
        hasher.update(read_slice(file, 0, head_len)?);
    }
    let tail_start = offset.saturating_sub(WINDOW_BYTES);
    let tail_len = (offset - tail_start) as usize;
    if tail_len > 0 {
        hasher.update(read_slice(file, tail_start, tail_len)?);
    }
    let hex = format!("{:x}", hasher.finalize());
    Ok(hex[..16.min(hex.len())].to_owned())
}

pub fn open(root: &Path) -> Result<Connection, String> {
    fn initialize(db: &mut Connection) -> rusqlite::Result<()> {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS search_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS search_chunk (
                id INTEGER PRIMARY KEY, scope TEXT NOT NULL, ref_id TEXT NOT NULL,
                ord INTEGER NOT NULL DEFAULT 0, item_id TEXT NOT NULL DEFAULT '',
                kind TEXT NOT NULL DEFAULT '', dir_id TEXT NOT NULL DEFAULT '',
                task_id TEXT NOT NULL DEFAULT '', text TEXT NOT NULL,
                content_hash TEXT NOT NULL, updated_at INTEGER NOT NULL DEFAULT 0,
                source_mtime INTEGER NOT NULL DEFAULT 0
             );
             CREATE UNIQUE INDEX IF NOT EXISTS search_chunk_unit ON search_chunk(scope, ref_id, ord);
             CREATE INDEX IF NOT EXISTS search_chunk_ref ON search_chunk(scope, ref_id);
             CREATE INDEX IF NOT EXISTS search_chunk_dir ON search_chunk(scope, dir_id);
             CREATE INDEX IF NOT EXISTS search_chunk_task ON search_chunk(scope, task_id);",
        )?;
        tx.execute_batch(r#"CREATE VIRTUAL TABLE IF NOT EXISTS search_fts USING
            fts5(tokens, content='', contentless_delete=1, detail=full, tokenize="unicode61 tokenchars '_-.$+'");"#)?;
        tx.execute(
            "INSERT OR IGNORE INTO search_meta VALUES ('signature', ?)",
            [SIGNATURE],
        )?;
        tx.pragma_update(None, "user_version", 2)?;
        tx.commit()
    }

    let path = root.join("search-index.sqlite");
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&path)
            .map_err(error)?;
    }
    let mut db = Connection::open(path).map_err(error)?;
    db.busy_timeout(Duration::from_secs(4)).map_err(error)?;
    let version: i64 = db
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(error)?;
    match version {
        0 => {
            db.pragma_update(None, "journal_mode", "WAL")
                .map_err(error)?;
            initialize(&mut db).map_err(error)?;
        }
        2 => {
            let signature: String = db
                .query_row(
                    "SELECT value FROM search_meta WHERE key = 'signature'",
                    [],
                    |row| row.get(0),
                )
                .map_err(error)?;
            if signature != SIGNATURE {
                return Err("unsupported message search index tokenizer".into());
            }
        }
        _ => return Err("unsupported message search index schema".into()),
    }
    Ok(db)
}

fn error(reason: impl std::fmt::Display) -> String {
    reason.to_string()
}

fn delete_session(db: &Connection, id: &str) -> rusqlite::Result<()> {
    db.execute(
        "DELETE FROM search_fts WHERE rowid IN (
            SELECT id FROM search_chunk WHERE scope = 'message' AND ref_id = ?
        )",
        [id],
    )?;
    db.execute(
        "DELETE FROM search_chunk WHERE scope = 'message' AND ref_id = ?",
        [id],
    )?;
    Ok(())
}

fn delete_session_from_ord(db: &Connection, id: &str, start_ord: i64) -> rusqlite::Result<()> {
    db.execute(
        "DELETE FROM search_fts WHERE rowid IN (
            SELECT id FROM search_chunk WHERE scope = 'message' AND ref_id = ?1 AND ord >= ?2
        )",
        params![id, start_ord],
    )?;
    db.execute(
        "DELETE FROM search_chunk WHERE scope = 'message' AND ref_id = ?1 AND ord >= ?2",
        params![id, start_ord],
    )?;
    Ok(())
}

fn delete_session_markers(db: &Connection, id: &str) -> rusqlite::Result<usize> {
    db.execute(
        "DELETE FROM search_meta WHERE key IN (?, ?, ?)",
        params![
            format!("{MARKER}{id}"),
            format!("{TAIL_MARKER}{id}"),
            format!("message-tail:{id}")
        ],
    )
}

fn read_tail_state(db: &Connection, id: &str) -> Result<Option<TailState>, String> {
    let key = format!("{TAIL_MARKER}{id}");
    let raw: Option<String> = db
        .query_row(
            "SELECT value FROM search_meta WHERE key = ?",
            [&key],
            |row| row.get(0),
        )
        .optional()
        .map_err(error)?;
    let Some(raw) = raw else {
        return Ok(None);
    };
    let Ok(state) = serde_json::from_str::<TailState>(&raw) else {
        return Ok(None);
    };
    if state.v != TAIL_STATE_VERSION || state.off == 0 || state.ord < 0 || state.win.is_empty() {
        return Ok(None);
    }
    Ok(Some(state))
}

fn existing_hashes_before(db: &Connection, id: &str, ord: i64) -> Result<HashSet<String>, String> {
    if ord <= 0 {
        return Ok(HashSet::new());
    }
    let mut statement = db
        .prepare(
            "SELECT content_hash FROM search_chunk
             WHERE scope = 'message' AND ref_id = ?1 AND ord < ?2",
        )
        .map_err(error)?;
    let rows = statement
        .query_map(params![id, ord], |row| row.get::<_, String>(0))
        .map_err(error)?;
    rows.collect::<rusqlite::Result<HashSet<_>>>()
        .map_err(error)
}

/// Delete the known session's chunks even when the corpus is otherwise empty.
pub fn remove(root: &Path, id: &str) -> Result<(), String> {
    if !root
        .join("search-index.sqlite")
        .try_exists()
        .map_err(error)?
    {
        return Ok(());
    }
    let mut database = open(root)?;
    let tx = database
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(error)?;
    delete_session(&tx, id).map_err(error)?;
    delete_session_markers(&tx, id).map_err(error)?;
    tx.commit().map_err(error)
}

/// Refresh all changed transcripts under `<root>/chat_history` and prune deleted ones.
/// Returns the number of sessions whose index entries were refreshed.
pub fn sync_all(root: &Path, sessions: &[Value]) -> Result<usize, String> {
    let mut db = open(root)?;
    refresh(&mut db, root, sessions)
}

/// Incrementally refresh a single session's transcript (or remove its index rows if deleted).
/// Returns `true` when the index changed for this session.
pub fn sync_session(root: &Path, session_id: &str, dir_id: &str) -> Result<bool, String> {
    if !is_searchable_session_id(session_id) {
        return Ok(false);
    }
    let mut db = open(root)?;
    let path = chat_history_file::transcript_path(&root.join("chat_history"), session_id);
    if !path.try_exists().map_err(error)? {
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(error)?;
        let had_chunks: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM search_chunk WHERE scope = 'message' AND ref_id = ?)",
                [session_id],
                |row| row.get::<_, i64>(0),
            )
            .map_err(error)?
            != 0;
        if had_chunks {
            delete_session(&tx, session_id).map_err(error)?;
        }
        let deleted_markers = delete_session_markers(&tx, session_id).map_err(error)?;
        tx.commit().map_err(error)?;
        return Ok(had_chunks || deleted_markers > 0);
    }
    let outcome = sync_file(&mut db, session_id, dir_id, &path, None)?;
    Ok(outcome.updated)
}

fn sync_file(
    db: &mut Connection,
    id: &str,
    dir: &str,
    path: &Path,
    known_marker: Option<&str>,
) -> Result<SyncFileOutcome, String> {
    let metadata = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Ok(SyncFileOutcome {
                updated: false,
                incremental: false,
            });
        }
        Err(err) => return Err(error(err)),
    };
    if !metadata.is_file() {
        return Ok(SyncFileOutcome {
            updated: false,
            incremental: false,
        });
    }
    let (_size, modified, stamp) = file_stamp(&metadata, dir);
    let key = format!("{MARKER}{id}");
    if let Some(marker) = known_marker {
        if marker == stamp {
            return Ok(SyncFileOutcome {
                updated: false,
                incremental: false,
            });
        }
    } else {
        let current_marker: Option<String> = db
            .query_row(
                "SELECT value FROM search_meta WHERE key = ?",
                [&key],
                |row| row.get(0),
            )
            .optional()
            .map_err(error)?;
        if current_marker.as_deref() == Some(stamp.as_str()) {
            return Ok(SyncFileOutcome {
                updated: false,
                incremental: false,
            });
        }
    }

    let tail_opt = read_tail_state(db, id)?;
    let mtime_ms = modified.div_euclid(1_000_000);
    let StageOutcome::Staged {
        incremental,
        start_ord,
        next_tail,
    } = stage_transcript(db, path, id, mtime_ms, dir, &metadata, tail_opt.as_ref())?
    else {
        return Ok(SyncFileOutcome {
            updated: false,
            incremental: false,
        });
    };

    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(error)?;
    if !path.symlink_metadata().is_ok_and(|current| {
        current.is_file() && chat_history_index_db::same_revision(&metadata, &current)
    }) {
        return Ok(SyncFileOutcome {
            updated: false,
            incremental: false,
        });
    }
    let indexed: Option<String> = tx
        .query_row(
            "SELECT value FROM search_meta WHERE key = ?",
            [&key],
            |row| row.get(0),
        )
        .optional()
        .map_err(error)?;
    if indexed.as_deref() == Some(stamp.as_str()) {
        return Ok(SyncFileOutcome {
            updated: false,
            incremental: false,
        });
    }

    if incremental {
        delete_session_from_ord(&tx, id, start_ord).map_err(error)?;
    } else {
        delete_session(&tx, id).map_err(error)?;
    }
    tx.execute(
        "INSERT INTO search_chunk
             (scope, ref_id, ord, item_id, kind, dir_id, task_id, text, content_hash, updated_at, source_mtime)
         SELECT 'message', ?1, ord, item_id, kind, ?2, task_id, text, content_hash, updated_at, ?3
         FROM search_message_stage ORDER BY ord",
        params![id, dir, mtime_ms],
    )
    .map_err(error)?;
    tx.execute(
        "INSERT INTO search_fts(rowid,tokens)
         SELECT chunk.id, stage.tokens
         FROM search_chunk AS chunk JOIN search_message_stage AS stage ON chunk.ord = stage.ord
         WHERE chunk.scope = 'message' AND chunk.ref_id = ?1 AND chunk.ord >= ?2",
        params![id, start_ord],
    )
    .map_err(error)?;
    tx.execute(
        "INSERT OR REPLACE INTO search_meta VALUES (?, ?)",
        [&key, &stamp],
    )
    .map_err(error)?;

    let tail_key = format!("{TAIL_MARKER}{id}");
    if let Some(tail_state) = next_tail {
        if let Ok(encoded) = serde_json::to_string(&tail_state) {
            tx.execute(
                "INSERT OR REPLACE INTO search_meta VALUES (?, ?)",
                [&tail_key, &encoded],
            )
            .map_err(error)?;
        }
    } else {
        tx.execute("DELETE FROM search_meta WHERE key = ?", [&tail_key])
            .map_err(error)?;
    }

    tx.commit().map_err(error)?;
    Ok(SyncFileOutcome {
        updated: true,
        incremental,
    })
}

fn refresh(db: &mut Connection, root: &Path, sessions: &[Value]) -> Result<usize, String> {
    let dirs = sessions
        .iter()
        .map(|r| (text(&r["id"]), text(&r["dirId"])))
        .collect::<HashMap<_, _>>();
    refresh_files(db, root, |id| {
        dirs.get(id).copied().unwrap_or("").to_owned()
    })
}

/// The standalone owner already indexes records by session ID. Look up only
/// transcripts actually present on disk without materializing a second table.
pub fn sync_records(
    root: &Path,
    sessions: &crate::session_records::RecordTable,
) -> Result<usize, String> {
    let mut db = open(root)?;
    refresh_files(&mut db, root, |id| session_directory(sessions, id))
}

pub fn session_directory(sessions: &crate::session_records::RecordTable, id: &str) -> String {
    match sessions
        .get(&js::JsString::from(id))
        .and_then(|row| row.get("dirId"))
    {
        Some(js::JsValue::String(dir)) => dir.to_string_lossy(),
        _ => String::new(),
    }
}

fn refresh_files(
    db: &mut Connection,
    root: &Path,
    directory: impl Fn(&str) -> String,
) -> Result<usize, String> {
    let history = root.join("chat_history");
    let files = match fs::read_dir(&history) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(err) => return Err(error(err)),
    };
    let markers = {
        let mut statement = db
            .prepare("SELECT key, value FROM search_meta WHERE substr(key, 1, ?) = ?")
            .map_err(error)?;
        let rows = statement
            .query_map(params![MARKER.len(), MARKER], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(error)?;
        rows.collect::<rusqlite::Result<HashMap<_, _>>>()
            .map_err(error)?
    };
    let mut found = HashSet::new();
    let mut refreshed = 0usize;
    for entry in files {
        let entry = entry.map_err(error)?;
        let path = entry.path();
        let Some(id) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        if path.extension().and_then(|ext| ext.to_str()) != Some("json")
            || !is_searchable_session_id(id)
            || !entry.file_type().map_err(error)?.is_file()
        {
            continue;
        }
        found.insert(id.to_owned());
        let dir = directory(id);
        let key = format!("{MARKER}{id}");
        let outcome = sync_file(db, id, &dir, &path, markers.get(&key).map(String::as_str))?;
        if outcome.updated {
            refreshed += 1;
        }
    }
    // The compatibility index may carry other corpora. Only prune this
    // producer's entries, and preserve the prior index if no source is present.
    if !found.is_empty() {
        for key in markers.keys() {
            let id = &key[MARKER.len()..];
            if found.contains(id) {
                continue;
            }
            let tx = db
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(error)?;
            if chat_history_file::transcript_path(&history, id)
                .try_exists()
                .map_err(error)?
            {
                continue;
            }
            delete_session(&tx, id).map_err(error)?;
            delete_session_markers(&tx, id).map_err(error)?;
            tx.commit().map_err(error)?;
        }
    }
    Ok(refreshed)
}

fn prepare_stage_table(tx: &rusqlite::Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS search_message_stage (
             ord INTEGER PRIMARY KEY, item_id TEXT NOT NULL, kind TEXT NOT NULL,
             task_id TEXT NOT NULL, text TEXT NOT NULL, content_hash TEXT NOT NULL UNIQUE,
             updated_at INTEGER NOT NULL, tokens TEXT NOT NULL
         );
         DELETE FROM search_message_stage;",
    )
}

fn scan_jsonl_into_stage(
    db: &mut Connection,
    file: &mut File,
    start_off: u64,
    start_ord: i64,
    mtime: i64,
    mut seen: HashSet<String>,
) -> Result<ScanResult, String> {
    if let Err(err) = file.seek(SeekFrom::Start(start_off)) {
        return Ok(ScanResult::Failed(err.to_string()));
    }
    let tx = db.transaction().map_err(error)?;
    prepare_stage_table(&tx).map_err(error)?;
    let mut ord = start_ord;
    let mut ring: VecDeque<(u64, i64)> = VecDeque::with_capacity(LAG_LINES + 1);
    let limit = chat_history_index::MAX_INDEX_RECORD_BYTES;
    let mut pos = start_off;
    let mut accepted = start_off > 0;
    let mut buf = Vec::new();
    let mut failed: Option<String> = None;

    {
        let mut insert = tx
            .prepare_cached(
                "INSERT OR IGNORE INTO search_message_stage
                 (ord,item_id,kind,task_id,text,content_hash,updated_at,tokens)
             VALUES (?,?,?,?,?,?,?,?)",
            )
            .map_err(error)?;
        let mut reader = BufReader::new(&mut *file);
        loop {
            buf.clear();
            let line_start = pos;
            let count = match (&mut reader)
                .take(limit.saturating_add(1))
                .read_until(b'\n', &mut buf)
            {
                Ok(n) => n,
                Err(err) => {
                    failed = Some(err.to_string());
                    break;
                }
            };
            if count == 0 {
                break;
            }
            if count as u64 > limit {
                failed = Some("history record exceeds the read budget".into());
                break;
            }
            pos = pos.saturating_add(count as u64);
            let complete = buf.last() == Some(&b'\n');
            if complete {
                buf.pop();
            }
            let raw_text = String::from_utf8_lossy(&buf);
            let line_text = if line_start == 0 {
                raw_text.strip_prefix('\u{feff}').unwrap_or(&raw_text)
            } else {
                &raw_text
            };
            if line_text.chars().all(js::string::is_js_whitespace_char) {
                continue;
            }
            match js::json_parse(line_text) {
                Ok(value @ js::JsValue::Object(_)) => {
                    accepted = true;
                    ring.push_back((line_start, ord));
                    if ring.len() > LAG_LINES {
                        ring.pop_front();
                    }
                    if let Err(err) = stage_message(&mut insert, &value, mtime, &mut ord, &mut seen)
                    {
                        return Err(error(err));
                    }
                }
                _ if !complete && accepted => break,
                Ok(_) => {
                    failed = Some("chat history line is not a message object".into());
                    break;
                }
                Err(_) => {
                    failed = Some("chat history line is not valid JSON".into());
                    break;
                }
            }
        }
    }

    if let Some(reason) = failed {
        return Ok(ScanResult::Failed(reason));
    }
    tx.commit().map_err(error)?;
    Ok(ScanResult::Ok(ring))
}

fn build_next_tail(
    file: &mut File,
    ring: &VecDeque<(u64, i64)>,
    fallback: Option<(u64, i64)>,
    dir: &str,
    metadata: &fs::Metadata,
    full_at: i64,
) -> Option<TailState> {
    let (resume_off, resume_ord) = ring.front().copied().or(fallback)?;
    if resume_off == 0 {
        return None;
    }
    let win = window_digest(file, resume_off).ok()?;
    let (dev, ino) = file_dev_ino(metadata);
    Some(TailState {
        v: TAIL_STATE_VERSION,
        off: resume_off,
        ord: resume_ord,
        win,
        dir: dir.to_owned(),
        dev,
        ino,
        full_at,
    })
}

// Build a bounded working set in SQLite's connection-local staging table.
// For JSONL transcripts with a verified tail state, scan only from the lagged
// byte offset; fall back safely to a full scan on rewrite, truncation, inode
// change, directory change, periodic full-recheck expiry, or legacy array files.
fn stage_transcript(
    db: &mut Connection,
    path: &Path,
    id: &str,
    mtime: i64,
    dir: &str,
    metadata: &fs::Metadata,
    tail_opt: Option<&TailState>,
) -> Result<StageOutcome, String> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(StageOutcome::Skipped),
        Err(err) => return Err(error(err)),
    };
    let is_array = match chat_history_file::starts_with_array(&mut file) {
        Ok(is_array) => is_array,
        Err(err) => {
            eprintln!("[multicc/task-search] transcript probe interrupted: {err}");
            return Ok(StageOutcome::Skipped);
        }
    };
    if is_array {
        return stage_messages_legacy(db, path, mtime);
    }

    let now = now_epoch_ms();
    let file_size = metadata.len();
    let (dev, ino) = file_dev_ino(metadata);
    let can_resume = tail_opt.filter(|tail| {
        tail.off > 0
            && file_size >= tail.off
            && tail.ord >= 0
            && tail.dir == dir
            && tail.dev == dev
            && tail.ino == ino
            && tail.full_at > 0
            && now.saturating_sub(tail.full_at) < FULL_RECHECK_MS
            && window_digest(&mut file, tail.off).ok().as_deref() == Some(tail.win.as_str())
    });

    if let Some(tail) = can_resume {
        let seen = existing_hashes_before(db, id, tail.ord)?;
        match scan_jsonl_into_stage(db, &mut file, tail.off, tail.ord, mtime, seen)? {
            ScanResult::Ok(ring) => {
                let next_tail = build_next_tail(
                    &mut file,
                    &ring,
                    Some((tail.off, tail.ord)),
                    dir,
                    metadata,
                    tail.full_at,
                );
                return Ok(StageOutcome::Staged {
                    incremental: true,
                    start_ord: tail.ord,
                    next_tail,
                });
            }
            ScanResult::Failed(_) => {
                // Fall back to a full rescan from byte 0 below.
            }
        }
    }

    match scan_jsonl_into_stage(db, &mut file, 0, 0, mtime, HashSet::new())? {
        ScanResult::Ok(ring) => {
            let next_tail = build_next_tail(&mut file, &ring, None, dir, metadata, now);
            Ok(StageOutcome::Staged {
                incremental: false,
                start_ord: 0,
                next_tail,
            })
        }
        ScanResult::Failed(err) => {
            eprintln!("[multicc/task-search] transcript scan interrupted: {err}");
            Ok(StageOutcome::Skipped)
        }
    }
}

fn stage_messages_legacy(
    db: &mut Connection,
    path: &Path,
    mtime: i64,
) -> Result<StageOutcome, String> {
    let tx = db.transaction().map_err(error)?;
    prepare_stage_table(&tx).map_err(error)?;
    let mut ord = 0_i64;
    let mut seen = HashSet::new();
    let mut failed = None;
    let scan = {
        let mut insert = tx
            .prepare_cached(
                "INSERT OR IGNORE INTO search_message_stage
                 (ord,item_id,kind,task_id,text,content_hash,updated_at,tokens)
             VALUES (?,?,?,?,?,?,?,?)",
            )
            .map_err(error)?;
        chat_history_file::visit_transcript(path, |row| {
            if failed.is_none() {
                failed = stage_message(&mut insert, &row, mtime, &mut ord, &mut seen).err();
            }
        })
    };
    if let Some(err) = failed {
        return Err(error(err));
    }
    if let Err(err) = scan {
        eprintln!("[multicc/task-search] transcript scan interrupted: {err}");
        return Ok(StageOutcome::Skipped);
    }
    tx.commit().map_err(error)?;
    Ok(StageOutcome::Staged {
        incremental: false,
        start_ord: 0,
        next_tail: None,
    })
}

fn stage_message(
    insert: &mut Statement<'_>,
    message: &js::JsValue,
    mtime: i64,
    ord: &mut i64,
    seen: &mut HashSet<String>,
) -> rusqlite::Result<()> {
    let value = |key| message.get(key).unwrap_or(&js::JsValue::Undefined);
    let js::JsValue::String(content) = value("content") else {
        return Ok(());
    };
    let role = js::js_to_string(value("role")).to_string_lossy();
    if !matches!(role.as_str(), "user" | "assistant") {
        return Ok(());
    }
    let message_id = if js::truthy(value("id")) {
        value("id")
    } else {
        value("messageId")
    };
    let message_id = if js::truthy(message_id) {
        js::js_to_string(message_id).to_string_lossy()
    } else {
        String::new()
    };
    let task = match value("taskId") {
        task @ (js::JsValue::String(_) | js::JsValue::Number(_)) => {
            js::js_to_string(task).to_string_lossy()
        }
        _ => String::new(),
    };
    let ts = match value("ts") {
        js::JsValue::Number(n) if *n > 0.0 => *n as i64,
        js::JsValue::String(s) => chrono::DateTime::parse_from_rfc3339(&s.to_string_lossy())
            .map(|date| date.timestamp_millis())
            .ok()
            .filter(|at| *at > 0)
            .unwrap_or(mtime),
        _ => mtime,
    };
    for start in (0..content.len()).step_by(340) {
        let piece = content.slice_units(start, start + 400);
        if piece.trim().len() >= 6 {
            let piece_ord = *ord;
            *ord += 1;
            let body = piece.to_string_lossy();
            let hash = format!("{:x}", Sha1::digest(body.as_bytes()));
            if seen.insert(hash.clone()) {
                let folded_body = folded(&body);
                insert.execute(params![
                    piece_ord,
                    message_id,
                    role,
                    task,
                    body,
                    hash,
                    ts,
                    search_tokens::index_tokens(&folded_body).join(" "),
                ])?;
            }
        }
        if start + 400 >= content.len() {
            break;
        }
    }
    Ok(())
}

fn escape_like(query: &str) -> String {
    let mut escaped = String::from("%");
    for ch in query.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped.push('%');
    escaped
}

fn locate(units: &[u16], term: &[u16]) -> Option<usize> {
    (!term.is_empty())
        .then(|| units.windows(term.len()).position(|w| w == term))
        .flatten()
}

fn snippet(body: &str, terms: &[&str]) -> Value {
    let original: Vec<_> = body.encode_utf16().collect();
    let lower: Vec<_> = body.to_lowercase().encode_utf16().collect();
    let needles = terms
        .iter()
        .map(|term| term.to_lowercase().encode_utf16().collect::<Vec<_>>())
        .collect::<Vec<_>>();
    let mut best = None;
    for needle in &needles {
        if best.is_none_or(|(_, length)| needle.len() > length) {
            if let Some(at) = locate(&lower, needle) {
                best = Some((at, needle.len()));
            }
        }
    }
    let collapse = |units: &[u16]| {
        String::from_utf16_lossy(units)
            .split(js::string::is_js_whitespace_char)
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    };
    let window = match best {
        Some((at, length)) => collapse(
            &original
                [at.saturating_sub(40).min(original.len())..(at + length + 40).min(original.len())],
        ),
        None => String::from_utf16_lossy(
            &collapse(&original)
                .encode_utf16()
                .take(200)
                .collect::<Vec<_>>(),
        ),
    };
    let lower: Vec<_> = window.to_lowercase().encode_utf16().collect();
    let mut ranges = Vec::new();
    for term in needles {
        let mut start = 0;
        while let Some(at) = locate(&lower[start..], &term) {
            let from = start + at;
            start = from + term.len();
            ranges.push((from, start));
        }
    }
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (from, to) in ranges {
        if let Some(end) = merged.last_mut().filter(|end| from <= end.1) {
            end.1 = end.1.max(to);
        } else {
            merged.push((from, to));
        }
    }
    json!({"text":window,"ranges":merged})
}

pub fn search(
    root: &Path,
    board: &Value,
    sessions: &[Value],
    request: &Value,
) -> Result<Value, String> {
    search_with_options(root, board, sessions, request, false)
}

pub fn search_with_options(
    root: &Path,
    board: &Value,
    sessions: &[Value],
    request: &Value,
    skip_refresh: bool,
) -> Result<Value, String> {
    let mut db = open(root)?;
    if !skip_refresh {
        refresh(&mut db, root, sessions)?;
    }
    let limit = request["limit"].as_u64().unwrap_or(20).clamp(1, 50);
    let query = text(&request["query"]);
    if query.trim().is_empty() {
        return Ok(json!([]));
    }
    let folded_query = folded(query);
    let expression = search_tokens::match_expression(&folded_query);
    let fts = expression.is_some();
    let (mut sql, mut args) = match expression {
        Some(expression) => (String::from("SELECT c.ref_id,c.item_id,c.kind,c.updated_at,c.text,c.content_hash,bm25(search_fts) FROM search_fts JOIN search_chunk c ON c.id=search_fts.rowid WHERE search_fts MATCH ? AND c.scope='message'"), vec![expression]),
        None => (String::from(r"SELECT c.ref_id,c.item_id,c.kind,c.updated_at,c.text,c.content_hash,0.0 FROM search_chunk c WHERE c.scope='message' AND c.text LIKE ? ESCAPE '\'"), vec![escape_like(query)]),
    };
    let kinds = json!(["user", "assistant"]);
    for (column, values) in [
        ("c.kind", request.get("kinds").unwrap_or(&kinds)),
        ("c.ref_id", &request["refIds"]),
    ] {
        if let Some(values) = values.as_array().filter(|values| !values.is_empty()) {
            sql.push_str(&format!(
                " AND {column} IN ({})",
                vec!["?"; values.len()].join(",")
            ));
            args.extend(values.iter().map(|v| text(v).to_owned()));
        }
    }
    if let Some(values) = request["excludeRefIds"]
        .as_array()
        .filter(|values| !values.is_empty())
    {
        sql.push_str(&format!(
            " AND c.ref_id NOT IN ({})",
            vec!["?"; values.len()].join(",")
        ));
        args.extend(values.iter().map(|v| text(v).to_owned()));
    }
    for (column, value) in [
        ("c.dir_id", &request["dirId"]),
        ("c.task_id", &request["taskId"]),
    ] {
        if let Some(value) = value.as_str().filter(|v| !v.is_empty()) {
            sql.push_str(&format!(" AND {column} = ?"));
            args.push(value.to_owned());
        }
    }
    sql.push_str(if fts {
        " ORDER BY 7 ASC, c.updated_at DESC LIMIT ?"
    } else {
        " ORDER BY c.updated_at DESC LIMIT ?"
    });
    args.push((limit * 4).min(50).to_string());

    let mut linked = HashMap::<&str, Vec<&Value>>::new();
    for task in objects(&board["tasks"]) {
        for reference in task["refs"].as_array().into_iter().flatten() {
            if let Some(sid) = reference["sessionId"]
                .as_str()
                .map(js::string::js_trim)
                .filter(|s| !s.is_empty())
            {
                let ids = linked.entry(sid).or_default();
                if !ids.contains(&&task["id"]) {
                    ids.push(&task["id"]);
                }
            }
        }
    }

    let mut terms = search_tokens::index_tokens(&folded_query);
    if terms.is_empty() {
        terms = search_tokens::weighted_terms(&folded_query)
            .into_keys()
            .collect();
    }
    let lower = query.to_lowercase();
    let mut statement = db.prepare(&sql).map_err(error)?;
    let mut rows = statement.query(params_from_iter(&args)).map_err(error)?;
    let mut hits = Vec::new();
    let mut candidates = Vec::new();
    while let Some(row) = rows.next().map_err(error)? {
        let sid: String = row.get(0).map_err(error)?;
        let msg: String = row.get(1).map_err(error)?;
        let kind: String = row.get(2).map_err(error)?;
        let updated: i64 = row.get(3).map_err(error)?;
        let body: String = row.get(4).map_err(error)?;
        let hash: String = row.get(5).map_err(error)?;
        let score: f64 = if fts {
            -row.get::<_, f64>(6).map_err(error)?
        } else {
            body.to_lowercase().matches(lower.as_str()).count() as f64 * 100.0
                + 10000.0 / (body.encode_utf16().count() as f64 + 100.0)
        };
        let score = (score * 1000.0 + 0.5).floor() / 1000.0;
        let ids = linked
            .get(sid.as_str())
            .map(Vec::as_slice)
            .unwrap_or_default();
        candidates.push(json!({"refId":sid,"score":score,"updatedAt":updated,"contentHash":hash}));
        hits.push(json!({"sessionId":sid,"messageId":msg,"kind":kind,"updatedAt":updated,"score":score,"taskIds":ids,"snippet":snippet(&body,&terms)}));
    }
    let order = search_diversity::rerank_order(
        &json!({
            "candidates":candidates,"limit":limit,"perRefQuota":3,"dedupeContentHash":true,
        })
        .to_string(),
    )?;
    Ok(json!(order
        .into_iter()
        .map(|i| &hits[i])
        .collect::<Vec<_>>()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::path::PathBuf;

    struct TempRoot(PathBuf);

    impl TempRoot {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "multicc-message-search-{label}-{}-{}",
                std::process::id(),
                now_epoch_ms()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(path.join("chat_history")).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }

        fn transcript(&self, id: &str) -> PathBuf {
            self.0.join("chat_history").join(format!("{id}.json"))
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn jsonl_line(id: &str, role: &str, content: &str, ts: i64) -> String {
        format!(
            "{}\n",
            json!({"id": id, "role": role, "content": content, "ts": ts})
        )
    }

    #[test]
    fn sync_all_indexes_changed_sessions_and_prunes_deleted() {
        let root = TempRoot::new("sync-all");
        fs::write(
            root.transcript("s1"),
            format!(
                "{}{}",
                jsonl_line("m1", "user", "排查网关连接池耗尽的问题", 1_700_000_001_000),
                jsonl_line(
                    "m2",
                    "assistant",
                    "已定位到 RedisPool 泄漏",
                    1_700_000_002_000
                )
            ),
        )
        .unwrap();
        fs::write(
            root.transcript("s2"),
            jsonl_line("m3", "user", "优化前端任务板筛选性能", 1_700_000_003_000),
        )
        .unwrap();

        let sessions = vec![
            json!({"id": "s1", "dirId": "d1"}),
            json!({"id": "s2", "dirId": "d2"}),
        ];
        assert_eq!(sync_all(root.path(), &sessions).unwrap(), 2);
        assert_eq!(sync_all(root.path(), &sessions).unwrap(), 0);

        let hits = search_with_options(
            root.path(),
            &Value::Null,
            &[],
            &json!({"query": "RedisPool"}),
            true,
        )
        .unwrap();
        assert_eq!(hits.as_array().unwrap().len(), 1);
        assert_eq!(hits[0]["sessionId"], "s1");

        // Delete s2 and re-sync: s2 should be pruned while s1 stays intact.
        fs::remove_file(root.transcript("s2")).unwrap();
        assert_eq!(sync_all(root.path(), &sessions).unwrap(), 0);
        let gone = search_with_options(
            root.path(),
            &Value::Null,
            &[],
            &json!({"query": "任务板筛选性能"}),
            true,
        )
        .unwrap();
        assert!(gone.as_array().unwrap().is_empty());
    }

    #[test]
    fn sync_session_supports_incremental_append_and_fallback_on_rewrite_and_truncation() {
        let root = TempRoot::new("incremental");
        let path = root.transcript("s-inc");
        let initial = [
            jsonl_line("m1", "user", "第一轮讨论数据库索引策略", 1_700_000_001_000),
            jsonl_line(
                "m2",
                "assistant",
                "建议使用复合索引加速查询",
                1_700_000_002_000,
            ),
            jsonl_line("m3", "user", "第二轮排查消息队列积压", 1_700_000_003_000),
            jsonl_line(
                "m4",
                "assistant",
                "增加消费者并发度可以缓解积压",
                1_700_000_004_000,
            ),
            jsonl_line("m5", "user", "第三轮核对缓存失效时间", 1_700_000_005_000),
        ]
        .concat();
        fs::write(&path, &initial).unwrap();

        let mut db = open(root.path()).unwrap();
        let first = sync_file(&mut db, "s-inc", "d1", &path, None).unwrap();
        assert_eq!(
            first,
            SyncFileOutcome {
                updated: true,
                incremental: false
            }
        );
        // Second call with unchanged file is a fast no-op.
        let noop = sync_file(&mut db, "s-inc", "d1", &path, None).unwrap();
        assert_eq!(
            noop,
            SyncFileOutcome {
                updated: false,
                incremental: false
            }
        );

        // Append two lines (including a duplicate of m1) without changing inode or prefix.
        {
            let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
            file.write_all(
                jsonl_line(
                    "m6",
                    "assistant",
                    "补充布隆过滤器防止缓存穿透",
                    1_700_000_006_000,
                )
                .as_bytes(),
            )
            .unwrap();
            file.write_all(
                jsonl_line("m7", "user", "第一轮讨论数据库索引策略", 1_700_000_007_000).as_bytes(),
            )
            .unwrap();
        }
        let appended = sync_file(&mut db, "s-inc", "d1", &path, None).unwrap();
        assert_eq!(
            appended,
            SyncFileOutcome {
                updated: true,
                incremental: true
            }
        );
        drop(db);

        let bloom_hits = search_with_options(
            root.path(),
            &Value::Null,
            &[],
            &json!({"query": "布隆过滤器"}),
            true,
        )
        .unwrap();
        assert_eq!(bloom_hits.as_array().unwrap().len(), 1);
        assert_eq!(bloom_hits[0]["messageId"], "m6");

        // Duplicate chunk from m7 must not produce a second copy in search_chunk.
        let dup_hits = search_with_options(
            root.path(),
            &Value::Null,
            &[],
            &json!({"query": "数据库索引策略"}),
            true,
        )
        .unwrap();
        let hit_ids: Vec<&str> = dup_hits
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|row| row["messageId"].as_str())
            .collect();
        assert!(hit_ids.contains(&"m1"), "expected m1 in hits: {hit_ids:?}");
        assert!(
            !hit_ids.contains(&"m7"),
            "duplicate m7 should be deduped from search_chunk: {hit_ids:?}"
        );
        let db = open(root.path()).unwrap();
        let m7_rows: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM search_chunk WHERE scope = 'message' AND ref_id = 's-inc' AND item_id = 'm7'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(m7_rows, 0);
        drop(db);

        // Rewrite prefix in place (changes bytes before resume offset -> falls back to full scan).
        let rewritten = [
            jsonl_line(
                "m1",
                "user",
                "彻底重写首行改成全新的量子加密协议讨论",
                1_700_000_010_000,
            ),
            jsonl_line(
                "m2",
                "assistant",
                "建议使用复合索引加速查询",
                1_700_000_002_000,
            ),
            jsonl_line("m3", "user", "第二轮排查消息队列积压", 1_700_000_003_000),
            jsonl_line(
                "m4",
                "assistant",
                "增加消费者并发度可以缓解积压",
                1_700_000_004_000,
            ),
            jsonl_line("m5", "user", "第三轮核对缓存失效时间", 1_700_000_005_000),
            jsonl_line(
                "m6",
                "assistant",
                "补充布隆过滤器防止缓存穿透",
                1_700_000_006_000,
            ),
        ]
        .concat();
        fs::write(&path, &rewritten).unwrap();
        let mut db = open(root.path()).unwrap();
        let after_rewrite = sync_file(&mut db, "s-inc", "d1", &path, None).unwrap();
        assert_eq!(
            after_rewrite,
            SyncFileOutcome {
                updated: true,
                incremental: false
            }
        );
        drop(db);

        let old_gone = search_with_options(
            root.path(),
            &Value::Null,
            &[],
            &json!({"query": "数据库"}),
            true,
        )
        .unwrap();
        assert!(old_gone.as_array().unwrap().is_empty());
        let new_present = search_with_options(
            root.path(),
            &Value::Null,
            &[],
            &json!({"query": "量子加密协议"}),
            true,
        )
        .unwrap();
        assert_eq!(new_present.as_array().unwrap().len(), 1);

        // Truncate file to 1 line -> falls back to full scan and removes pruned tail chunks.
        let truncated = jsonl_line(
            "m1",
            "user",
            "截断后只剩一条关于微服务熔断的记录",
            1_700_000_020_000,
        );
        fs::write(&path, &truncated).unwrap();
        let mut db = open(root.path()).unwrap();
        let after_truncate = sync_file(&mut db, "s-inc", "d1", &path, None).unwrap();
        assert_eq!(
            after_truncate,
            SyncFileOutcome {
                updated: true,
                incremental: false
            }
        );
        drop(db);

        let bloom_gone = search_with_options(
            root.path(),
            &Value::Null,
            &[],
            &json!({"query": "布隆过滤器"}),
            true,
        )
        .unwrap();
        assert!(bloom_gone.as_array().unwrap().is_empty());
        let breaker_present = search_with_options(
            root.path(),
            &Value::Null,
            &[],
            &json!({"query": "微服务熔断"}),
            true,
        )
        .unwrap();
        assert_eq!(breaker_present.as_array().unwrap().len(), 1);
    }

    #[test]
    fn search_with_options_respects_skip_refresh_and_exclude_ref_ids() {
        let root = TempRoot::new("skip-refresh");
        fs::write(
            root.transcript("s1"),
            jsonl_line("m1", "user", "检查支付回调签名校验逻辑", 1_700_000_001_000),
        )
        .unwrap();
        fs::write(
            root.transcript("s2"),
            jsonl_line(
                "m2",
                "assistant",
                "支付回调签名校验已支持 SHA256",
                1_700_000_002_000,
            ),
        )
        .unwrap();
        assert!(sync_session(root.path(), "s1", "d1").unwrap());
        assert!(sync_session(root.path(), "s2", "d1").unwrap());

        // Write s3 without syncing it yet.
        fs::write(
            root.transcript("s3"),
            jsonl_line(
                "m3",
                "user",
                "新增支付回调签名校验告警通知",
                1_700_000_003_000,
            ),
        )
        .unwrap();

        let board = json!({
            "tasks": {
                "tsk_1": {"id": "tsk_1", "refs": [{"sessionId": "s1"}]},
                "tsk_2": {"id": "tsk_2", "refs": [{"sessionId": "s2"}]}
            }
        });

        // skip_refresh = true must not scan s3 and must honor excludeRefIds.
        let filtered = search_with_options(
            root.path(),
            &board,
            &[],
            &json!({"query": "支付回调签名校验", "excludeRefIds": ["s1"]}),
            true,
        )
        .unwrap();
        let filtered_arr = filtered.as_array().unwrap();
        assert_eq!(filtered_arr.len(), 1);
        assert_eq!(filtered_arr[0]["sessionId"], "s2");
        assert_eq!(filtered_arr[0]["taskIds"], json!(["tsk_2"]));

        // skip_refresh = false refreshes corpus and discovers s3.
        let refreshed = search(
            root.path(),
            &board,
            &[],
            &json!({"query": "支付回调签名校验"}),
        )
        .unwrap();
        assert_eq!(refreshed.as_array().unwrap().len(), 3);
    }

    #[test]
    fn legacy_json_array_transcript_indexes_cleanly() {
        let root = TempRoot::new("legacy-array");
        fs::write(
            root.transcript("s-legacy"),
            json!([
                {"id": "a1", "role": "user", "content": "旧版数组格式的历史对话内容校验", "ts": 1_700_000_001_000_i64}
            ])
            .to_string(),
        )
        .unwrap();

        assert!(sync_session(root.path(), "s-legacy", "d1").unwrap());
        let hits = search_with_options(
            root.path(),
            &Value::Null,
            &[],
            &json!({"query": "历史对话内容校验"}),
            true,
        )
        .unwrap();
        assert_eq!(hits.as_array().unwrap().len(), 1);
        assert_eq!(hits[0]["sessionId"], "s-legacy");
    }
}

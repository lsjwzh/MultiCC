//! Message search over the existing v2 search database and transcript corpus.

use crate::{chat_history_file, chat_history_index_db, js, search_diversity, search_tokens};
use rusqlite::{params, params_from_iter, Connection, OptionalExtension, Statement};
use serde_json::{json, Value};
use sha1::{Digest, Sha1};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::Path,
    time::Duration,
};

use super::{objects, text};

const SIGNATURE: &str = "bigram-v1|unicode61 tokenchars '_-.$+'";
const MARKER: &str = "native-message:";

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
    tx.execute(
        "DELETE FROM search_meta WHERE key IN (?, ?)",
        params![format!("{MARKER}{id}"), format!("message-tail:{id}")],
    )
    .map_err(error)?;
    tx.commit().map_err(error)
}

fn refresh(db: &mut Connection, root: &Path, sessions: &[Value]) -> Result<(), String> {
    let history = root.join("chat_history");
    let files = match fs::read_dir(&history) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(error(err)),
    };
    let dirs = sessions
        .iter()
        .map(|r| (text(&r["id"]), text(&r["dirId"])))
        .collect::<HashMap<_, _>>();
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
    for entry in files {
        let entry = entry.map_err(error)?;
        let path = entry.path();
        let Some(id) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        if path.extension().and_then(|ext| ext.to_str()) != Some("json")
            || id == "_default"
            || id.contains("__aux__")
            || !entry.file_type().map_err(error)?.is_file()
            || chat_history_file::safe_stem(id.encode_utf16()) != id
        {
            continue;
        }
        found.insert(id.to_owned());
        let dir = dirs.get(id).copied().unwrap_or("");
        let metadata = entry.metadata().map_err(error)?;
        let (size, modified) = chat_history_index_db::stamp(&metadata);
        let key = format!("{MARKER}{id}");
        #[cfg(unix)]
        let stamp = {
            use std::os::unix::fs::MetadataExt;
            json!([size, modified, dir, metadata.dev(), metadata.ino()]).to_string()
        };
        #[cfg(not(unix))]
        let stamp = json!([size, modified, dir]).to_string();
        if markers.get(&key) == Some(&stamp) {
            continue;
        }
        if !stage_messages(db, &path, modified.div_euclid(1_000_000))? {
            continue;
        }
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(error)?;
        if !path.symlink_metadata().is_ok_and(|current| {
            current.is_file() && chat_history_index_db::same_revision(&metadata, &current)
        }) {
            continue;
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
            continue;
        }
        delete_session(&tx, id).map_err(error)?;
        tx.execute(
            "INSERT INTO search_chunk
                 (scope, ref_id, ord, item_id, kind, dir_id, task_id, text, content_hash, updated_at, source_mtime)
             SELECT 'message', ?1, ord, item_id, kind, ?2, task_id, text, content_hash, updated_at, ?3
             FROM search_message_stage ORDER BY ord",
            params![id, dir, modified.div_euclid(1_000_000)],
        ).map_err(error)?;
        tx.execute(
            "INSERT INTO search_fts(rowid,tokens)
             SELECT chunk.id, stage.tokens
             FROM search_chunk AS chunk JOIN search_message_stage AS stage ON chunk.ord = stage.ord
             WHERE chunk.scope = 'message' AND chunk.ref_id = ?",
            [id],
        )
        .map_err(error)?;
        tx.execute(
            "INSERT OR REPLACE INTO search_meta VALUES (?, ?)",
            [&key, &stamp],
        )
        .map_err(error)?;
        tx.commit().map_err(error)?;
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
            tx.execute("DELETE FROM search_meta WHERE key = ?", [key])
                .map_err(error)?;
            tx.commit().map_err(error)?;
        }
    }
    Ok(())
}

// Build a bounded working set in SQLite's connection-local staging table.
// No search results or source stamps change until the complete scan publishes.
fn stage_messages(db: &mut Connection, path: &Path, mtime: i64) -> Result<bool, String> {
    let tx = db.transaction().map_err(error)?;
    tx.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS search_message_stage (
             ord INTEGER PRIMARY KEY, item_id TEXT NOT NULL, kind TEXT NOT NULL,
             task_id TEXT NOT NULL, text TEXT NOT NULL, content_hash TEXT NOT NULL UNIQUE,
             updated_at INTEGER NOT NULL, tokens TEXT NOT NULL
         );
         DELETE FROM search_message_stage;",
    )
    .map_err(error)?;
    let mut ord = 0_i64;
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
                failed = stage_message(&mut insert, &row, mtime, &mut ord).err();
            }
        })
    };
    if let Some(err) = failed {
        return Err(error(err));
    }
    if let Err(err) = scan {
        eprintln!("[multicc/task-search] transcript scan interrupted: {err}");
        return Ok(false);
    }
    tx.commit().map_err(error)?;
    Ok(true)
}

fn stage_message(
    insert: &mut Statement<'_>,
    message: &js::JsValue,
    mtime: i64,
    ord: &mut i64,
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
            let body = piece.to_string_lossy();
            let hash = format!("{:x}", Sha1::digest(body.as_bytes()));
            insert.execute(params![
                *ord,
                message_id,
                role,
                task,
                body,
                hash,
                ts,
                search_tokens::index_tokens(&body).join(" "),
            ])?;
            *ord += 1;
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
    let mut db = open(root)?;
    refresh(&mut db, root, sessions)?;
    let limit = request["limit"].as_u64().unwrap_or(20).clamp(1, 50);
    let query = text(&request["query"]);
    let expression = search_tokens::match_expression(query);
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

    let mut terms = search_tokens::index_tokens(query);
    if terms.is_empty() {
        terms = search_tokens::weighted_terms(query).into_keys().collect();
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

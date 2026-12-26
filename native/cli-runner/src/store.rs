use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

pub const HISTORY_PAGE: usize = 5;

use multicc_core::{
    chat_history_budget::Budget,
    chat_history_cache::TranscriptCache,
    chat_history_file, chat_history_index_db as index_db,
    chat_history_maintenance::AUX_SESSION,
    js::{self, JsString, JsValue as V},
    quota_guard, random_id,
    session_records::{self, SessionDirectory, SessionRecords},
    state_file,
    task_shell::{chat::Rejection, reference::SNAPSHOT_BYTES},
    task_store::TaskStore,
};

pub struct Stored {
    pub record: V,
    pub cwd: PathBuf,
    pub native_id: String,
    pub history_path: PathBuf,
    pub messages: Vec<V>,
    pub hidden: HashSet<JsString>,
    pub token_usage: V,
}

pub fn records(owner: &SessionRecords) -> Result<Vec<V>, String> {
    owner.read(|tables| tables.sessions.values().cloned().collect())
}

pub fn lookup<'a>(records: &'a [V], session: &str) -> Option<&'a V> {
    records
        .iter()
        .rfind(|row| matches!(row.get("id"), Some(V::String(id)) if id == session))
}

fn transcript_stem(session: &str) -> Result<(), String> {
    if chat_history_file::safe_stem(session.encode_utf16()) != session {
        return Err("invalid chat session id".into());
    }
    Ok(())
}

fn token_usage_for(root: &Path, session: &str) -> V {
    #[cfg(unix)]
    type UsageStamp = (u64, u128, u64);
    #[cfg(not(unix))]
    type UsageStamp = ();
    struct CachedUsage {
        path: PathBuf,
        stamp: Option<UsageStamp>,
        data: V,
    }
    static CACHE: OnceLock<Mutex<Option<CachedUsage>>> = OnceLock::new();
    let path = root.join("token_usage.json");
    let stamp: Option<UsageStamp> = std::fs::metadata(&path).ok().and_then(|meta| {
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
    });
    let lock = CACHE.get_or_init(|| Mutex::new(None));
    if let Some(s) = stamp {
        if let Ok(guard) = lock.lock() {
            if let Some(cached) = guard.as_ref() {
                if cached.path == path && cached.stamp == Some(s) {
                    return cached.data.get(session).cloned().unwrap_or(V::Null);
                }
            }
        }
    }
    let data = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| js::json_parse(&text).ok())
        .unwrap_or(V::Null);
    let value = data.get(session).cloned().unwrap_or(V::Null);
    if let Some(s) = stamp {
        if let Ok(mut guard) = lock.lock() {
            *guard = Some(CachedUsage {
                path,
                stamp: Some(s),
                data,
            });
        }
    }
    value
}

fn gateway_transcript_cache() -> &'static Mutex<TranscriptCache> {
    static CACHE: OnceLock<Mutex<TranscriptCache>> = OnceLock::new();
    // Live chats own their messages separately. Keep only a small working
    // set of cold reads and pass larger transcripts straight to the caller.
    CACHE.get_or_init(|| Mutex::new(TranscriptCache::new(16, 16 * 1024 * 1024)))
}

pub fn expire_cold_transcripts() {
    if let Ok(mut cache) = gateway_transcript_cache().try_lock() {
        cache.expire_idle(std::time::Duration::from_secs(5 * 60));
    }
}

pub fn read_messages(path: &Path, session: &str) -> Result<Vec<V>, String> {
    let messages = match gateway_transcript_cache().lock() {
        Ok(mut cache) => match cache.read_owned(path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            other => other,
        },
        Err(_) => chat_history_file::read_transcript(path),
    };
    normalize_messages(messages, session)
}

fn normalize_messages(messages: std::io::Result<Vec<V>>, session: &str) -> Result<Vec<V>, String> {
    let mut messages = messages.map_err(|error| format!("cannot read chat history: {error}"))?;
    messages.retain(|message| matches!(message, V::Object(_)));
    for (index, message) in messages.iter_mut().enumerate() {
        legacy_message_id(message, session, index);
    }
    Ok(messages)
}

fn legacy_message_id(message: &mut V, session: &str, index: usize) {
    if js::truthy_opt(message.get("role")) && !js::truthy_opt(message.get("id")) {
        quota_guard::set(
            message,
            "id",
            V::from(multicc_core::message_page::disk_legacy_id(session, index)),
        );
    }
}

pub fn last_task_message(
    root: &Path,
    id: &str,
    board: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    transcript_stem(id)?;
    let path = chat_history_file::transcript_path(&root.join("chat_history"), id);
    let mut last = serde_json::Value::Null;
    chat_history_file::visit_transcript(&path, |row| {
        let task = text(&row, "taskId");
        if !task.is_empty()
            && !js::truthy_opt(row.get("inherited"))
            && !board["deletedTaskIds"]
                .as_array()
                .is_some_and(|ids| ids.iter().any(|id| id == &task))
        {
            last = serde_json::json!({"taskId":task,
            "taskName":row.get("taskName").map(js::to_serde),
            "content":row.get("content").and_then(|content| match content {
                V::String(text) => Some(text.truncate_units(120).to_string_lossy()), _ => None,
            })});
        }
    })
    .map_err(|error| format!("cannot read chat history: {error}"))?;
    Ok(last)
}

pub fn session_snapshot(
    root: &Path,
    session: &str,
    task: &str,
    active_turn: Option<&V>,
) -> Result<V, String> {
    transcript_stem(session)?;
    let path = chat_history_file::transcript_path(&root.join("chat_history"), session);
    multicc_core::task_shell::reference::snapshot_from_transcript(
        &path,
        session,
        &V::from(task),
        active_turn,
        SNAPSHOT_BYTES,
        true,
    )
    .map_err(|error| format!("cannot read chat history: {error}"))?
    .ok_or_else(|| "cannot read chat history: missing snapshot".to_string())
}

pub fn shell_history(
    root: &Path,
    all: &[V],
    shell_id: &str,
    session: &str,
    archive: bool,
) -> Result<Vec<V>, String> {
    TaskStore::with_chat_scope(
        &root.join("task-shells.sqlite"),
        shell_id,
        session,
        |id, directory| session_in_directory(all, id, directory),
        |store, session_ids| {
            let history_root = root.join("chat_history");
            let mut messages = Vec::new();
            for id in session_ids {
                transcript_stem(&id)?;
                let hidden = if archive {
                    HashSet::new()
                } else {
                    chat_history_file::read_hidden_ids(&chat_history_file::visibility_path(
                        &history_root,
                        &id,
                    ))
                    .map_err(|error| format!("cannot read chat visibility: {error}"))?
                };
                let transcript =
                    read_messages(&chat_history_file::transcript_path(&history_root, &id), &id)?;
                for mut row in transcript {
                    if matches!(row.get("id"), Some(V::String(id)) if hidden.contains(id)) {
                        continue;
                    }
                    let source_id = row
                        .get("id")
                        .filter(|value| js::truthy(value))
                        .cloned()
                        .unwrap_or_else(|| V::from("live-turn"));
                    let mut combined_id = JsString::from_rust_str(&format!("{id}:"));
                    combined_id.push(&js::js_to_string(&source_id));
                    quota_guard::set(&mut row, "id", V::String(combined_id));
                    quota_guard::set(&mut row, "sourceSessionId", V::from(id.clone()));
                    quota_guard::set(&mut row, "sourceMessageId", source_id);
                    let streaming = id == session && row.get("streaming") == Some(&V::Bool(true));
                    quota_guard::set(&mut row, "streaming", V::Bool(streaming));
                    messages.push(row);
                }
                messages.sort_by(shell_message_order);
                // One extra row lets the wire page report that older messages
                // exist without retaining all linked transcripts in memory.
                let overflow = messages.len().saturating_sub(HISTORY_PAGE + 1);
                messages.drain(..overflow);
            }
            for row in &mut messages {
                apply_shell_attribution(store, row)?;
            }
            Ok(messages)
        },
    )
}

pub fn session_in_directory(all: &[V], id: &str, directory: Option<&serde_json::Value>) -> bool {
    lookup(all, id).is_some_and(|record| {
        record.get("taskExecutionSlot") != Some(&V::Bool(true))
            && record.get("dirId").map(js::to_serde).as_ref() == directory
    })
}

pub fn replay_shell_input(
    root: &Path,
    owner: &SessionRecords,
    shell: Option<&str>,
    session: &str,
    shared: bool,
    message: &V,
) -> Result<Option<V>, Rejection> {
    let all = records(owner).map_err(|error| Rejection::state("task_shell_failed", error))?;
    TaskStore::replay_chat_input(
        &root.join("task-shells.sqlite"),
        shell,
        session,
        shared,
        |id, directory| session_in_directory(&all, id, directory),
        message,
    )
}

pub fn shell_message_order(left: &V, right: &V) -> std::cmp::Ordering {
    let time = |row: &V| {
        let number = js::js_to_number(row.get("ts").unwrap_or(&V::Undefined));
        if number.is_nan() {
            0.0
        } else {
            number
        }
    };
    let streaming = |row: &V| row.get("streaming") == Some(&V::Bool(true));
    time(left)
        .partial_cmp(&time(right))
        .unwrap_or(std::cmp::Ordering::Equal)
        .then_with(|| streaming(left).cmp(&streaming(right)))
}

pub fn apply_shell_attribution(store: &TaskStore, row: &mut V) -> Result<(), String> {
    let (Some(session), Some(turn)) = (
        optional_text(row, "sourceSessionId"),
        optional_text(row, "turnId"),
    ) else {
        return Ok(());
    };
    let attribution = store.chat_turn_attribution(&session, &turn)?;
    if let Some(task_id) = attribution["taskId"].as_str() {
        quota_guard::set(row, "taskId", V::from(task_id));
        if !attribution["taskName"].is_null() {
            quota_guard::set(row, "taskName", js::from_serde(&attribution["taskName"]));
        }
        let operation = attribution
            .get("operationId")
            .filter(|value| js::serde::truthy(value))
            .map_or(V::Null, js::from_serde);
        quota_guard::set(row, "attributionOperationId", operation);
        quota_guard::set(row, "attributionOverridden", V::Bool(true));
    }
    Ok(())
}

pub fn restore_with<F>(
    owner: &SessionRecords,
    root: &Path,
    home: &Path,
    package: &Path,
    session: &str,
    mut update_record: F,
) -> Result<Stored, String>
where
    F: FnMut(&SessionRecords, &str, &mut dyn FnMut(&mut V)) -> Result<V, String>,
{
    // Reject ambiguous ids before resolving the shared history pathname.
    transcript_stem(session)?;
    let key = JsString::from(session);
    let mut record = owner
        .session(&key)?
        .filter(public_chat)
        .ok_or("chat session disappeared before restoration")?;
    let cwd = resolve_cwd(&record, root, home, package, session)?;
    let history_root = root.join("chat_history");
    let history_path = chat_history_file::transcript_path(&history_root, session);
    // The live session owns its history until eviction. Do not retain a
    // second parsed copy in the cold-read cache or hold its lock during I/O.
    if let Ok(mut cache) = gateway_transcript_cache().lock() {
        cache.invalidate(&history_path);
    }
    let messages = normalize_messages(chat_history_file::read_transcript(&history_path), session)?;
    let hidden = chat_history_file::read_hidden_ids(&chat_history_file::visibility_path(
        &history_root,
        session,
    ))
    .map_err(|error| format!("cannot read chat visibility: {error}"))?;
    let token_usage = token_usage_for(root, session);
    if native_id(&record).is_none() && is_claude(&record) {
        let mut id = Some(random_id::random_uuid_v4().map_err(|error| error.to_string())?);
        record = update_record(owner, session, &mut |record: &mut V| {
            if native_id(record).is_none() && is_claude(record) {
                if let Some(id) = id.take() {
                    quota_guard::set(record, "cliSessionId", V::from(id));
                }
            }
        })?;
    }
    let native_id = native_id(&record).unwrap_or_default();
    Ok(Stored {
        record,
        cwd,
        native_id,
        history_path,
        messages,
        hidden,
        token_usage,
    })
}

pub fn public_chat(record: &V) -> bool {
    matches!(record, V::Object(_))
        && record.get("taskExecutionSlot") != Some(&V::Bool(true))
        && (!js::truthy_opt(record.get("kind")) || text(record, "kind") == "chat")
}

fn native_id(record: &V) -> Option<String> {
    optional_text(record, "cliSessionId").or_else(|| optional_text(record, "_streamSessionId"))
}

pub fn resolve_cwd(
    record: &V,
    root: &Path,
    home: &Path,
    package: &Path,
    session: &str,
) -> Result<PathBuf, String> {
    let path = optional_text(record, "cwd").map(PathBuf::from);
    let tree = optional_text(record, "worktreePath").map(PathBuf::from);
    let directory = session_records::session_directory(
        true,
        &text(record, "type"),
        &text(record, "workspaceState"),
        || {
            Ok::<_, String>(
                js::truthy_opt(record.get("loginFlow"))
                    && path.as_ref().is_some_and(|path| path.is_dir()),
            )
        },
        || Ok(tree.as_ref().is_some_and(|path| path.is_dir())),
    )?;
    Ok(match directory {
        SessionDirectory::Aux => path.unwrap_or_else(|| package.to_owned()),
        SessionDirectory::Gateway => {
            let path = path.unwrap_or_else(|| home.join(".multicc/gateway"));
            std::fs::create_dir_all(&path)
                .map_err(|error| format!("cannot create chat workspace: {error}"))?;
            path
        }
        SessionDirectory::Worktree => tree.expect("existing worktree"),
        SessionDirectory::Login => path.expect("existing login workspace"),
        SessionDirectory::Home => home.to_owned(),
        SessionDirectory::Unavailable => {
            root.join("unavailable-workspaces")
                .join(session_records::unavailable_workspace_stem(
                    &JsString::from(session),
                ))
        }
    })
}

pub fn write_history(path: &Path, messages: &mut Vec<V>) -> Result<(), state_file::WriteFailure> {
    let root = path.parent().unwrap_or_else(|| Path::new("."));
    let budget = Budget::for_path(path);
    let encoded = budget.encode(root, messages.clone());
    let result = state_file::write_bytes_atomic_traced(
        path,
        &encoded.bytes,
        state_file::FILE_MODE,
        state_file::DIR_MODE,
    );
    // Stages after rename can report a durability error even when the new
    // image is already visible. Keep replay aligned with that committed image.
    use state_file::WriteStage;
    let published = result.as_ref().map_or_else(
        |failure| {
            matches!(
                failure.stage,
                WriteStage::ChmodTarget | WriteStage::OpenDirectory | WriteStage::FsyncDirectory
            )
        },
        |_| true,
    );
    if published {
        messages.drain(..encoded.dropped);
        for (index, json) in encoded.replacements {
            if let Ok(value) = js::json_parse(&json) {
                messages[index] = value;
            }
        }
        let session = path.file_stem().unwrap_or_default().to_string_lossy();
        if budget.aux {
            index_db::remove_session(root, AUX_SESSION);
        } else if let Some((file_bytes, mtime)) = index_db::path_stamp(path) {
            let mut rows = index_db::rows_from_encoded(&encoded.bytes, &encoded.ends, 0);
            for (row, size) in rows.iter_mut().zip(encoded.logical) {
                row.bytes = size;
            }
            let _ = index_db::replace_session(root, &session, file_bytes, mtime, &rows);
        }
        index_db::note_mutation();
    }
    if let Ok(mut cache) = gateway_transcript_cache().lock() {
        cache.invalidate(path);
    }
    result
}

pub fn optional_text(value: &V, field: &str) -> Option<String> {
    match value.get(field) {
        Some(V::String(text)) if !text.is_empty() => Some(text.to_string_lossy()),
        _ => None,
    }
}

pub fn text(value: &V, field: &str) -> String {
    optional_text(value, field).unwrap_or_default()
}

pub fn role(message: &V) -> Option<&JsString> {
    match message.get("role") {
        Some(V::String(role)) => Some(role),
        _ => None,
    }
}

pub fn cli(record: &V) -> String {
    optional_text(record, "cli").unwrap_or_else(|| "claude".into())
}

pub fn is_claude(record: &V) -> bool {
    multicc_core::cli_capability::name_of(&cli(record)) == "claude"
}

pub fn is_codex(record: &V) -> bool {
    multicc_core::cli_capability::name_of(&cli(record)) == "codex"
}

/// Every Codex chat turn now runs the resident App Server; the old `codex
/// exec` chat lane was deleted (`codex-exp` is an input alias of `codex`).
pub fn is_codex_app(record: &V) -> bool {
    is_codex(record)
}

pub fn supported_cli_name(cli: &str) -> bool {
    matches!(
        multicc_core::cli_capability::name_of(cli).as_str(),
        "claude"
            | "codex"
            | "agy"
            | "opencode"
            | "grok"
            | "zcode"
            | "qoder"
            | "codebuddy"
            | "kimi"
            | "dsh"
            | "commandcode"
            | "pi"
            | "builtin"
    )
}

pub fn is_supported_chat_cli(record: &V) -> bool {
    supported_cli_name(&cli(record))
}

pub fn display_name(cli: &str) -> String {
    multicc_core::cli_capability::family_of(cli)
        .map(|family| family.name.to_owned())
        .unwrap_or_else(|| cli.to_owned())
}

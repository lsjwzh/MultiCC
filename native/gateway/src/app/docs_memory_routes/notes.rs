use super::{now_ms, Reply, ReplyError, Route};
use crate::app::{workspace_stream, App};
use multicc_core::{
    docs_memory_routes::{self as policy, files},
    js::{self, serde::truthy, JsString},
    random_id::random_uuid_v4,
    state_file,
};
use serde_json::{json, Value};
use std::{
    fs,
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::UNIX_EPOCH,
};

pub(super) fn memory_root(app: &App) -> PathBuf {
    if let Some(path) = std::env::var_os("MULTICC_MEMORY_ROOT").filter(|path| !path.is_empty()) {
        let path = PathBuf::from(path);
        return if path.is_absolute() {
            path
        } else {
            std::env::current_dir()
                .unwrap_or_else(|_| app.package_root.clone())
                .join(path)
        };
    }
    // Installed gateways must write to their writable data directory. Honor an
    // existing pre-split memory store beside the old package on upgrade.
    let legacy = app.package_root.join("memories");
    let writable = app.data_root.join("memories");
    if !writable.exists() && legacy.is_dir() {
        legacy
    } else {
        writable
    }
}

pub(super) fn mtime(meta: &fs::Metadata) -> f64 {
    meta.modified().ok().map_or(0.0, |time| {
        time.duration_since(UNIX_EPOCH).map_or_else(
            |error| -error.duration().as_secs_f64() * 1000.0,
            |duration| duration.as_secs_f64() * 1000.0,
        )
    })
}

fn label(record: &Value) -> &Value {
    record
        .get("label")
        .filter(|value| truthy(value))
        .unwrap_or(&record["id"])
}

pub(super) fn append_event(
    workspace: &workspace_stream::WorkspaceStream,
    root: &Path,
    session: &Value,
    kind: &str,
    detail: String,
) {
    let Some(id) = session["dirId"]
        .as_str()
        .filter(|id| files::safe_segment(id))
    else {
        return;
    };
    let event = json!({
        "ts":now_ms(), "type":kind, "sessionId":session["id"],
        "sessionLabel":label(session), "detail":detail,
    });
    if let Err(error) = workspace_stream::append(workspace, root, id, event) {
        eprintln!("[multicc/notes] append event: {error}");
    }
}

pub(super) fn directory(app: &App, route: Route, id: &str, body: &Value) -> Reply {
    let dir = app
        .session_records()
        .and_then(|records| records.directory(&JsString::from(id)))
        .map_err(ReplyError::storage)?
        .as_ref()
        .map(js::to_serde);
    if route == Route::NotesEventsGet {
        return if dir.is_some() {
            Ok((200, json!({"events":workspace_stream::recent(app, id)})))
        } else {
            Err(ReplyError::new(404, "directory not found"))
        };
    }
    let dir = dir
        .ok_or_else(|| ReplyError::memo(404, "memo_directory_not_found", "directory not found"))?;
    if route == Route::MemoSendPost {
        return prepare_send(app, id, body);
    }
    if !files::safe_segment(id) {
        return Err(memo_io("unsafe directory id"));
    }
    let root = memory_root(app);
    let relative = format!("{id}/memo.md");
    let file = root.join(&relative);
    let workspace = dir["path"].as_str().map(Path::new);
    if route == Route::MemoGet {
        if root.exists() {
            match files::target(&root, &relative, false, true) {
                Ok(target) => match target.read() {
                    Ok((text, meta)) => {
                        return Ok((
                            200,
                            json!({"path":file,"text":text,"mtime":mtime(&meta),"exists":true}),
                        ))
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(memo_io(error)),
                },
                Err(files::Error::MissingParent) => {}
                Err(error) => return Err(memo_io(format!("{error:?}"))),
            }
        }
        if let Some(legacy) = workspace.map(|path| path.join("multicc.memo.md")) {
            if fs::symlink_metadata(&legacy).is_ok_and(|meta| meta.is_file()) {
                let bytes = fs::read(legacy).map_err(memo_io)?;
                files::ensure_scope(&root, Path::new(id)).map_err(memo_io)?;
                let target = files::target(&root, &relative, true, true)
                    .map_err(|error| memo_io(format!("{error:?}")))?;
                let text = String::from_utf8_lossy(&bytes);
                let meta = target.write(&text).map_err(memo_io)?;
                return Ok((
                    200,
                    json!({"path":file,"text":text,"mtime":mtime(&meta),"exists":true}),
                ));
            }
        }
        return Ok((200, json!({"path":file,"text":"","mtime":0,"exists":false})));
    }
    let text = body["text"]
        .as_str()
        .ok_or_else(|| ReplyError::memo(400, "memo_text_invalid", "text must be a string"))?;
    if text.len() > policy::MEMO_MAX_BYTES {
        return Err(ReplyError::memo(
            413,
            "memo_too_large",
            "memo too large (>5MB)",
        ));
    }
    if !workspace.is_some_and(Path::exists) {
        return Err(ReplyError::memo(
            400,
            "memo_directory_path_missing",
            "directory path missing",
        ));
    }
    files::ensure_scope(&root, Path::new(id)).map_err(memo_io)?;
    let target = files::target(&root, &relative, true, true)
        .map_err(|error| memo_io(format!("{error:?}")))?;
    let meta = target.write(text).map_err(memo_io)?;
    Ok((200, json!({"path":file,"mtime":mtime(&meta)})))
}

fn memo_io(error: impl std::fmt::Display) -> ReplyError {
    eprintln!("[multicc/memo] {error}");
    ReplyError::memo(500, "internal_error", "internal_error")
}

fn prepare_send(app: &App, id: &str, body: &Value) -> Reply {
    let text = policy::trimmed_text(body.get("text"));
    if text.is_empty() {
        return Err(ReplyError::memo(400, "memo_text_required", "text required"));
    }
    let session = policy::trimmed_text(body.get("sessionId"));
    if session.is_empty() {
        return Err(ReplyError::memo(
            400,
            "memo_session_required",
            "sessionId required",
        ));
    }
    let target = app
        .session_records()
        .and_then(|records| records.session(&JsString::from(session.as_str())))
        .map_err(memo_io)?
        .as_ref()
        .map(js::to_serde)
        .filter(|row| row["taskExecutionSlot"] != true)
        .ok_or_else(|| ReplyError::memo(404, "memo_session_not_found", "session not found"))?;
    if target["dirId"] != id {
        return Err(ReplyError::memo(
            400,
            "memo_session_mismatch",
            "session is not in this directory",
        ));
    }
    if target["kind"] != "chat" {
        return Err(ReplyError::memo(
            400,
            "memo_session_kind_invalid",
            "只能发送到 chat 类型的会话",
        ));
    }
    Ok((200, json!({"sessionId":session,"text":text})))
}

pub(super) async fn send_memo(app: &Arc<App>, id: &str, text: &str) -> Result<(), String> {
    let shell =
        crate::ws_chat_native::shell_registry(app, json!({"op":"open","sessionId":id})).await?;
    let shell_id = shell["id"].as_str().ok_or("missing task shell")?;
    let client_msg_id = random_uuid_v4().map_err(|error| error.to_string())?;
    crate::ws_chat_native::shell_delivery(
        app,
        json!({
            "op":"message", "shellId":shell_id,
            "body":{"clientMsgId":client_msg_id,"intent":"work","text":text},
        }),
    )
    .await?;
    Ok(())
}

static NOTES_WRITE: Mutex<()> = Mutex::new(());

fn read_notes(root: &Path) -> Result<Vec<Value>, String> {
    match fs::read(root.join("notes.json")) {
        Ok(bytes) => {
            multicc_core::json_lenient::from_slice(&bytes).map_err(|error| error.to_string())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(vec![]),
        Err(error) => Err(error.to_string()),
    }
}

fn edit_notes<T>(
    root: &Path,
    update: impl FnOnce(&mut Vec<Value>) -> Result<(T, bool), String>,
) -> Result<T, String> {
    let _lock = NOTES_WRITE
        .lock()
        .map_err(|_| "notes lock is unavailable")?;
    let mut notes = read_notes(root)?;
    let (result, changed) = update(&mut notes)?;
    if changed {
        state_file::write_json_atomic(&root.join("notes.json"), &Value::Array(notes))
            .map_err(|error| error.to_string())?;
    }
    Ok(result)
}

pub(crate) fn notes_for(root: &Path, session: &str) -> Result<Vec<Value>, String> {
    Ok(read_notes(root)?
        .into_iter()
        .filter(|note| belongs_to(note, session))
        .collect())
}

fn belongs_to(note: &Value, session: &str) -> bool {
    note["fromSessionId"] == session || note["toSessionId"] == session
}

fn pending_for(note: &Value, session: &Value) -> bool {
    &note["toSessionId"] == session && !truthy(&note["delivered"])
}

/// The session owner supplies the directory-checked source and destination
/// from its current record transaction.
pub(crate) fn create_note(
    workspace: &workspace_stream::WorkspaceStream,
    root: &Path,
    source: &Value,
    target: &Value,
    text: &str,
) -> Result<(Value, usize), String> {
    let note = json!({
        "id":random_uuid_v4().map_err(|error| error.to_string())?,
        "dirId":source["dirId"],
        "fromSessionId":source["id"], "fromLabel":label(source), "toSessionId":target["id"],
        "body":text, "ts":now_ms(), "delivered":false, "deliveredAt":null,
    });
    let pending = edit_notes(root, |notes| {
        notes.push(note.clone());
        Ok((
            notes
                .iter()
                .filter(|note| pending_for(note, &target["id"]))
                .count(),
            true,
        ))
    })?;
    append_event(
        workspace,
        root,
        source,
        "note",
        format!("→ {}", js::serde::js_string(label(target))),
    );
    Ok((note, pending))
}

pub(crate) fn purge_notes(root: &Path, session: &str) -> Result<(), String> {
    edit_notes(root, |notes| {
        let count = notes.len();
        notes.retain(|note| !belongs_to(note, session));
        Ok(((), count != notes.len()))
    })
}

/// Called once after native turn admission. Restore the note rows through the
/// same owner on the next turn if reading or committing this update fails.
pub(crate) fn take_pending_notes(
    workspace: &workspace_stream::WorkspaceStream,
    root: &Path,
    record: &Value,
) -> Result<Option<(String, usize)>, String> {
    use multicc_core::message_composer::{clip_notes, NOTES_PREFIX, NOTES_SUFFIX};
    let id = &record["id"];
    let (selected, remaining) = edit_notes(root, |notes| {
        let mut selected = Vec::new();
        let now = now_ms();
        for note in notes
            .iter_mut()
            .filter(|note| pending_for(note, id))
            .take(10)
        {
            note["delivered"] = json!(true);
            note["deliveredAt"] = json!(now);
            selected.push(note.clone());
        }
        let remaining = notes.iter().filter(|note| pending_for(note, id)).count();
        let changed = !selected.is_empty();
        Ok(((selected, remaining), changed))
    })?;
    if selected.is_empty() {
        return Ok(None);
    }
    let mut prompt = String::from(NOTES_PREFIX);
    for note in &selected {
        prompt.push_str(&format!(
            "- From \"{}\": {}\n",
            js::serde::js_string(&note["fromLabel"]),
            js::serde::js_string(&note["body"])
        ));
    }
    prompt.push_str(NOTES_SUFFIX);
    append_event(
        workspace,
        root,
        record,
        "note_delivered",
        format!("{} 条留言已送达", selected.len()),
    );
    let prompt = clip_notes(js::JsString::from_rust_str(&prompt)).to_string_lossy();
    Ok(Some((prompt, remaining)))
}

//! Visibility changes use the transcript owner's ordering boundary. The
//! transcript and its byte index remain the archive used by native resume.
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::Arc,
};

use multicc_core::{
    chat_history_file as file, chat_history_frame,
    js::{self, JsString, JsValue as V},
    quota_guard,
    state_file::WriteStage,
    task_store::TaskStore,
};
use serde_json::json;

mod context_level;
mod rotation;

pub(crate) use context_level::context_level;
pub(super) use rotation::{
    auto_rotate_idle_if_needed, consume_rotation, pending_checkpoint, pending_rotation,
};

use super::{error_frame, frames, store, value, App, Host, HISTORY_PAGE};

#[derive(Debug)]
pub(crate) enum HistoryError {
    SessionMissing,
    MessageMissing,
    ScopeChanged,
    Storage(String),
}

impl From<String> for HistoryError {
    fn from(error: String) -> Self {
        Self::Storage(error)
    }
}

enum Change {
    Clear(usize),
    Hide { source: String, message: JsString },
}

struct Source {
    id: String,
    hidden: HashSet<JsString>,
    rows: Vec<V>,
}

impl Source {
    fn read(root: &Path, id: String) -> Result<Self, String> {
        if file::safe_stem(id.encode_utf16()) != id {
            return Err("invalid history session identifier".into());
        }
        let rows = store::read_messages(&file::transcript_path(root, &id), &id)?;
        let hidden = file::read_hidden_ids(&file::visibility_path(root, &id))
            .map_err(|error| format!("cannot read chat visibility: {error}"))?;
        Ok(Self { id, hidden, rows })
    }

    fn visible(&self) -> impl DoubleEndedIterator<Item = (&JsString, &V)> {
        self.rows.iter().filter_map(|row| match row.get("id") {
            Some(V::String(id)) if !self.hidden.contains(id) => Some((id, row)),
            _ => None,
        })
    }
}

fn scope(
    root: &Path,
    all: &[V],
    id: &str,
    shell: Option<&str>,
) -> Result<Vec<String>, HistoryError> {
    if let Some(shell) = shell {
        return TaskStore::with_chat_scope(
            &root.join("task-shells.sqlite"),
            shell,
            id,
            |id, directory| store::session_in_directory(all, id, directory),
            |_, ids| Ok(ids),
        )
        .map_err(|error| match error.as_str() {
            "shell_not_found"
            | "task_not_found"
            | "task_not_linked"
            | "source_session_missing"
            | "Execution is outside this shell"
            | "Tasks must belong to the same project"
            | "invalid shellId" => HistoryError::ScopeChanged,
            _ => HistoryError::Storage(error),
        });
    }
    if store::lookup(all, id).is_some_and(store::public_chat) {
        Ok(vec![id.to_owned()])
    } else {
        Err(HistoryError::SessionMissing)
    }
}

fn selection(
    sources: &[Source],
    change: &Change,
    shell: bool,
) -> Result<(usize, HashMap<String, HashSet<JsString>>), HistoryError> {
    let keep = match change {
        Change::Hide { source, message } => {
            let source = sources
                .iter()
                .find(|entry| &entry.id == source)
                .ok_or(HistoryError::ScopeChanged)?;
            if !source.visible().any(|(key, _)| key == message) {
                return Err(HistoryError::MessageMissing);
            }
            return Ok((
                1,
                HashMap::from([(source.id.clone(), HashSet::from([message.clone()]))]),
            ));
        }
        Change::Clear(keep) => *keep,
    };
    let mut completed = Vec::new();
    let mut total = 0;
    for source in sources {
        for (id, row) in source.visible() {
            let eligible = !js::truthy_opt(row.get("_interim"))
                && (!shell || !id.as_str_lossy().starts_with("live-"));
            if eligible || !shell {
                total += 1;
            }
            if eligible {
                completed.push((&source.id, id, row));
            }
        }
    }
    if shell {
        completed.sort_by(|left, right| store::shell_message_order(left.2, right.2));
    }
    let mut selected: HashMap<String, HashSet<JsString>> = HashMap::new();
    let removed = completed.len().saturating_sub(keep);
    for (source, id, _) in completed.into_iter().take(removed) {
        selected
            .entry(source.clone())
            .or_default()
            .insert(id.clone());
    }
    Ok((total, selected))
}

fn reset(
    rows: Vec<V>,
    has_more: bool,
    keep: usize,
    removed: usize,
    retained: usize,
    shell: Option<&str>,
) -> V {
    let fitted = chat_history_frame::fit(&rows, has_more, &Default::default());
    let mut event = value(json!({
        "type":"chat_history_reset",
        "keep":keep,
        "removedCount":removed,
        "retainedCount":retained,
        "hasMore":fitted.has_more,
        "displayOnly":true,
    }));
    quota_guard::set(&mut event, "messages", V::Array(fitted.messages));
    if fitted.dropped > 0 || fitted.clipped {
        quota_guard::set(&mut event, "byteBudgetTruncated", V::Bool(true));
    }
    if let Some(shell) = shell {
        quota_guard::set(&mut event, "shellId", V::from(shell));
    }
    event
}

impl Host {
    /// Hide one original message id. Shared-shell routes must resolve the
    /// source and authorize it before calling this owner.
    pub(crate) async fn hide_history_message(
        &self,
        app: &Arc<App>,
        session: &str,
        message: &str,
    ) -> Result<(), HistoryError> {
        run_change(
            app,
            session,
            None,
            Change::Hide {
                source: session.to_owned(),
                message: JsString::from(message),
            },
            None,
        )
        .await
    }

    pub(crate) async fn hide_shell_history_message(
        &self,
        app: &Arc<App>,
        execution: &str,
        shell_id: &str,
        source: &str,
        message: &str,
    ) -> Result<(), HistoryError> {
        run_change(
            app,
            execution,
            Some(shell_id),
            Change::Hide {
                source: source.to_owned(),
                message: JsString::from(message),
            },
            None,
        )
        .await
    }

    /// Unified write boundary for appending imported/handoff messages to a
    /// session transcript. Serializes against active turns and visibility
    /// mutations, reads legacy formatted JSON arrays and JSONL through
    /// `store::read_messages` (failing closed on corrupted files), updates the
    /// live in-memory session snapshot when loaded, and persists via
    /// `store::write_history` (retention budget, byte index, and cache
    /// invalidation).
    pub(crate) async fn append_imported_messages(
        &self,
        data_root: &Path,
        session_id: &str,
        imported: Vec<V>,
    ) -> Result<usize, String> {
        if imported.is_empty() {
            return Ok(0);
        }
        if file::safe_stem(session_id.encode_utf16()) != session_id {
            return Err("invalid chat session id".into());
        }
        let count = imported.len();
        let _lifecycle = self.lock_lifecycle(session_id).await;
        let _history_order = self.history_order.lock().await;
        let mut loaded = match self.loaded(session_id).await {
            Some(state) => Some(state.lock_owned().await),
            None => None,
        };
        if let Some(ref mut state) = loaded {
            let mut messages = std::mem::take(&mut state.stored.messages);
            let prev_len = messages.len();
            let path = state.stored.history_path.clone();
            messages.extend(imported);
            let (mut messages, saved) = tokio::task::spawn_blocking(move || {
                let saved = store::write_history(&path, &mut messages);
                (messages, saved)
            })
            .await
            .map_err(|error| error.to_string())?;
            let pre_rename_failure = saved.as_ref().is_err_and(|failure| {
                !matches!(
                    failure.stage,
                    WriteStage::ChmodTarget
                        | WriteStage::OpenDirectory
                        | WriteStage::FsyncDirectory
                )
            });
            if pre_rename_failure {
                messages.truncate(prev_len);
            }
            state.stored.messages = messages;
            saved.map_err(|failure| format!("{:?}: {}", failure.stage, failure.error))?;
            return Ok(count);
        }

        let path = file::transcript_path(&data_root.join("chat_history"), session_id);
        let sid = session_id.to_owned();
        tokio::task::spawn_blocking(move || {
            let mut messages = store::read_messages(&path, &sid)?;
            messages.extend(imported);
            store::write_history(&path, &mut messages)
                .map_err(|failure| format!("{:?}: {}", failure.stage, failure.error))
        })
        .await
        .map_err(|error| error.to_string())??;
        Ok(count)
    }

    async fn change_history(
        &self,
        app: &App,
        id: &str,
        shell_id: Option<&str>,
        change: Change,
        connection: Option<u64>,
    ) -> Result<(), HistoryError> {
        let owner = app.session_records()?;
        let root = app.data_root.clone();
        let id_owned = id.to_owned();
        let shell_owned = shell_id.map(str::to_owned);
        let initial = tokio::task::spawn_blocking({
            let owner = owner.clone();
            let root = root.clone();
            let id = id_owned.clone();
            let shell = shell_owned.clone();
            move || scope(&root, &store::records(&owner)?, &id, shell.as_deref())
        })
        .await
        .map_err(|error| HistoryError::Storage(error.to_string()))??;

        // The admission lock prevents a session from being replaced or
        // removed. Sort only the locking order; equal timestamps in a shell
        // still use the linked-source order from the TaskStore.
        let mut lock_order = initial.clone();
        lock_order.sort_unstable();
        let mut lifecycle_guards = Vec::with_capacity(lock_order.len());
        for source in &lock_order {
            lifecycle_guards.push(self.lock_lifecycle(source).await);
        }
        let _history_order = self.history_order.lock().await;
        let mut loaded = HashMap::new();
        for source in &lock_order {
            if let Some(state) = self.loaded(source).await {
                loaded.insert(source.clone(), state.lock_owned().await);
            }
        }
        let _records = self.records.lock().await;

        let (all, mut sources, total, mut selected, change) = tokio::task::spawn_blocking({
            let root = root.clone();
            let initial = initial.clone();
            move || {
                let all = store::records(&owner)?;
                if scope(&root, &all, &id_owned, shell_owned.as_deref())? != initial {
                    return Err(HistoryError::ScopeChanged);
                }
                let history = root.join("chat_history");
                let sources = initial
                    .into_iter()
                    .map(|id| Source::read(&history, id))
                    .collect::<Result<Vec<_>, _>>()?;
                let (total, selected) = selection(&sources, &change, shell_owned.is_some())?;
                Ok((all, sources, total, selected, change))
            }
        })
        .await
        .map_err(|error| HistoryError::Storage(error.to_string()))??;

        let history = root.join("chat_history");
        let changed = !selected.is_empty();
        let mut persisted = 0;
        let mut affected = HashSet::new();
        let mut failure = None;
        for source in &mut sources {
            let Some(ids) = selected.remove(&source.id) else {
                continue;
            };
            let path = file::visibility_path(&history, &source.id);
            let mut next = source.hidden.clone();
            next.extend(ids.iter().cloned());
            let (next, result) = tokio::task::spawn_blocking(move || {
                let result = file::write_hidden_ids(&path, &next);
                (next, result)
            })
            .await
            .map_err(|error| HistoryError::Storage(error.to_string()))?;
            let published = result.as_ref().map_or_else(
                |failure| {
                    matches!(
                        failure.stage,
                        WriteStage::ChmodTarget
                            | WriteStage::OpenDirectory
                            | WriteStage::FsyncDirectory
                    )
                },
                |_| true,
            );
            if published {
                persisted += ids.len();
                affected.insert(source.id.clone());
                source.hidden = next;
                if let Some(state) = loaded.get_mut(&source.id) {
                    state.stored.hidden = source.hidden.clone();
                }
                match &change {
                    Change::Hide { message: key, .. } => self.publish(
                        &source.id,
                        V::object(vec![
                            ("type", V::from("chat_msg_deleted")),
                            ("id", V::String(key.clone())),
                            ("displayOnly", V::Bool(true)),
                        ]),
                        false,
                    ),
                    Change::Clear(keep) => {
                        let (rows, has_more) = if let Some(state) = loaded.get(&source.id) {
                            let (page, more, _, _, _) =
                                frames::history_page(&source.id, state, false, None);
                            (page, more)
                        } else {
                            let mut rows = source.visible().rev();
                            let mut page: Vec<_> = rows
                                .by_ref()
                                .take(HISTORY_PAGE)
                                .map(|(_, row)| row.clone())
                                .collect();
                            page.reverse();
                            (page, rows.next().is_some())
                        };
                        let local_removed = ids.len();
                        let retained = source.visible().count();
                        let event = reset(rows, has_more, *keep, local_removed, retained, None);
                        if shell_id.is_some() && source.id == id {
                            if let Some(wire) = super::wire(&event) {
                                self.hub.publish_except(&source.id, wire.into(), connection);
                            }
                        } else {
                            self.publish(&source.id, event, false);
                        }
                    }
                }
            }
            if let Err(error) = result {
                failure = Some(HistoryError::Storage(format!(
                    "chat visibility write failed at {:?}: {}",
                    error.stage, error.error
                )));
                break;
            }
        }

        self.refresh_related_history(&root, &all, &affected, &change, connection)
            .await;
        if let (Change::Clear(keep), Some(connection)) = (change, connection) {
            if let Some(shell_id) = shell_id {
                let shell = shell_id.to_owned();
                let id = id.to_owned();
                let page = tokio::task::spawn_blocking(move || {
                    store::shell_history(&root, &all, &shell, &id, false)
                })
                .await
                .map_err(|error| HistoryError::Storage(error.to_string()))??;
                let start = page.len().saturating_sub(HISTORY_PAGE);
                let page = page.into_iter().skip(start).collect();
                self.send(
                    connection,
                    reset(
                        page,
                        start > 0,
                        keep,
                        persisted,
                        total - persisted,
                        Some(shell_id),
                    ),
                );
            } else if !changed {
                if let Some(state) = loaded.get(id) {
                    let (page, has_more, _, _, _) = frames::history_page(id, state, false, None);
                    self.send(connection, reset(page, has_more, keep, 0, total, None));
                }
            }
        }
        failure.map_or(Ok(()), Err)
    }

    async fn refresh_related_history(
        &self,
        root: &Path,
        all: &[V],
        affected: &HashSet<String>,
        change: &Change,
        initiator: Option<u64>,
    ) {
        if affected.is_empty() {
            return;
        }
        let watchers: Vec<_> = self
            .hub
            .history_watchers()
            .into_iter()
            .filter(|watch| {
                Some(watch.connection) != initiator && !affected.contains(&watch.execution)
            })
            .collect();
        if watchers.is_empty() {
            return;
        }
        let event = match change {
            Change::Hide { source, message } => V::object(vec![
                ("type", V::from("chat_msg_deleted")),
                ("id", V::String(message.clone())),
                ("sourceSessionId", V::from(source.as_str())),
                ("displayOnly", V::Bool(true)),
            ]),
            // Ask linked views to replay their own merged page. A page of the
            // source transcript would replace messages from other executions.
            Change::Clear(_) => value(json!({
                "type":"chat_history_reset","displayOnly":true
            })),
        };
        let Some(event) = super::wire(&event) else {
            return;
        };
        let event = hyper::body::Bytes::from(event);
        let root = root.join("task-shells.sqlite");
        let all = all.to_vec();
        let affected = affected.clone();
        let hub = Arc::clone(&self.hub);
        let result = tokio::task::spawn_blocking(move || {
            for watch in watchers {
                // Links may have changed since this socket attached. Use the
                // same read-only scope admission used for reconnect history.
                let _ = TaskStore::with_chat_scope(
                    &root,
                    &watch.shell,
                    &watch.execution,
                    |id, directory| store::session_in_directory(&all, id, directory),
                    |_, sources| {
                        if sources.iter().any(|source| affected.contains(source)) {
                            hub.refresh_history_watch(&watch, event.clone());
                        }
                        Ok(())
                    },
                );
            }
        })
        .await;
        if let Err(error) = result {
            eprintln!("[multicc-gateway] linked history refresh failed: {error}");
        }
    }
}

async fn run_change(
    app: &Arc<App>,
    id: &str,
    shell_id: Option<&str>,
    change: Change,
    connection: Option<u64>,
) -> Result<(), HistoryError> {
    let app = Arc::clone(app);
    let id = id.to_owned();
    let shell = shell_id.map(str::to_owned);
    // HTTP disconnect and socket shutdown can drop the caller while an atomic
    // replacement is in progress. The owner task keeps its guards through
    // both the durable commit and the corresponding live update.
    tokio::spawn(async move {
        app.native_chat
            .change_history(&app, &id, shell.as_deref(), change, connection)
            .await
    })
    .await
    .map_err(|error| HistoryError::Storage(error.to_string()))?
}

pub(super) async fn clear(
    app: &Arc<App>,
    id: &str,
    shell_id: Option<&str>,
    connection: u64,
    message: &V,
) {
    let host = &app.native_chat;
    let preserve_history = message.get("preserveHistory") == Some(&V::Bool(true));
    let messages_before_clear = {
        let history_dir = app.data_root.join("chat_history");
        let session_id = id.to_owned();
        tokio::task::spawn_blocking(move || {
            Source::read(&history_dir, session_id).ok().map(|source| {
                source
                    .visible()
                    .map(|(_, row)| js::to_serde(row))
                    .collect::<Vec<_>>()
            })
        })
        .await
        .ok()
        .flatten()
        .unwrap_or_default()
    };
    if preserve_history {
        let app_rot = Arc::clone(app);
        let session = id.to_owned();
        let result = tokio::spawn(async move { rotation::rotate(&app_rot, &session).await })
            .await
            .map_err(|error| error.to_string())
            .and_then(|result| result);
        if let Err(error) = result {
            eprintln!("[multicc-gateway] context rotation failed ({id}): {error}");
            host.send(
                connection,
                error_frame(
                    "NATIVE_CONTEXT_ROTATION_FAILED",
                    "native context rotation failed",
                ),
            );
        } else if !messages_before_clear.is_empty() {
            let app_for_distill = Arc::clone(app);
            let sid = id.to_owned();
            tokio::spawn(async move {
                let _ = crate::app::memory_auto::enqueue_history_distill(
                    &app_for_distill,
                    &sid,
                    &messages_before_clear,
                    "rotate",
                )
                .await;
            });
        }
        return;
    }
    let shell = shell_id.is_some();
    let keep = message.get("keep").map_or(0, |value| {
        if shell {
            let keep = js::js_to_number(value);
            if keep.is_nan() {
                usize::MAX
            } else {
                keep.ceil() as usize
            }
        } else {
            multicc_core::task_routes::parse_int(&js::js_to_string(value).as_str_lossy())
                .unwrap_or(0)
                .max(0) as usize
        }
    });
    if let Err(error) = run_change(app, id, shell_id, Change::Clear(keep), Some(connection)).await {
        let (code, detail) = match error {
            HistoryError::SessionMissing => {
                ("session_not_found", "chat session not found".to_owned())
            }
            HistoryError::ScopeChanged => (
                "task_shell_route_required",
                "Execution is outside this shell".to_owned(),
            ),
            HistoryError::Storage(error) => {
                eprintln!("[multicc-gateway] history clear failed ({id}): {error}");
                (
                    "CHAT_HISTORY_CLEAR_FAILED",
                    "chat history clear failed".to_owned(),
                )
            }
            HistoryError::MessageMissing => unreachable!(),
        };
        host.send(connection, error_frame(code, &detail));
    } else if !messages_before_clear.is_empty() {
        let app_for_distill = Arc::clone(app);
        let sid = id.to_owned();
        tokio::spawn(async move {
            let _ = crate::app::memory_auto::enqueue_history_distill(
                &app_for_distill,
                &sid,
                &messages_before_clear,
                "clear",
            )
            .await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_root(tag: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "multicc-history-merge-{}-{tag}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(dir.join("chat_history")).unwrap();
        dir
    }

    #[tokio::test]
    async fn append_imported_messages_preserves_formatted_legacy_json_array() {
        let root = temp_root("legacy-array");
        let sid = "sess_legacy_merge";
        let path = file::transcript_path(&root.join("chat_history"), sid);
        let legacy = serde_json::to_string_pretty(&json!([
            {"id": "m1", "role": "user", "content": "first legacy", "ts": 1000},
            {"id": "m2", "role": "assistant", "content": "second legacy", "ts": 2000}
        ]))
        .unwrap();
        std::fs::write(&path, legacy).unwrap();

        let host = Host::default();
        let imported = vec![js::from_serde(&json!({
            "id": "m3",
            "role": "user",
            "content": "imported msg",
            "ts": 3000
        }))];
        let count = host
            .append_imported_messages(&root, sid, imported)
            .await
            .expect("merge into formatted legacy JSON array must succeed");
        assert_eq!(count, 1);

        let disk_rows = file::read_transcript(&path).expect("read merged transcript");
        assert_eq!(disk_rows.len(), 3);
        assert_eq!(
            disk_rows
                .iter()
                .map(|r| js::to_serde(r)["content"].as_str().unwrap_or("").to_owned())
                .collect::<Vec<_>>(),
            vec!["first legacy", "second legacy", "imported msg"]
        );

        let cached_rows = store::read_messages(&path, sid).expect("read via store cache");
        assert_eq!(cached_rows.len(), 3);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn append_imported_messages_fails_closed_on_corrupted_transcript() {
        let root = temp_root("corrupt");
        let sid = "sess_corrupt_merge";
        let path = file::transcript_path(&root.join("chat_history"), sid);
        let broken = "{ not valid json at all";
        std::fs::write(&path, broken).unwrap();

        let host = Host::default();
        let imported = vec![js::from_serde(&json!({
            "id": "m1",
            "role": "user",
            "content": "should not overwrite",
            "ts": 1000
        }))];
        let err = host
            .append_imported_messages(&root, sid, imported)
            .await
            .expect_err("corrupted transcript must refuse merge");
        assert!(err.contains("cannot read chat history"), "{err}");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            broken,
            "corrupted file must remain untouched on disk"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn append_imported_messages_merges_single_line_array_and_jsonl() {
        let root = temp_root("jsonl-and-compact");
        let host = Host::default();

        // Single-line legacy JSON array
        let sid_compact = "sess_compact_arr";
        let p_compact = file::transcript_path(&root.join("chat_history"), sid_compact);
        std::fs::write(
            &p_compact,
            r#"[{"id":"a1","role":"user","content":"one","ts":1},{"id":"a2","role":"assistant","content":"two","ts":2}]"#,
        )
        .unwrap();
        host.append_imported_messages(
            &root,
            sid_compact,
            vec![js::from_serde(
                &json!({"id":"a3","role":"user","content":"three","ts":3}),
            )],
        )
        .await
        .unwrap();
        assert_eq!(file::read_transcript(&p_compact).unwrap().len(), 3);

        // Existing JSONL transcript
        let sid_jsonl = "sess_jsonl";
        let p_jsonl = file::transcript_path(&root.join("chat_history"), sid_jsonl);
        std::fs::write(
            &p_jsonl,
            "{\"id\":\"j1\",\"role\":\"user\",\"content\":\"u1\",\"ts\":1}\n{\"id\":\"j2\",\"role\":\"assistant\",\"content\":\"a1\",\"ts\":2}\n",
        )
        .unwrap();
        host.append_imported_messages(
            &root,
            sid_jsonl,
            vec![js::from_serde(
                &json!({"id":"j3","role":"user","content":"u2","ts":3}),
            )],
        )
        .await
        .unwrap();
        assert_eq!(file::read_transcript(&p_jsonl).unwrap().len(), 3);

        let _ = std::fs::remove_dir_all(&root);
    }
}

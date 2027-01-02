use super::{read_list, shared, App, Result};
#[cfg(test)]
use multicc_core::chat_history_file;
use multicc_core::{
    chat_history_index_db,
    task_domain::repository::{self, SnapshotStamp},
    task_store::TaskStore,
};
use serde_json::{json, Value};
use std::{fs, io::ErrorKind, path::Path};

#[cfg(unix)]
type DatabaseIdentity = (u64, u64);
#[cfg(not(unix))]
type DatabaseIdentity = std::time::SystemTime;

fn database_identity(path: &Path) -> std::io::Result<Option<DatabaseIdentity>> {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(Some((metadata.dev(), metadata.ino())))
    }
    #[cfg(not(unix))]
    {
        metadata.created().map(Some)
    }
}

pub(super) struct ResidentStore {
    identity: DatabaseIdentity,
    pub db: TaskStore,
}

pub(super) fn task_store<'a>(
    app: &App,
    resident: &'a mut Option<ResidentStore>,
) -> Result<&'a mut ResidentStore> {
    let path = shared::store_file(&app.data_root);
    let identity = database_identity(&path).map_err(|error| error.to_string())?;
    if resident
        .as_ref()
        .is_none_or(|store| identity.as_ref() != Some(&store.identity))
    {
        let db = shared::store(&app.data_root)?;
        let opened = database_identity(&path)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "Air task store disappeared during open".to_owned())?;
        if identity.is_some_and(|identity| identity != opened) {
            return Err("Air task store replaced during open".to_owned().into());
        }
        *resident = Some(ResidentStore {
            identity: opened,
            db,
        });
    }
    Ok(resident.as_mut().expect("resident task store was opened"))
}

#[derive(PartialEq)]
pub(super) struct AirLists {
    pub pins: Vec<Value>,
    pub todos: Vec<Value>,
    pub ignores: Vec<Value>,
}

impl AirLists {
    pub(super) fn load(root: &Path) -> Result<Self> {
        Ok(Self {
            pins: read_list(root, "air-pins", "taskIds")?,
            todos: read_list(root, "air-todos", "taskIds")?,
            ignores: read_list(root, "air-todo-ignores", "items")?,
        })
    }
}

#[derive(PartialEq)]
enum BoardVersion {
    Stamp(SnapshotStamp),
    Snapshot(Value),
}

#[cfg(test)]
#[derive(Debug, PartialEq)]
pub(super) struct HistoryVersion {
    generation: u64,
    dir: Option<(u64, i64)>,
    index: Option<(u64, i64)>,
    wal: Option<(u64, i64)>,
    transcripts: Vec<(String, Option<(u64, i64)>)>,
}

#[cfg(test)]
impl HistoryVersion {
    pub(super) fn capture(root: &Path, sessions: &[Value]) -> Self {
        let history_root = root.join("chat_history");
        let generation = chat_history_index_db::mutation_generation();
        let dir = chat_history_index_db::path_stamp(&history_root);
        let index =
            chat_history_index_db::path_stamp(&chat_history_index_db::index_path(&history_root));
        let wal = chat_history_index_db::path_stamp(&history_root.join("index.sqlite-wal"));
        let mut session_ids: Vec<String> = sessions
            .iter()
            .filter(|record| {
                record["kind"].as_str() == Some("chat")
                    && !matches!(record["type"].as_str(), Some("aux" | "gateway"))
            })
            .filter_map(|record| record["id"].as_str())
            .filter(|id| !id.is_empty() && chat_history_file::safe_stem(id.encode_utf16()) == *id)
            .map(str::to_owned)
            .collect();
        session_ids.sort();
        session_ids.dedup();
        let transcripts = session_ids
            .into_iter()
            .map(|id| {
                let stamp = chat_history_index_db::path_stamp(&chat_history_file::transcript_path(
                    &history_root,
                    &id,
                ));
                (id, stamp)
            })
            .collect();
        Self {
            generation,
            dir,
            index,
            wal,
            transcripts,
        }
    }
}

#[derive(PartialEq)]
pub(super) struct CheapStamp {
    board: BoardVersion,
    store_identity: DatabaseIdentity,
    store_epoch: Value,
    orchestration_revision: u64,
    sessions_rev: multicc_core::session_records::RecordRevision,
    dirs_rev: multicc_core::session_records::RecordRevision,
    running_terminals: Vec<String>,
    history_gen: u64,
    history_dir: Option<(u64, i64)>,
    history_index: Option<(u64, i64)>,
    history_wal: Option<(u64, i64)>,
    schedules: Option<(u64, i64)>,
    provider_config: [Option<(u64, i64)>; 3],
    agy_accounts: Vec<(std::path::PathBuf, Option<(u64, i64)>)>,
    list_stamps: [Option<(u64, i64)>; 3],
}

impl CheapStamp {
    pub(super) fn capture(app: &App, resident: &mut ResidentStore) -> Result<Option<Self>> {
        let path = shared::store_file(&app.data_root);
        if database_identity(&path)
            .map_err(|error| error.to_string())?
            .as_ref()
            != Some(&resident.identity)
        {
            return Ok(None);
        }
        let board = match repository::snapshot_stamp(&app.data_root.join("task_board.json"))? {
            Some(stamp) => BoardVersion::Stamp(stamp),
            None => BoardVersion::Snapshot(shared::read_board(&app.data_root)?),
        };
        let store_epoch = shared::store_call(
            &mut resident.db,
            json!({"op":"epoch","kinds":["task","link","shell","link-task","workspace:record","workspace:lease"]}),
        )?;
        let orchestration_revision = multicc_core::orchestration_store::orchestration_revision(
            &app.data_root.join("orchestration.sqlite"),
        )
        .unwrap_or(0);
        let (sessions_rev, dirs_rev, terminal_ids) = app.session_records()?.read(|tables| {
            let str_field = |record: &multicc_core::js::JsValue, key: &str| match record.get(key) {
                Some(multicc_core::js::JsValue::String(s)) => Some(s.to_string_lossy()),
                _ => None,
            };
            let terminal_ids: Vec<String> = tables
                .sessions
                .values()
                .filter(|record| {
                    str_field(record, "kind").as_deref() == Some("terminal")
                        && !matches!(
                            str_field(record, "type").as_deref(),
                            Some("aux" | "gateway")
                        )
                })
                .filter_map(|record| str_field(record, "id"))
                .collect();
            (
                tables.sessions.revision(),
                tables.directories.revision(),
                terminal_ids,
            )
        })?;
        let running_terminals = if terminal_ids.is_empty() {
            Vec::new()
        } else {
            let live = app.terminals.live_sessions_sync(true);
            let mut active: Vec<String> = terminal_ids
                .into_iter()
                .filter(|id| live.contains_key(id))
                .collect();
            active.sort();
            active
        };
        let history_root = app.data_root.join("chat_history");
        let history_gen = chat_history_index_db::mutation_generation();
        let history_dir = chat_history_index_db::path_stamp(&history_root);
        let history_index =
            chat_history_index_db::path_stamp(&chat_history_index_db::index_path(&history_root));
        let history_wal = chat_history_index_db::path_stamp(&history_root.join("index.sqlite-wal"));
        let schedules = chat_history_index_db::path_stamp(&crate::app::cron_list::store_path(
            &app.data_root,
            &app.package_root,
        ));
        let provider_config = [
            chat_history_index_db::path_stamp(&app.data_root.join("providers.json")),
            chat_history_index_db::path_stamp(
                &app.data_root.join("official-provider-selection.json"),
            ),
            chat_history_index_db::path_stamp(
                &app.data_root
                    .join(crate::app::run_config_presets::FILE_NAME),
            ),
        ];
        let agy_home = multicc_core::agy_accounts::effective_home(&app.home_dir);
        let agy_accounts = multicc_core::agy_accounts::metadata_watch_paths(&agy_home)
            .into_iter()
            .map(|path| {
                let stamp = chat_history_index_db::path_stamp(&path);
                (path, stamp)
            })
            .collect();
        let list_stamps = [
            chat_history_index_db::path_stamp(&app.data_root.join("air-pins.json")),
            chat_history_index_db::path_stamp(&app.data_root.join("air-todos.json")),
            chat_history_index_db::path_stamp(&app.data_root.join("air-todo-ignores.json")),
        ];
        Ok(Some(Self {
            board,
            store_identity: resident.identity,
            store_epoch,
            orchestration_revision,
            sessions_rev,
            dirs_rev,
            running_terminals,
            history_gen,
            history_dir,
            history_index,
            history_wal,
            schedules,
            provider_config,
            agy_accounts,
            list_stamps,
        }))
    }
}

impl CheapStamp {
    pub(super) fn board(&self, root: &Path) -> std::result::Result<Value, String> {
        match &self.board {
            BoardVersion::Stamp(_) => shared::read_board(root),
            BoardVersion::Snapshot(board) => Ok(board.clone()),
        }
    }
}

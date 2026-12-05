use super::{read_list, shared, App, Result};
use multicc_core::task_domain::repository::{self, SnapshotStamp};
use multicc_core::task_store::TaskStore;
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
    fn load(root: &Path) -> Result<Self> {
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

#[derive(PartialEq)]
pub(super) struct Version {
    board: BoardVersion,
    store_identity: DatabaseIdentity,
    store_epoch: Value,
    orchestration_revision: u64,
    pub records: (Vec<Value>, Vec<Value>),
    pub lists: AirLists,
}

impl Version {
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
        // SQLite data_version compares changes made outside this connection.
        // Keep the same connection between observations and include local
        // writes from access resolution through the store's own epoch.
        let store_epoch = shared::store_call(
            &mut resident.db,
            json!({"op":"epoch","kinds":["task","link","shell","link-task","workspace:record","workspace:lease"]}),
        )?;
        let orchestration_revision = multicc_core::orchestration_store::orchestration_revision(
            &app.data_root.join("orchestration.sqlite"),
        )
        .unwrap_or(0);
        // Both record tables come from one owner read, including staged changes.
        // The owner supplies the snapshot, so no file read can hide those changes.
        let records = shared::records(app)?;
        let lists = AirLists::load(&app.data_root)?;
        Ok(Some(Self {
            board,
            store_identity: resident.identity,
            store_epoch,
            orchestration_revision,
            records,
            lists,
        }))
    }

    pub(super) fn board(&self, root: &Path) -> std::result::Result<Value, String> {
        match &self.board {
            BoardVersion::Stamp(_) => shared::read_board(root),
            BoardVersion::Snapshot(board) => Ok(board.clone()),
        }
    }
}

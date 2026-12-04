use super::{objects, repository};
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::{
    collections::BTreeSet,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    time::Duration,
};

/// Collect declared paths even when the checkout is not currently on disk.
/// The caller holds the repository guard while interpreting these claims.
pub fn collect(board_file: &Path, store_file: &Path) -> Result<Vec<PathBuf>, String> {
    let board = repository::read_board_snapshot(board_file)?;
    let tasks = &board["tasks"];
    if !(tasks.is_object() || tasks.is_null()) {
        return Err("invalid task board worktree records".into());
    }
    let mut paths = BTreeSet::new();
    for task in objects(tasks) {
        add_task_path(&mut paths, task)?;
    }

    match fs::symlink_metadata(store_file) {
        Ok(_) => read_registry(store_file, &mut paths)?,
        Err(error) if error.kind() == ErrorKind::NotFound => (),
        Err(error) => return Err(format!("read task workspace registry: {error}")),
    }
    Ok(paths.into_iter().collect())
}

fn add_task_path(paths: &mut BTreeSet<PathBuf>, task: &Value) -> Result<(), String> {
    match &task["worktreePath"] {
        Value::Null => (),
        Value::String(path) if path.is_empty() => (),
        Value::String(path) => {
            paths.insert(PathBuf::from(path));
        }
        _ => return Err("invalid task worktree path".into()),
    }
    Ok(())
}

fn read_registry(file: &Path, paths: &mut BTreeSet<PathBuf>) -> Result<(), String> {
    let storage_error = |error: rusqlite::Error| format!("read task workspace registry: {error}");
    let db = Connection::open_with_flags(file, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(storage_error)?;
    db.busy_timeout(Duration::from_millis(250))
        .map_err(storage_error)?;
    // A single SQLite statement reads both kinds from one snapshot. Opening
    // this reader must not create or migrate the task store during a scan.
    let mut statement = db
        .prepare("SELECT kind, body FROM shell_records WHERE kind IN ('task', 'workspace:record')")
        .map_err(storage_error)?;
    let rows = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(storage_error)?;
    for row in rows {
        let (kind, body) = row.map_err(storage_error)?;
        let value: Value = crate::json_lenient::from_str(&body)
            .map_err(|error| format!("invalid {kind} worktree record: {error}"))?;
        if kind == "task" {
            add_task_path(paths, &value)?;
        } else {
            let path = value["path"]
                .as_str()
                .filter(|path| !path.is_empty())
                .ok_or("invalid registered workspace path")?;
            paths.insert(PathBuf::from(path));
        }
    }
    Ok(())
}

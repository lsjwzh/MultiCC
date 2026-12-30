//! Manual Air folders belong to the server data root. A revision protects
//! whole-list saves from stale tabs. Imports never displace existing members.
use multicc_core::state_file;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::HashSet, fs, io, path::Path, sync::Mutex};

#[derive(Serialize, Deserialize, Default)]
struct Board {
    revision: u64,
    folders: Vec<Folder>,
}

#[derive(Serialize, Deserialize)]
struct Folder {
    id: String,
    name: String,
    ids: Vec<String>,
}

fn valid(folders: &[Folder]) -> bool {
    let mut keys = HashSet::new();
    let mut names = HashSet::new();
    let mut tasks = HashSet::new();
    folders.iter().all(|f| {
        f.id.starts_with("folder:")
            && f.id.len() > 7
            && f.id.len() <= 128
            && keys.insert(&f.id)
            && !f.name.is_empty()
            && f.name.trim() == f.name
            && f.name.chars().count() <= 60
            && names.insert(f.name.to_lowercase())
            && f.ids
                .iter()
                .all(|id| !id.is_empty() && id.len() <= 512 && tasks.insert(id))
    })
}

fn import(current: &mut Vec<Folder>, incoming: Vec<Folder>) {
    let mut assigned: HashSet<_> = current.iter().flat_map(|f| f.ids.iter().cloned()).collect();
    for mut folder in incoming {
        folder.ids.retain(|id| assigned.insert(id.clone()));
        let name = folder.name.to_lowercase();
        if let Some(existing) = current
            .iter_mut()
            .find(|f| f.id == folder.id || f.name.to_lowercase() == name)
        {
            existing.ids.extend(folder.ids);
        } else {
            current.push(folder);
        }
    }
}

pub(super) fn request(path: &Path, update: Option<Value>) -> (u16, Value) {
    static LOCK: Mutex<()> = Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut board = match fs::read(path) {
        Ok(bytes) => match serde_json::from_slice::<Board>(&bytes) {
            Ok(board) if valid(&board.folders) => board,
            _ => return (500, json!({"error":"invalid_group_file"})),
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => Board::default(),
        Err(_) => return (500, json!({"error":"group_read_failed"})),
    };
    if let Some(mut body) = update {
        let Ok(folders) = serde_json::from_value::<Vec<Folder>>(
            body.get_mut("folders").map(Value::take).unwrap_or_default(),
        ) else {
            return (400, json!({"error":"invalid_groups"}));
        };
        if !valid(&folders) {
            return (400, json!({"error":"invalid_groups"}));
        }
        if body["revision"].as_u64() != Some(board.revision) {
            return (
                409,
                json!({"error":"group_conflict","code":"group_conflict"}),
            );
        }
        if body["import"] == true {
            import(&mut board.folders, folders);
        } else {
            board.folders = folders;
        }
        board.revision += 1;
        if state_file::write_json_atomic(path, &json!(board)).is_err() {
            return (500, json!({"error":"group_write_failed"}));
        }
    }
    (
        200,
        json!({"ok":true,"revision":board.revision,"folders":board.folders}),
    )
}

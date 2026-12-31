//! Manual Air folders belong to the server data root. A revision protects
//! whole-list saves from stale tabs. Imports never displace existing members.
use super::{native, App, Route};
use crate::app::task_routes::native::delete_group_member;
use multicc_core::state_file;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    fs, io,
    path::Path,
    sync::{Arc, Mutex},
};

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

fn request(path: &Path, update: Option<Value>, deleting: bool) -> Result<Board, Response> {
    static LOCK: Mutex<()> = Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut board = match fs::read(path) {
        Ok(bytes) => match serde_json::from_slice::<Board>(&bytes) {
            Ok(board) if valid(&board.folders) => board,
            _ => return Err((500, json!({"error":"invalid_group_file"}))),
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => Board::default(),
        Err(_) => return Err((500, json!({"error":"group_read_failed"}))),
    };
    if let Some(mut body) = update {
        let Ok(folders) = serde_json::from_value::<Vec<Folder>>(
            body.get_mut("folders").map(Value::take).unwrap_or_default(),
        ) else {
            return Err((400, json!({"error":"invalid_groups"})));
        };
        if !valid(&folders) {
            return Err((400, json!({"error":"invalid_groups"})));
        }
        if body["revision"].as_u64() != Some(board.revision) {
            return Err(conflict());
        }
        if body["import"] == true {
            import(&mut board.folders, folders);
        } else {
            // An old client promises to preserve the tasks. Never interpret
            // its whole-list save as consent to cascade, or orphan a group.
            if !deleting
                && board
                    .folders
                    .iter()
                    .any(|old| !old.ids.is_empty() && !folders.iter().any(|f| f.id == old.id))
            {
                return Err((400, json!({"error":"confirmation_required"})));
            }
            board.folders = folders;
        }
        board.revision += 1;
        if state_file::write_json_atomic(path, &json!(board)).is_err() {
            return Err((500, json!({"error":"group_write_failed"})));
        }
    }
    Ok(board)
}

fn response(board: Board) -> Response {
    (
        200,
        json!({"ok":true,"revision":board.revision,"folders":board.folders}),
    )
}

type Response = (u16, Value);

fn storage_error() -> Response {
    (500, json!({"error":"group_storage_failed"}))
}

async fn storage(app: &App, update: Option<Value>, deleting: bool) -> Result<Board, Response> {
    let path = app.data_root.join("air-task-groups.json");
    tokio::task::spawn_blocking(move || request(&path, update, deleting))
        .await
        .map_err(|_| storage_error())?
}

pub(super) async fn handle(app: Arc<App>, route: Route, body: Value) -> Response {
    if route == Route::GroupsGet {
        return storage(&app, None, false)
            .await
            .map(response)
            .unwrap_or_else(|err| err);
    }
    // Keep ownership of the write lock through cleanup and persistence even
    // if the client disconnects after confirming a multi-task deletion.
    tokio::spawn(async move {
        let write = app.task_routes_write.lock().await;
        if route == Route::GroupsPost {
            return storage(&app, Some(body), false)
                .await
                .map(response)
                .unwrap_or_else(|err| err);
        }
        let result = delete_group(&app, &body).await;
        drop(write);
        if let Err(error) = native::refresh_after_write(&app).await {
            eprintln!("[multicc/groups] refresh after delete: {error}");
        }
        result
    })
    .await
    .unwrap_or_else(|_| storage_error())
}

fn conflict() -> Response {
    (
        409,
        json!({"error":"group_conflict","code":"group_conflict"}),
    )
}

async fn delete_group(app: &Arc<App>, body: &Value) -> Response {
    let Some(key) = body["groupId"].as_str() else {
        return (400, json!({"error":"invalid_group"}));
    };
    let Ok(expected) = serde_json::from_value::<Vec<String>>(body["taskIds"].clone()) else {
        return (400, json!({"error":"invalid_group_members"}));
    };
    if body["confirmed"] != true {
        return (400, json!({"error":"confirmation_required"}));
    }
    let mut board = match storage(app, None, false).await {
        Ok(board) => board,
        Err(err) => return err,
    };
    if Some(board.revision) != body["revision"].as_u64() {
        return conflict();
    }
    let personal = board.folders.iter().position(|f| f.id == key);
    let ids = if let Some(index) = personal {
        board.folders[index].ids.clone()
    } else if let Some(name) = key.strip_prefix("topic:").filter(|s| !s.is_empty()) {
        let taken: HashSet<_> = board.folders.iter().flat_map(|f| &f.ids).collect();
        let Ok(mut ids) = native::topics::members(app, name).await else {
            return storage_error();
        };
        ids.retain(|id| !taken.contains(id));
        if ids.is_empty() {
            return conflict();
        }
        ids
    } else {
        return conflict();
    };
    // Compare identities, not just counts. Deletion uses the server list,
    // independent of the client's current page, search or filters.
    let confirmed: HashSet<_> = expected.iter().collect();
    if ids.len() != expected.len()
        || confirmed.len() != ids.len()
        || !ids.iter().all(|id| confirmed.contains(id))
    {
        return conflict();
    }
    let mut deleted = Vec::new();
    let mut skipped = Vec::new();
    for id in &ids {
        let reason = match delete_group_member(app, id).await {
            Ok(result) if result["deleted"] == true => None,
            Ok(result) => {
                let code = &result["reply"]["body"]["error"];
                // A task removed individually on another device can leave a
                // stale membership. Only discard a definitive not-found.
                (code != "task_not_found").then(|| code.clone())
            }
            Err(error) => {
                eprintln!("[multicc/groups] delete task: {error}");
                Some(json!("task_delete_failed"))
            }
        };
        if let Some(reason) = reason {
            skipped.push(json!({"id":id,"reason":reason}));
        } else {
            deleted.push(id);
        }
    }
    if let Some(index) = personal {
        if skipped.is_empty() {
            board.folders.remove(index);
        } else {
            let removed: HashSet<_> = deleted.iter().copied().collect();
            board.folders[index].ids.retain(|id| !removed.contains(id));
        }
        if skipped.is_empty() || !deleted.is_empty() {
            board = match storage(app, Some(json!(board)), true).await {
                Ok(saved) => saved,
                Err(err) => return err,
            };
        }
    }
    let (status, mut result) = response(board);
    result["deleted"] = json!(deleted);
    result["skipped"] = json!(skipped);
    (status, result)
}

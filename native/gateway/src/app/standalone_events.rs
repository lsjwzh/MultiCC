//! The standalone side of the event route contract. Workspace journals keep
//! their existing per-directory format and owner.
use std::{fs, io, path::Path, sync::Arc};

use multicc_core::{
    js::JsString, random_id::random_uuid_v4, state_file, workspace_sockets::RING_CAPACITY,
};
use serde_json::{json, Value};

use super::{now_ms, App};

fn read(file: &Path) -> io::Result<Vec<Value>> {
    match fs::read(file) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(vec![]),
        Err(error) => Err(error),
    }
}

pub(super) async fn recent(app: &App, limit: usize) -> Result<Value, String> {
    let file = app.data_root.join("events/recent.json");
    tokio::task::spawn_blocking(move || {
        let mut rows = read(&file).map_err(|error| error.to_string())?;
        rows.drain(..rows.len().saturating_sub(limit));
        Ok(json!({"events": rows, "runs": [], "chains": []}))
    })
    .await
    .map_err(|error| error.to_string())?
}

pub(super) async fn manual(app: &Arc<App>, input: &Value, kind: String) -> Result<Value, String> {
    let app = app.clone();
    let input = input.clone();
    tokio::task::spawn_blocking(move || {
        let _guard = app.event_write.blocking_lock();
        let root = &app.data_root;
        let session = &input["sessionId"];
        let dir = match session.as_str() {
            Some(id) => app.session_records()?.read(|tables| {
                tables
                    .sessions
                    .get(&JsString::from(id))
                    .and_then(|row| row.get("dirId"))
                    .map_or(Value::Null, multicc_core::js::to_serde)
            })?,
            None => Value::Null,
        };
        record(
            root,
            &kind,
            session,
            &dir,
            json!({"goal":input["goal"],"goalState":input["goalState"]}),
            json!("manual-test"),
        )
        .map(|(id, _)| id)
    })
    .await
    .map_err(|error| error.to_string())?
}

pub(crate) async fn completed(app: &Arc<App>, session: &Value, turn: &str) -> bool {
    let app = app.clone();
    let session = session.clone();
    let turn = turn.to_owned();
    let result = tokio::task::spawn_blocking(move || {
        let _guard = app.event_write.blocking_lock();
        record(
            &app.data_root,
            "turn.completed",
            &session["id"],
            &session["dirId"],
            json!({"turnId":turn,"lineageKind":null}),
            Value::Null,
        )
    })
    .await;
    match result {
        Ok(Ok((_, newly_recorded))) => newly_recorded,
        _ => {
            eprintln!("[multicc/events] could not record native turn completion");
            false
        }
    }
}

pub(crate) async fn emit_task_state_changes(
    app: &App,
    session_id: &str,
    dir_id: Option<&str>,
    prev: Option<&Value>,
    next: Option<&Value>,
) {
    let derived = multicc_core::events::derive_task_events(prev, next);
    let Some(items) = derived.as_array().filter(|items| !items.is_empty()) else {
        return;
    };
    let items = items.clone();
    let root = app.data_root.clone();
    let session = json!(session_id);
    let directory = dir_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| json!(s))
        .unwrap_or(Value::Null);
    let _guard = app.event_write.lock().await;
    let recorded = tokio::task::spawn_blocking(move || {
        let file = root.join("events/recent.json");
        let mut rows = match read(&file) {
            Ok(rows) => rows,
            Err(_) => return Vec::new(),
        };
        let mut seq = rows.last().and_then(|row| row["seq"].as_u64()).unwrap_or(0);
        let ts = now_ms();
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            let Some(kind) = item.get("type").and_then(Value::as_str) else {
                continue;
            };
            let data = item.get("data").cloned().unwrap_or_else(|| json!({}));
            let Ok(event_id) = random_uuid_v4() else {
                continue;
            };
            seq += 1;
            rows.push(json!({
                "eventId": event_id,
                "seq": seq,
                "ts": ts,
                "type": kind,
                "sessionId": session,
                "dirId": directory,
                "data": data,
                "depth": 0,
                "origin": Value::Null,
            }));
            out.push((kind.to_string(), data));
        }
        if out.is_empty() {
            return out;
        }
        rows.drain(..rows.len().saturating_sub(RING_CAPACITY));
        if state_file::write_json_atomic(&file, &Value::Array(rows)).is_err() {
            return Vec::new();
        }
        out
    })
    .await;
    drop(_guard);
    if let (Ok(events), Some(dir)) = (
        recorded,
        dir_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
    ) {
        if events.is_empty() {
            return;
        }
        let owner = app.workspace_stream.clone();
        let root = app.data_root.clone();
        let sid = session_id.to_owned();
        let _ = tokio::task::spawn_blocking(move || {
            for (kind, data) in events {
                let mut row = json!({
                    "type": kind,
                    "sessionId": sid,
                    "ts": now_ms(),
                });
                if let (Some(dst), Some(src)) = (row.as_object_mut(), data.as_object()) {
                    for (k, v) in src {
                        dst.entry(k.clone()).or_insert_with(|| v.clone());
                    }
                }
                let _ = super::workspace_stream::append(&owner, &root, &dir, row);
            }
        })
        .await;
    }
}

fn record(
    root: &Path,
    kind: &str,
    session: &Value,
    directory: &Value,
    data: Value,
    origin: Value,
) -> Result<(Value, bool), String> {
    let file = root.join("events/recent.json");
    let mut rows = read(&file).map_err(|error| error.to_string())?;
    if let Some(turn) = data["turnId"].as_str() {
        if let Some(existing) = rows.iter().find(|row| {
            row["type"] == kind && row["sessionId"] == *session && row["data"]["turnId"] == turn
        }) {
            return Ok((existing["eventId"].clone(), false));
        }
    }
    let event_id = json!(random_uuid_v4().map_err(|error| error.to_string())?);
    let seq = rows.last().and_then(|row| row["seq"].as_u64()).unwrap_or(0) + 1;
    rows.push(
        json!({"eventId":event_id, "seq":seq, "ts":now_ms(), "type":kind,
        "sessionId":session, "dirId":directory, "data":data, "depth":0, "origin":origin}),
    );
    rows.drain(..rows.len().saturating_sub(RING_CAPACITY));
    state_file::write_json_atomic(&file, &Value::Array(rows)).map_err(|error| error.to_string())?;
    Ok((event_id, true))
}

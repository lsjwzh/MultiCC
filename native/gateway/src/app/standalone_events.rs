//! The standalone side of the event route contract. Workspace journals keep
//! their existing per-directory format and owner.
use std::{fs, io, path::Path, sync::Arc};

use multicc_core::{
    js::JsString, random_id::random_uuid_v4, state_file, workspace_sockets::RING_CAPACITY,
};
use serde_json::{json, Value};

use super::{event_engine, now_ms, App};

fn read(file: &Path) -> io::Result<Vec<Value>> {
    match fs::read(file) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(vec![]),
        Err(error) => Err(error),
    }
}

pub(super) async fn recent(app: &App, limit: usize) -> Result<Value, String> {
    let file = app.data_root.join("events/recent.json");
    let runs = app.event_engine.recent_runs();
    let chains = app.event_engine.pending_chains(&app.data_root);
    tokio::task::spawn_blocking(move || {
        let mut rows = read(&file).map_err(|error| error.to_string())?;
        rows.drain(..rows.len().saturating_sub(limit));
        Ok(json!({"events": rows, "runs": runs, "chains": chains}))
    })
    .await
    .map_err(|error| error.to_string())?
}

pub(super) async fn record_with_meta(
    app: &Arc<App>,
    kind: &str,
    session: Value,
    directory: Value,
    data: Value,
    origin: Value,
    depth: i64,
) -> Result<(Value, bool), String> {
    let app = app.clone();
    let kind = kind.to_owned();
    tokio::task::spawn_blocking(move || {
        let _guard = app.event_write.blocking_lock();
        record(
            &app.data_root,
            &kind,
            &session,
            &directory,
            data,
            origin,
            depth,
        )
    })
    .await
    .map_err(|error| error.to_string())?
}

pub(super) async fn manual(app: &Arc<App>, input: &Value, kind: String) -> Result<Value, String> {
    let app_for_write = app.clone();
    let input = input.clone();
    let (event, _) = tokio::task::spawn_blocking(move || {
        let _guard = app_for_write.event_write.blocking_lock();
        let root = &app_for_write.data_root;
        let session = &input["sessionId"];
        let dir = match session.as_str() {
            Some(id) => app_for_write.session_records()?.read(|tables| {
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
            0,
        )
    })
    .await
    .map_err(|error| error.to_string())??;
    let event_id = event["eventId"].clone();
    event_engine::dispatch_event(app, event);
    Ok(event_id)
}

pub(crate) async fn completed(
    app: &Arc<App>,
    session: &Value,
    turn: &str,
    lineage_kind: Option<&str>,
) -> bool {
    let app_for_write = app.clone();
    let session_clone = session.clone();
    let turn = turn.to_owned();
    let lineage = lineage_kind.map(str::to_owned);
    let lineage_value = lineage.as_deref().map_or(Value::Null, |s| json!(s));
    let result = tokio::task::spawn_blocking(move || {
        let _guard = app_for_write.event_write.blocking_lock();
        record(
            &app_for_write.data_root,
            "turn.completed",
            &session_clone["id"],
            &session_clone["dirId"],
            json!({"turnId":turn,"lineageKind":lineage_value}),
            Value::Null,
            0,
        )
    })
    .await;
    match result {
        Ok(Ok((event, newly_recorded))) => {
            if newly_recorded {
                event_engine::dispatch_event(app, event);
                if let Some(sid) = session.get("id").and_then(Value::as_str) {
                    event_engine::dispatch_post_turn(app, sid.to_owned(), lineage);
                }
            }
            newly_recorded
        }
        _ => {
            eprintln!("[multicc/events] could not record native turn completion");
            false
        }
    }
}

pub(crate) async fn emit_task_state_changes(
    app: &Arc<App>,
    session_id: &str,
    dir_id: Option<&str>,
    prev: Option<&Value>,
    next: Option<&Value>,
) -> Vec<String> {
    let derived = multicc_core::events::derive_task_events(prev, next);
    let Some(items) = derived.as_array().filter(|items| !items.is_empty()) else {
        return Vec::new();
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
            let event = json!({
                "eventId": event_id,
                "seq": seq,
                "ts": ts,
                "type": kind,
                "sessionId": session,
                "dirId": directory,
                "data": data,
                "depth": 0,
                "origin": Value::Null,
            });
            rows.push(event.clone());
            out.push((kind.to_string(), data, event));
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
    let Ok(events) = recorded else {
        return Vec::new();
    };
    if events.is_empty() {
        return Vec::new();
    }

    for (_, _, event) in &events {
        event_engine::dispatch_event(app, event.clone());
    }

    let kinds: Vec<String> = events.iter().map(|(kind, _, _)| kind.clone()).collect();
    if let Some(dir) = dir_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
    {
        let owner = app.workspace_stream.clone();
        let root = app.data_root.clone();
        let sid = session_id.to_owned();
        let _ = tokio::task::spawn_blocking(move || {
            for (kind, data, _) in events {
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
    kinds
}

fn record(
    root: &Path,
    kind: &str,
    session: &Value,
    directory: &Value,
    data: Value,
    origin: Value,
    depth: i64,
) -> Result<(Value, bool), String> {
    let file = root.join("events/recent.json");
    let mut rows = read(&file).map_err(|error| error.to_string())?;
    if let Some(turn) = data["turnId"].as_str() {
        if let Some(existing) = rows.iter().find(|row| {
            row["type"] == kind && row["sessionId"] == *session && row["data"]["turnId"] == turn
        }) {
            return Ok((existing.clone(), false));
        }
    }
    let event_id = json!(random_uuid_v4().map_err(|error| error.to_string())?);
    let seq = rows.last().and_then(|row| row["seq"].as_u64()).unwrap_or(0) + 1;
    let event = json!({
        "eventId": event_id,
        "seq": seq,
        "ts": now_ms(),
        "type": kind,
        "sessionId": session,
        "dirId": directory,
        "data": data,
        "depth": depth,
        "origin": origin,
    });
    rows.push(event.clone());
    rows.drain(..rows.len().saturating_sub(RING_CAPACITY));
    state_file::write_json_atomic(&file, &Value::Array(rows)).map_err(|error| error.to_string())?;
    Ok((event, true))
}

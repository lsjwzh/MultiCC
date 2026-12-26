//! Standalone workspace subscriptions over the directory event journal.
use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    net::IpAddr,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    body::Body,
    http::{Request, Response, StatusCode},
};
use futures_util::{SinkExt, StreamExt};
use hyper_util::rt::TokioIo;
use multicc_core::{
    api_contract::WS_API_VERSION,
    docs_memory_routes::files::safe_segment,
    orchestration_store, task_state_reconcile,
    workspace_sockets::{Heartbeat, HeartbeatTick, Limits, Replay, Scope, RING_CAPACITY},
    ws_admission::{self, Step},
};
use serde_json::{json, Value};
use tokio::sync::broadcast;
use tokio_tungstenite::{
    tungstenite::{protocol::Role, Message, Utf8Bytes},
    WebSocketStream,
};

use super::App;
use crate::{ws_chat, ws_chat_native::ConnectionRequest, ws_machines::close_frame};

#[derive(Clone)]
struct Event {
    dir: Arc<str>,
    directory_wire: Utf8Bytes,
    fleet_wire: Utf8Bytes,
}

pub(crate) struct WorkspaceStream {
    recent: Mutex<Replay<Value>>,
    events: broadcast::Sender<Event>,
}

impl Default for WorkspaceStream {
    fn default() -> Self {
        Self {
            recent: Mutex::new(Replay::default()),
            events: broadcast::channel(RING_CAPACITY).0,
        }
    }
}

fn journal(root: &Path, id: &str) -> Option<std::path::PathBuf> {
    safe_segment(id).then(|| root.join("events").join(format!("{id}.jsonl")))
}

fn load(root: &Path, id: &str) -> Vec<Value> {
    let Some(path) = journal(root, id) else {
        return vec![];
    };
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let Ok(mut file) = options.open(path) else {
        return vec![];
    };
    let mut bytes = Vec::new();
    if !file.metadata().is_ok_and(|meta| meta.is_file()) || file.read_to_end(&mut bytes).is_err() {
        return vec![];
    }
    let text = String::from_utf8_lossy(&bytes);
    let mut rows: Vec<_> = multicc_core::js::js_trim(&text)
        .rsplit('\n')
        .take(RING_CAPACITY)
        .filter_map(|line| multicc_core::json_lenient::from_str(line).ok())
        .collect();
    rows.reverse();
    rows
}

fn hydrate(replay: &mut Replay<Value>, root: &Path, id: &str) {
    if !replay.has(id) {
        replay.hydrate(id, load(root, id));
    }
}

pub(super) fn recent(app: &App, id: &str) -> Vec<Value> {
    let mut replay = app.workspace_stream.recent.lock().unwrap();
    hydrate(&mut replay, &app.data_root, id);
    replay.get(id).into_iter().flatten().cloned().collect()
}

pub(crate) fn append(
    owner: &WorkspaceStream,
    root: &Path,
    dir: &str,
    row: Value,
) -> io::Result<()> {
    let Some(path) = journal(root, dir) else {
        return Err(io::ErrorKind::InvalidInput.into());
    };
    let mut replay = owner.recent.lock().unwrap();
    hydrate(&mut replay, root, dir);
    fs::create_dir_all(path.parent().expect("journal parent"))?;
    let mut options = OpenOptions::new();
    options.append(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut file = options.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut line = serde_json::to_vec(&row)?;
    line.push(b'\n');
    if let Err(error) = file.write_all(&line) {
        let _ = file.set_len(meta.len());
        return Err(error);
    }
    if owner.events.receiver_count() > 0 {
        let directory_wire = Utf8Bytes::from(
            json!({"type":"event","event":&row,"apiVersion":WS_API_VERSION}).to_string(),
        );
        let fleet_wire = Utf8Bytes::from(
            json!({"type":"event","event":&row,"dirId":dir,"apiVersion":WS_API_VERSION})
                .to_string(),
        );
        let _ = owner.events.send(Event {
            dir: Arc::from(dir),
            directory_wire,
            fleet_wire,
        });
    }
    replay.push(dir, row);
    Ok(())
}

/// Mirror a settled session `notify` frame into the directory's workspace event
/// journal and live `/ws/workspace` + `/ws/meta` subscribers when `dir_id` is
/// present.
pub(crate) async fn mirror_notify(
    app: &App,
    dir_id: Option<&str>,
    session_id: &str,
    notice: &Value,
) {
    let Some(dir) = dir_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
    else {
        return;
    };
    let mut row = notice.clone();
    if let Some(obj) = row.as_object_mut() {
        obj.insert("sessionId".into(), json!(session_id));
        obj.entry("ts".to_owned())
            .or_insert_with(|| json!(super::now_ms()));
    }
    let owner = app.workspace_stream.clone();
    let root = app.data_root.clone();
    let _ = tokio::task::spawn_blocking(move || append(&owner, &root, &dir, row)).await;
}

fn snapshot(app: &App, scope: &Scope) -> Result<(Value, broadcast::Receiver<Event>), String> {
    let schedule_truths = orchestration_store::all_session_schedule_truths(
        &app.data_root.join("orchestration.sqlite"),
    )
    .map(|(_, map)| map)
    .unwrap_or_default();
    let (dirs, sessions) = app.session_records()?.read(|tables| {
        let convert = multicc_core::js::to_serde;
        (
            tables.directories.values().map(convert).collect::<Vec<_>>(),
            tables.sessions.values().map(convert).collect::<Vec<_>>(),
        )
    })?;
    let scoped = match scope {
        Scope::Directory(dir) => Some(dir),
        Scope::Fleet => None,
    };
    // Subscribe within the same lock as append. A journal row is either in
    // the snapshot or in this receiver, even when the upgrade races a write.
    let owner = &app.workspace_stream;
    let mut replay = owner.recent.lock().unwrap();
    let mut fleet = Vec::new();
    for dir in dirs {
        let Some(id) = dir["id"].as_str() else {
            continue;
        };
        if scoped.is_some_and(|scope| scope.as_str() != id) {
            continue;
        }
        hydrate(&mut replay, &app.data_root, id);
        let events: Vec<_> = replay.get(id).into_iter().flatten().cloned().collect();
        let sessions: Vec<_> = sessions
            .iter()
            .filter(|row| row["dirId"] == id && row["taskExecutionSlot"] != true)
            .map(|row| {
                let sid = row["id"].as_str();
                let task = task_state_reconcile::reconcile_task_state(
                    row.get("taskState"),
                    sid.and_then(|s| schedule_truths.get(s)),
                    None,
                    false,
                    None,
                );
                json!({
                    "id":row["id"], "label":row["label"],
                    "classifyState":task["classifyState"], "goal":task["goal"],
                    "phase":task["phase"], "goalState":task["goalState"],
                })
            })
            .collect();
        if scoped.is_some() {
            return Ok((
                json!({"type":"snapshot","dirId":id,"sessions":sessions,
                "events":events,"queues":[],"apiVersion":WS_API_VERSION}),
                owner.events.subscribe(),
            ));
        }
        fleet.push(
            json!({"dirId":id,"dirLabel":dir["label"].as_str().filter(|s| !s.is_empty()),
            "sessions":sessions,"events":events,"queues":[]}),
        );
    }
    let value = if scoped.is_some() {
        json!({"type":"error","error":"unknown directory"})
    } else {
        json!({"type":"meta_snapshot","fleet":fleet,"apiVersion":WS_API_VERSION})
    };
    Ok((value, owner.events.subscribe()))
}

pub(crate) fn claims(request: &Request<Body>) -> bool {
    match request.uri().path() {
        "/ws/workspace" => true,
        "/ws/meta" => !ws_chat::claims_air(request.uri()),
        _ => false,
    }
}

pub(crate) async fn upgrade(
    app: Arc<App>,
    peer: IpAddr,
    mut request: Request<Body>,
) -> Response<Body> {
    let builder = match ws_chat::respond(&request) {
        Ok(builder) => builder,
        Err(response) => return *response,
    };
    let admission = ConnectionRequest::new(&request, peer);
    let scope = if request.uri().path() == "/ws/workspace" {
        let dir = request.uri().query().and_then(|query| {
            url::form_urlencoded::parse(query.as_bytes())
                .find(|(key, _)| key == "dirId")
                .map(|(_, value)| value.into_owned())
        });
        Scope::Directory(dir.unwrap_or_default())
    } else {
        Scope::Fleet
    };
    let upgrade = hyper::upgrade::on(&mut request);
    tokio::spawn(async move {
        let Ok(io) = upgrade.await else { return };
        let _connected = app.ws_clients.enter();
        let mut ws = WebSocketStream::from_raw_socket(
            TokioIo::new(io),
            Role::Server,
            Some(ws_chat::config()),
        )
        .await;
        let mut facts = admission.facts(&app).await;
        facts.native_socket = true;
        if let Scope::Directory(dir) = &scope {
            facts.addressed_directory_id = Some(dir.clone());
        }
        let plan = ws_admission::plan(&facts);
        if !plan.contains(&Step::Accept) {
            if let Some(Step::Close {
                code: Some(code),
                reason,
                ..
            }) = plan.iter().find(|step| matches!(step, Step::Close { .. }))
            {
                let _ = ws
                    .send(close_frame(*code, reason.as_deref().unwrap_or("")))
                    .await;
            }
            return;
        }
        let scope_copy = scope.clone();
        let initial = tokio::task::spawn_blocking(move || snapshot(&app, &scope_copy)).await;
        match initial {
            Ok(Ok((value, receiver))) => serve(ws, scope, value, receiver).await,
            _ => {
                let _ = ws
                    .send(close_frame(1011, "workspace state unavailable"))
                    .await;
            }
        }
    });
    builder
        .status(StatusCode::SWITCHING_PROTOCOLS)
        .body(Body::empty())
        .expect("workspace upgrade")
}

async fn serve<S>(
    mut ws: WebSocketStream<S>,
    scope: Scope,
    snapshot: Value,
    mut events: broadcast::Receiver<Event>,
) where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let limits = Limits::default();
    let timeout = Duration::from_millis(limits.max_congestion_ms as u64);
    let mut outgoing = Some(Message::Text(snapshot.to_string().into()));
    let unknown = snapshot["type"] == "error";
    let mut heartbeat = Heartbeat::default();
    let window = Duration::from_secs(30);
    let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + window, window);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        if let Some(message) = outgoing.take() {
            if matches!(&message, Message::Text(text) if text.len() > limits.max_frame_bytes) {
                let _ = tokio::time::timeout(
                    timeout,
                    ws.send(close_frame(1013, "slow client; reconnect to resync")),
                )
                .await;
                return;
            }
            if !matches!(
                tokio::time::timeout(timeout, ws.send(message)).await,
                Ok(Ok(()))
            ) {
                return;
            }
            if unknown {
                let _ = ws.close(None).await;
                return;
            }
        }
        tokio::select! {
            inbound = ws.next() => match inbound {
                Some(Ok(Message::Pong(_))) => heartbeat.on_pong(),
                Some(Ok(Message::Ping(_))) => {
                    if !matches!(tokio::time::timeout(timeout, ws.flush()).await, Ok(Ok(()))) {
                        return;
                    }
                }
                Some(Ok(Message::Close(_))) => {
                    let _ = tokio::time::timeout(timeout, ws.flush()).await;
                    return;
                }
                Some(Ok(_)) => {}
                _ => return,
            },
            row = events.recv() => match row {
                Ok(event) => {
                    let wire = match &scope {
                        Scope::Directory(dir) if dir.as_str() == event.dir.as_ref() => {
                            event.directory_wire
                        }
                        Scope::Fleet => event.fleet_wire,
                        _ => continue,
                    };
                    outgoing = Some(Message::Text(wire));
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    let _ = tokio::time::timeout(timeout, ws.send(close_frame(1013, "slow client; reconnect to resync"))).await;
                    return;
                }
                Err(broadcast::error::RecvError::Closed) => return,
            },
            _ = tick.tick() => match heartbeat.tick() {
                HeartbeatTick::Ping => outgoing = Some(Message::Ping(Vec::new().into())),
                HeartbeatTick::Terminate => return,
                HeartbeatTick::Idle => {}
            },
        }
    }
}

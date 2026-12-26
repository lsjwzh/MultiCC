//! Owns the standalone gateway's persistent background queue and worker set.
use super::{
    aux_transport,
    express::{self, RequestCtx},
    App,
};
use axum::{body::Body, http::Response};
use multicc_core::{
    aux_jobs::Queue,
    http_gate::{query_string, query_value},
    js::serde::truthy,
    orchestration_routes::Route,
    provider_store,
    random_id::random_uuid_v4,
};
use serde_json::{json, Value};
use std::{
    path::Path,
    sync::{Arc, Mutex},
};
use tokio::sync::{watch, Notify};

pub(crate) struct Runtime {
    db: Mutex<Queue>,
    wake: Notify,
    events: tokio::sync::broadcast::Sender<Value>,
    changes: watch::Sender<()>,
    cancellations: watch::Sender<()>,
    // Held throughout the lifetime of every worker, including blocking writes.
    _ownership: std::fs::File,
}
impl Runtime {
    pub(crate) fn open(root: &Path) -> Result<Self, String> {
        let ownership = provider_store::lock(&root.join("background-jobs"))?;
        Ok(Self {
            db: Mutex::new(Queue::open(root)?),
            wake: Notify::new(),
            events: tokio::sync::broadcast::channel(64).0,
            changes: watch::channel(()).0,
            cancellations: watch::channel(()).0,
            _ownership: ownership,
        })
    }
    pub(crate) fn clients(&self) -> usize {
        self.events.receiver_count()
    }
    pub(crate) async fn run_maintenance(self: &Arc<Self>) -> Result<(usize, usize), String> {
        self.with_db(|db| db.prune_done(200, 2000, 14 * 86_400_000, 500))
            .await
    }
    pub(crate) async fn serve_socket<S>(
        self: &Arc<Self>,
        root: &Path,
        socket: &mut tokio_tungstenite::WebSocketStream<S>,
    ) where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    {
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message;
        let mut events = self.events.subscribe();
        let root = root.to_owned();
        let Ok((status, history)) = self
            .with_db(move |db| Ok((db.status()?, db.history(&root, 100)?)))
            .await
        else {
            return;
        };
        let timeout = std::time::Duration::from_secs(5);
        for frame in [
            json!({"type":"aux_init","status":status,"health":status["health"]}),
            json!({"type":"aux_history","messages":history}),
        ] {
            if !matches!(
                tokio::time::timeout(timeout, socket.send(Message::text(frame.to_string()))).await,
                Ok(Ok(()))
            ) {
                return;
            }
        }
        loop {
            tokio::select! {
                event=events.recv()=>match event {
                    Ok(frame)=>{
                        if !matches!(tokio::time::timeout(timeout,socket.send(Message::text(frame.to_string()))).await,Ok(Ok(()))){
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_))=>continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed)=>break,
                },
                frame=socket.next()=>match frame {Some(Ok(Message::Ping(_)))=>{if !matches!(tokio::time::timeout(timeout,socket.flush()).await,Ok(Ok(()))){break;}},Some(Ok(Message::Close(_)))|None|Some(Err(_))=>break,_=>()}
            }
        }
    }
    pub(crate) fn status(&self) -> Result<Value, String> {
        self.db
            .lock()
            .map_err(|_| "Aux queue unavailable")?
            .status()
    }
    async fn with_db<T: Send + 'static>(
        self: &Arc<Self>,
        f: impl FnOnce(&mut Queue) -> Result<T, String> + Send + 'static,
    ) -> Result<T, String> {
        let runtime = self.clone();
        tokio::task::spawn_blocking(move || {
            let mut db = runtime.db.lock().map_err(|_| "Aux queue unavailable")?;
            f(&mut db)
        })
        .await
        .map_err(|e| e.to_string())?
    }
    pub(crate) async fn submit(
        self: &Arc<Self>,
        body: &Value,
        interactive: bool,
    ) -> Result<Value, String> {
        let id = self.enqueue(body, interactive, false).await?;
        self.wait(&id).await
    }

    pub(crate) async fn enqueue(
        self: &Arc<Self>,
        body: &Value,
        interactive: bool,
        resume: bool,
    ) -> Result<String, String> {
        let id = body["id"]
            .as_str()
            .map(str::trim)
            .filter(|s| {
                !s.is_empty()
                    && s.len() <= 80
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            })
            .map(str::to_owned)
            .map(Ok)
            .unwrap_or_else(random_uuid_v4)
            .map_err(|e| e.to_string())?;
        let mut job = json!({"prompt":body["prompt"],"type":body["type"].as_str().filter(|s|!s.is_empty()).unwrap_or("manual"),"meta":body.get("meta").filter(|v|truthy(v)).cloned().unwrap_or(json!({}))});
        if let Some(system) = body.get("systemPrompt") {
            job["systemPrompt"] = system.clone();
        }
        let key = id.clone();
        let lane = if matches!(
            job["type"].as_str(),
            Some("memory_review" | "memory_distill")
        ) {
            "serial"
        } else {
            "pool"
        };
        let task = json!({"id":id,"type":job["type"],"lane":lane,"priority":if interactive{"interactive"}else{"background"},"meta":job["meta"]});
        let runtime = self.clone();
        self.with_db(move |db| {
            if resume && db.contains(&key)? {
                runtime.wake.notify_one();
                return Ok(());
            }
            if db.enqueue(&key, &job, interactive)? {
                runtime.wake.notify_one();
                let depth = db.queue_depth().unwrap_or(0);
                let _ = runtime.events.send(
                    json!({"type":"aux_event","status":"queued","task":task,"queueDepth":depth}),
                );
            }
            Ok(())
        })
        .await?;
        Ok(id)
    }

    pub(crate) async fn wait(self: &Arc<Self>, id: &str) -> Result<Value, String> {
        let mut changes = self.changes.subscribe();
        loop {
            let key = id.to_owned();
            if let Some(answer) = self.with_db(move |db| db.result(&key)).await? {
                return Ok(answer);
            }
            changes
                .changed()
                .await
                .map_err(|_| "server is shutting down")?;
        }
    }
    pub(crate) async fn cancel(self: &Arc<Self>, id: &str) -> Result<(), String> {
        let key = id.to_owned();
        let runtime = self.clone();
        self.with_db(move |db| {
            if db.cancel(&key)? {
                let _ = runtime
                    .events
                    .send(json!({"type":"aux_event","status":"cancelled","task":{"id":key}}));
                runtime.cancellations.send_replace(());
                runtime.changes.send_replace(());
                runtime.wake.notify_one();
            }
            Ok(())
        })
        .await
    }

    pub(crate) async fn run(self: Arc<Self>, app: Arc<App>) {
        let mut children = tokio::task::JoinSet::new();
        loop {
            let mut cancellations = self.cancellations.subscribe();
            match self.with_db(|db| db.claim()).await {
                Ok(Some((id, job))) => {
                    let root = app.data_root.clone();
                    let home = app.home_dir.clone();
                    let task = json!({"id":id,"type":job["type"],"meta":job["meta"]});
                    let _ = self
                        .events
                        .send(json!({"type":"aux_event","status":"processing","task":task}));
                    let start = std::time::Instant::now();
                    let runtime = self.clone();
                    children.spawn(async move {
                        let is_agent = multicc_aux_agent::is_agent_job(&job);
                        let (agent_cancel_tx, agent_cancel_rx) = watch::channel(false);
                        let (events_tx, forwarder) = if is_agent {
                            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
                            let ws_events = runtime.events.clone();
                            let task_for_ev = task.clone();
                            let handle = tokio::spawn(async move {
                                while let Some(ev) = rx.recv().await {
                                    if ws_events.receiver_count() > 0 {
                                        let _ = ws_events.send(json!({
                                            "type": "aux_agent_event",
                                            "task": task_for_ev,
                                            "event": ev,
                                        }));
                                    }
                                }
                            });
                            (Some(tx), Some(handle))
                        } else {
                            (None, None)
                        };
                        let request = async move {
                            let res = if is_agent {
                                multicc_aux_agent::run_aux_job(
                                    root,
                                    home,
                                    job,
                                    Some(agent_cancel_rx),
                                    events_tx,
                                )
                                .await
                            } else {
                                aux_transport::execute(root, home, job).await
                            };
                            if let Some(handle) = forwarder {
                                let _ = handle.await;
                            }
                            res
                        };
                        tokio::pin!(request);
                        loop {
                            tokio::select! {
                                biased;
                                change = cancellations.changed() => {
                                    if change.is_err() {
                                        let _ = agent_cancel_tx.send(true);
                                        super::memory_auto::on_aux_job_cancelled(&task);
                                        return None;
                                    }
                                    let key = id.clone();
                                    if matches!(runtime.with_db(move |db| db.result(&key)).await, Ok(Some(_))) {
                                        let _ = agent_cancel_tx.send(true);
                                        super::memory_auto::on_aux_job_cancelled(&task);
                                        return None;
                                    }
                                }
                                (meta, result) = &mut request => return Some((id, meta, result, task, start)),
                            }
                        }
                    });
                    continue;
                }
                Err(_) => {
                    eprintln!("[multicc-gateway] Aux claim failed");
                    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                }
                Ok(None) => (),
            }
            tokio::select! {
                child = children.join_next(), if !children.is_empty() => {
                    let Some(Ok(Some((id, meta, result, task, start)))) = child else { continue };
                    // If storage is temporarily full, retry the commit, never the upstream call.
                    let committed = loop {
                        let (id, meta, result) = (id.clone(), meta.clone(), result.clone());
                        match self.with_db(move |db| db.finish(&id, &meta, &result)).await {
                            Ok(committed) => break committed,
                            Err(_) => eprintln!("[multicc-gateway] Aux result write failed"),
                        }
                        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                    };
                    if matches!(
                        task["type"].as_str(),
                        Some("memory_review" | "memory_distill")
                    ) {
                        let app_for_mem = app.clone();
                        let task_for_mem = task.clone();
                        let outcome_for_mem = result.clone();
                        tokio::spawn(async move {
                            super::memory_auto::on_aux_job_finished(
                                app_for_mem,
                                task_for_mem,
                                outcome_for_mem,
                                committed,
                            )
                            .await;
                        });
                    }
                    if committed && self.events.receiver_count() > 0 {
                        let key=id.clone();
                        if let Ok((Some(answer),status))=self.with_db(move|db|Ok((db.result(&key)?,db.status()?))).await{
                            let ok = answer["ok"] == true;
                            let mut frame = json!({"type":"aux_event","task":{"id":id,"type":task["type"]},"durationMs":start.elapsed().as_millis(),"status":if ok {"done"} else {"error"}});
                            if ok {
                                frame["cancelled"] = false.into();
                                frame["result"] = answer["result"].clone();
                            } else {
                                frame["error"] = answer["error"].clone();
                            }
                            if meta["agent"].is_object() {
                                frame["agent"] = meta["agent"].clone();
                            }
                            let _=self.events.send(frame);let _=self.events.send(json!({"type":"aux_health","health":status["health"]}));
                        }
                    }
                    self.changes.send_replace(());
                }
                _=self.wake.notified()=>()
            }
        }
    }
}

/// Session authorization and parameter decoding belong to the orchestration router.
pub(crate) async fn session_runs(
    app: &App,
    records: &Arc<multicc_core::session_records::SessionRecords>,
    ctx: &RequestCtx,
    session: &str,
    run_id: Option<&str>,
) -> Response<Body> {
    use std::io::{BufRead, BufReader};
    let Some(runtime) = app.aux_jobs.get() else {
        return express::error(ctx, 503, "Aux queue unavailable");
    };
    let records = records.clone();
    let root = app.data_root.clone();
    let session = session.to_owned();
    let run_id = run_id.map(str::to_owned);
    let query = |name| query_string(&query_value(&ctx.original_url, name));
    let message = query("messageId");
    let task = query("taskId");
    let limit = multicc_core::session_git::parse_int10(&query("limit"))
        .unwrap_or(0)
        .clamp(0, 200) as usize;
    let result = runtime
        .with_db(move |db| {
            if records.session(&session.as_str().into())?.is_none() {
                return Ok((404, json!({"error":"session not found"})));
            }
            let path = root.join("aux_runs").join(format!(
                "{}.jsonl",
                multicc_core::chat_history_file::safe_stem(session.encode_utf16())
            ));
            let mut rows: Vec<Value> = match std::fs::File::open(path) {
                Ok(file) => BufReader::new(file)
                    .lines()
                    .map_while(Result::ok)
                    .filter_map(|line| {
                        serde_json::from_str::<Value>(&line)
                            .ok()
                            .filter(Value::is_object)
                    })
                    .collect(),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
                Err(error) => return Err(error.to_string()),
            };
            rows.extend(db.session_runs(&session)?);
            rows.sort_by_key(|row| row["at"].as_i64().unwrap_or_default());
            if let Some(id) = run_id {
                return Ok(
                    match rows.into_iter().rev().find(|row| row["runId"] == id) {
                        Some(run) => (200, json!({"run":run})),
                        None => (404, json!({"error":"aux run not found"})),
                    },
                );
            }
            if !message.is_empty() {
                rows.retain(|row| row["anchorMessageId"] == message);
            } else if !task.is_empty() {
                rows.retain(|row| row["taskId"] == task);
            }
            if limit > 0 {
                rows.drain(..rows.len().saturating_sub(limit));
            }
            Ok((200, json!({"runs":rows})))
        })
        .await;
    match result {
        Ok((code, body)) => express::json(ctx, code, &body, &[]),
        Err(_) => express::error(ctx, 500, "Aux queue unavailable"),
    }
}

pub(super) async fn handle(
    app: &Arc<App>,
    ctx: &RequestCtx,
    route: Route,
    body: &Value,
) -> Option<Response<Body>> {
    let rt = app.aux_jobs.get()?;
    let result = match route {
        Route::GoalPrecheck | Route::SettingsGoalGet | Route::SettingsGoalPost => {
            super::aux_goal::handle(app, route, body).await
        }
        Route::AuxConfigPost => {
            let root = app.data_root.clone();
            let home = app.home_dir.clone();
            let v = body.clone();
            tokio::task::spawn_blocking(move || aux_transport::set_config(&root, &home, &v))
                .await
                .map_err(|e| e.to_string())
        }
        Route::AuxEnqueue if !truthy(&body["prompt"]) => {
            Ok((400, json!({"error":"prompt required"})))
        }
        Route::AuxEnqueue => {
            // Public HTTP enqueue strips `systemPrompt`/`tracePath` and confines agent runs
            // to safe non-mutating profiles (`diagnose` / `readonly` / `none`).
            let mut sanitized_meta = body.get("meta").cloned().unwrap_or(Value::Null);
            if let Some(obj) = sanitized_meta.as_object_mut() {
                obj.remove("systemPrompt");
                obj.remove("tracePath");
                let requested = obj
                    .get("profile")
                    .and_then(Value::as_str)
                    .or_else(|| {
                        obj.get("agent")
                            .and_then(|a| a.get("profile"))
                            .and_then(Value::as_str)
                    })
                    .unwrap_or("");
                let safe_profile = match requested.trim().to_ascii_lowercase().as_str() {
                    "none" | "text" | "off" => "none",
                    "readonly" | "read_only" | "read-only" | "ro" => "readonly",
                    _ => "diagnose",
                };
                if body["type"].as_str() == Some("diagnose")
                    || body["type"].as_str() == Some("agent")
                    || obj
                        .get("agent")
                        .is_some_and(|v| v == &json!(true) || v.is_object())
                {
                    obj.insert("profile".into(), json!(safe_profile));
                    if let Some(agent_obj) = obj.get_mut("agent").and_then(Value::as_object_mut) {
                        agent_obj.remove("systemPrompt");
                        agent_obj.remove("tracePath");
                        agent_obj.insert("profile".into(), json!(safe_profile));
                    }
                }
            }
            let job = json!({"id":body["id"], "type":body["type"], "prompt":body["prompt"], "meta":sanitized_meta});
            match rt.submit(&job, true).await {
                Err(e) if e == multicc_core::aux_jobs::PAYLOAD_CONFLICT => Ok((
                    409,
                    json!({"ok":false,"error":e,"taskId":body["id"].as_str().map(str::trim)}),
                )),
                result => result.map(|v| (200, v)),
            }
        }
        Route::AuxCancel if !truthy(&body["id"]) => {
            Ok((400, json!({"ok":false,"error":"id required"})))
        }
        Route::AuxCancel => {
            let id = multicc_core::js::js_to_string(&multicc_core::js::from_serde(&body["id"]))
                .to_string_lossy();
            rt.cancel(&id).await.map(|_| (200, json!({"ok":true})))
        }
        Route::AuxStatus | Route::AuxHealth => rt.with_db(|db| db.status()).await.map(|s| {
            (
                200,
                if route == Route::AuxHealth {
                    json!({"health":s["health"]})
                } else {
                    s
                },
            )
        }),
        Route::AuxHistory => {
            let root = app.data_root.clone();
            let limit = multicc_core::session_git::parse_int10(&query_string(&query_value(
                &ctx.original_url,
                "limit",
            )))
            .filter(|n| *n != 0)
            .unwrap_or(50)
            .min(200);
            rt.with_db(move |db| db.history(&root, limit as i64))
                .await
                .map(|v| (200, v))
        }
        _ => return None,
    };
    Some(match result {
        Ok((code, v)) => express::json(ctx, code, &v, &[]),
        Err(_) => express::error(ctx, 500, "Aux queue unavailable"),
    })
}

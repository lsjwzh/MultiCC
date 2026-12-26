//! Resident process state and configured channel uses owned by the standalone daemon.
use super::{
    express::{self, RequestCtx},
    plugins::discovery::{self, fallback, items, limited, valid_id},
    App,
};
use axum::{body::Body, http::Response};
use multicc_core::{events, js::serde::truthy, plugin_routes};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashSet},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::Command,
    sync::{mpsc, oneshot},
    task::JoinHandle,
};

pub(crate) mod im;

type Row = Arc<Mutex<Value>>;
#[derive(Default)]
pub(crate) struct Registry {
    rows: Mutex<BTreeMap<String, Row>>,
    pipes: Mutex<BTreeMap<String, mpsc::Sender<Rpc>>>,
    control: std::sync::OnceLock<mpsc::Sender<Control>>,
    pub(crate) catalog: super::plugins::catalog::Cache,
    pub(crate) changes: tokio::sync::Mutex<()>,
    im: im::Control,
}
enum Action {
    Suspend(String),
    Resume(String),
    Enabled(String, bool),
}
struct Control(Action, oneshot::Sender<Result<(), String>>);
struct Rpc {
    frame: Value,
    reply: oneshot::Sender<Result<Value, &'static str>>,
}
type Replies = Arc<Mutex<BTreeMap<u64, oneshot::Sender<Result<Value, &'static str>>>>>;

impl Registry {
    async fn control(&self, action: Action) -> Result<(), String> {
        let (send, reply) = oneshot::channel();
        let worker = self.control.get().ok_or("常驻插件管理尚未就绪")?;
        worker
            .send(Control(action, send))
            .await
            .map_err(|_| "常驻插件管理已停止")?;
        reply.await.map_err(|_| "常驻插件管理已停止")?
    }

    pub(crate) async fn suspend(&self, id: &str) -> Result<(), String> {
        self.control(Action::Suspend(id.to_owned())).await
    }

    pub(crate) async fn resume(&self, id: &str) -> Result<(), String> {
        self.control(Action::Resume(id.to_owned())).await
    }

    pub(crate) async fn set_enabled(&self, id: &str, enabled: bool) -> Result<(), String> {
        self.control(Action::Enabled(id.to_owned(), enabled)).await
    }

    pub(crate) async fn request(
        &self,
        id: &str,
        mut body: Value,
        kind: &str,
        timeout: Duration,
    ) -> Result<Value, (u16, &'static str)> {
        let row = self.row(id);
        if row["running"] != true {
            return Err((503, "插件常驻进程没有运行"));
        }
        if row["ready"] != true {
            return Err((503, "插件常驻进程正在启动"));
        }
        let pipe = self
            .pipes
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or((503, "插件已停止"))?;
        let (send, reply) = oneshot::channel();
        body["type"] = json!(kind);
        pipe.try_send(Rpc {
            frame: body,
            reply: send,
        })
        .map_err(|_| (503, "插件命令队列不可用"))?;
        tokio::time::timeout(timeout, reply)
            .await
            .map_err(|_| (504, "插件没有及时回应"))?
            .map_err(|_| (503, "插件进程已退出"))?
            .map_err(|message| (503, message))
    }

    pub(crate) fn row(&self, id: &str) -> Value {
        self.rows
            .lock()
            .unwrap()
            .get(id)
            .map(|row| row.lock().unwrap().clone())
            .unwrap_or_default()
    }
}
struct Spec {
    id: String,
    dir: PathBuf,
    binary: Option<PathBuf>,
    modified: Option<SystemTime>,
    status: Value,
}
struct Slot {
    spec: Spec,
    row: Row,
    process: Option<Worker>,
    enabled: bool,
    pipe: Option<mpsc::Sender<Rpc>>,
}
impl Slot {
    async fn stop(self) {
        if let Some(worker) = self.process {
            worker.stop().await;
        }
    }
}
pub(crate) struct Worker(oneshot::Sender<()>, JoinHandle<()>);
impl Worker {
    pub(crate) async fn stop(self) {
        let _ = self.0.send(());
        let _ = self.1.await;
    }
}

fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}
fn read(path: &Path) -> Value {
    std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn scan(roots: &[(PathBuf, &'static str)]) -> Vec<Spec> {
    let platform_arch = discovery::platform();
    let platform = platform_arch.split('-').next().unwrap_or("");
    discovery::scan(roots).0.into_iter().filter_map(|plugin| {
        let m = &plugin.manifest;
        if m["engine"]["resident"] != true {
            return None;
        }
        let dto = plugin.dto();
        let unsupported = if plugin.binary.is_none() {
            Some("binary-missing")
        } else if dto["channel"]["platforms"].as_array().is_some_and(|p| !p.iter().any(|v| v == platform))
            || m["requires"]["platforms"].as_array().is_some_and(|p| !p.is_empty() && !p.iter().any(|v| v["os"] == platform))
        {
            Some("platform")
        } else {
            None
        };
        let id = plugin.id;
        let mut status = json!({"id":id,"name":dto["name"],"nameEn":dto["nameEn"],"version":dto["version"],
                               "channel":dto["channel"],"ui":null,"running":false,"ready":false});
        if let Some(reason) = unsupported {
            status["unsupported"] = json!(reason);
        } else {
            if let Some(ui) = dto["ui"].as_str() {
                status["ui"] = json!(format!("/plugins/{id}/{}", ui.trim_start_matches('/')));
            }
            for k in ["pid", "startedAt", "readyAt", "lastExit"] {
                status[k] = Value::Null;
            }
            status["restarts"] = 0.into();
        }
        status["alerts"] = json!([]);
        let modified = plugin.binary.as_ref().and_then(|b| b.metadata().ok()?.modified().ok());
        Some(Spec { id, dir: plugin.dir, binary: plugin.binary, modified, status })
    }).collect()
}

fn alert(row: &mut Value, msg: &Value, from_host: bool) {
    let key = limited(&msg["key"], 64);
    if !valid_id(&key) {
        return;
    }
    let alerts = row["alerts"].as_array_mut().unwrap();
    if let Some(i) = alerts.iter().position(|a| a["key"] == key) {
        if msg["resolved"] == true {
            alerts.remove(i);
        }
        return;
    }
    if msg["resolved"] != true && alerts.len() < 20 {
        alerts.push(json!({"key":key,"level":if msg["level"]=="critical"{"critical"}else{"warn"},"title":fallback(&json!(limited(&msg["title"],120)),json!(key)),"body":limited(&msg["body"],500),"at":now(),"fromHost":from_host}));
    }
}
fn down_alert(row: &Row) {
    let mut r = row.lock().unwrap();
    if r["ready"] == true {
        return;
    }
    let name = r["name"].as_str().unwrap_or("");
    let title = format!("{name} 停止运行");
    let body = if r["lastExit"].is_null() {
        "插件进程启动后一直没有就绪。在 MultiCC「资料与插件 → 插件」查看。".to_owned()
    } else {
        let last = r["lastExit"]["signal"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("退出码 {}", r["lastExit"]["code"]));
        format!("插件进程已重启 {} 次仍未恢复（最后一次退出：{last}）。在 MultiCC「资料与插件 → 插件」查看。",r["restarts"])
    };
    alert(
        &mut r,
        &json!({"key":"plugin-down","title":title,"level":"critical","body":body}),
        true,
    );
}
async fn down_timer(row: &Row, down: i64) {
    tokio::time::sleep(Duration::from_millis((down + 60010 - now()).max(0) as u64)).await;
    down_alert(row);
    std::future::pending::<()>().await;
}
async fn send_request(
    stdin: &mut tokio::process::ChildStdin,
    pending: &Replies,
    row: &Row,
    id: u64,
    mut request: Rpc,
) -> std::io::Result<()> {
    if request.reply.is_closed() {
        return Ok(());
    }
    if row.lock().unwrap()["ready"] != true {
        let _ = request.reply.send(Err("插件常驻进程正在启动"));
        return Ok(());
    }
    request.frame["id"] = json!(id);
    let mut line = serde_json::to_vec(&request.frame)?;
    line.push(b'\n');
    {
        let mut pending = pending.lock().unwrap();
        pending.retain(|_, reply| !reply.is_closed());
        if pending.len() >= 16 || line.len() > 4 * 1024 * 1024 {
            let _ = request.reply.send(Err("插件命令队列或输入超限"));
            return Ok(());
        }
        pending.insert(id, request.reply);
    }
    tokio::time::timeout(Duration::from_secs(2), stdin.write_all(&line))
        .await
        .map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::TimedOut, "plugin stdin write timed out")
        })?
}

async fn watch(
    row: Row,
    binary: PathBuf,
    dir: PathBuf,
    data: PathBuf,
    id: String,
    port: u16,
    controls: (oneshot::Receiver<()>, mpsc::Receiver<Rpc>),
) {
    let (mut stop, mut requests) = controls;
    let mut next_id = 1u64;
    let mut failures = 0usize;
    let mut down = now();
    let manifest_version = row.lock().unwrap()["version"].clone();
    loop {
        let started = now();
        row.lock().unwrap()["startedAt"] = started.into();
        let result = Command::new(&binary)
            .arg("serve")
            .current_dir(&dir)
            .env("MULTICC_PLUGIN_ID", &id)
            .env("MULTICC_PLUGIN_PROTOCOL", "1")
            .env("MULTICC_PLUGIN_DATA_DIR", data.join(&id))
            .env("MULTICC_BASE_URL", format!("http://127.0.0.1:{port}"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn();
        let exit = match result {
            Ok(mut child) => {
                {
                    let mut r = row.lock().unwrap();
                    r["pid"] = json!(child.id());
                    r["running"] = true.into();
                }
                let output = child.stdout.take().unwrap();
                let status = row.clone();
                let pending: Replies = Default::default();
                let replies = pending.clone();
                let manifest_version = &manifest_version;
                let reader = async move {
                    let mut r = BufReader::new(output);
                    loop {
                        let mut line = vec![];
                        let count = (&mut r)
                            .take(4 * 1024 * 1024 + 1)
                            .read_until(b'\n', &mut line)
                            .await?;
                        if count == 0 {
                            return Ok::<_, std::io::Error>(false);
                        }
                        if count > 4 * 1024 * 1024 {
                            return Ok(true);
                        }
                        if let Ok(msg) = serde_json::from_slice::<Value>(&line) {
                            if let Some(id) = msg["id"].as_u64() {
                                if let Some(reply) = replies.lock().unwrap().remove(&id) {
                                    let _ = reply.send(Ok(msg));
                                    continue;
                                }
                            }
                            let mut row = status.lock().unwrap();
                            match msg["event"].as_str() {
                                Some("hello") => {
                                    row["ready"] = true.into();
                                    row["readyAt"] = now().into();
                                    let version = limited(&msg["version"], 40);
                                    row["version"] = if version.is_empty() {
                                        manifest_version.clone()
                                    } else {
                                        version.into()
                                    };
                                    alert(
                                        &mut row,
                                        &json!({"key":"plugin-down","resolved":true}),
                                        true,
                                    );
                                }
                                Some("alert") => alert(&mut row, &msg, false),
                                _ => {}
                            }
                        }
                    }
                };
                // Keep stdin open for the entire child lifetime (Child::wait closes its owned stdin).
                let mut lifeline = child.stdin.take().unwrap();
                tokio::pin!(reader);
                let supervise = async {
                    loop {
                        tokio::select! {
                            result = child.wait() => break result,
                            read = &mut reader => {
                                if matches!(read, Ok(true) | Err(_)) { let _ = child.start_kill(); }
                                break child.wait().await;
                            }
                            Some(request) = requests.recv() => {
                                if let Err(error) = send_request(&mut lifeline, &pending, &row, next_id, request).await {
                                    let _ = child.start_kill();
                                    let _ = child.wait().await;
                                    break Err(error);
                                }
                                next_id += 1;
                            }
                        }
                    }
                };
                let result = tokio::select! {
                    res=supervise=>Some(res),_=down_timer(&row,down)=>unreachable!(),_=&mut stop=>None
                };
                let Some(result) = result else {
                    drop(lifeline);
                    if tokio::time::timeout(Duration::from_secs(3), child.wait())
                        .await
                        .is_err()
                    {
                        let _ = child.kill().await;
                    }
                    return;
                };
                match result {
                    Ok(status) => {
                        #[cfg(unix)]
                        let signal = {
                            use std::os::unix::process::ExitStatusExt;
                            crate::remote_child::signal_name(status.signal())
                        };
                        #[cfg(not(unix))]
                        let signal: Option<String> = None;
                        json!({"code":status.code(),"signal":signal,"at":now()})
                    }
                    Err(e) => json!({"code":null,"signal":null,"at":now(),"error":e.to_string()}),
                }
            }
            Err(e) => {
                json!({"code":null,"signal":null,"at":now(),"error":format!("spawn {} {}",binary.display(), match e.kind(){std::io::ErrorKind::PermissionDenied=>"EACCES",std::io::ErrorKind::NotFound=>"ENOENT",_=>"EIO"})})
            }
        };
        if now() - started >= 60000 {
            failures = 0
        }
        let delay = [1, 5, 30, 300][failures.min(3)];
        failures += 1;
        {
            let mut r = row.lock().unwrap();
            if r["ready"] == true {
                down = now();
            }
            r["running"] = false.into();
            r["ready"] = false.into();
            r["pid"] = Value::Null;
            r["readyAt"] = Value::Null;
            r["lastExit"] = exit;
            r["restarts"] = failures.into();
        }
        tokio::select! {_=tokio::time::sleep(Duration::from_secs(delay))=>{},_=down_timer(&row,down)=>unreachable!(),_=&mut stop=>return}
    }
}
async fn reconcile(
    app: &App,
    port: u16,
    slots: &mut BTreeMap<String, Slot>,
    disabled: &HashSet<String>,
    suspended: &HashSet<String>,
) {
    let roots = discovery::roots(app);
    let Ok(specs) = tokio::task::spawn_blocking(move || scan(&roots)).await else {
        return;
    };
    let ids: HashSet<_> = specs.iter().map(|s| s.id.as_str()).collect();
    let removed: Vec<_> = slots
        .keys()
        .filter(|k| !ids.contains(k.as_str()))
        .cloned()
        .collect();
    for id in removed {
        if let Some(slot) = slots.remove(&id) {
            slot.stop().await;
        }
    }
    for mut spec in specs {
        let enabled = !disabled.contains(&spec.id) && !suspended.contains(&spec.id);
        spec.status["enabled"] = json!(!disabled.contains(&spec.id));
        if slots.get(&spec.id).is_some_and(|s| {
            s.spec.binary == spec.binary
                && s.spec.modified == spec.modified
                && s.spec.status == spec.status
                && s.enabled == enabled
        }) {
            continue;
        }
        if let Some(slot) = slots.remove(&spec.id) {
            slot.stop().await;
        }
        let row = Arc::new(Mutex::new(spec.status.clone()));
        let (process, pipe) = match spec
            .binary
            .as_ref()
            .filter(|_| enabled && spec.status["unsupported"].is_null())
        {
            Some(bin) => {
                let (stop, stopped) = oneshot::channel();
                let (send, recv) = mpsc::channel(16);
                let worker = Worker(
                    stop,
                    tokio::spawn(watch(
                        row.clone(),
                        bin.clone(),
                        spec.dir.clone(),
                        discovery::user_base(app).join("plugins-data"),
                        spec.id.clone(),
                        port,
                        (stopped, recv),
                    )),
                );
                (Some(worker), Some(send))
            }
            None => (None, None),
        };
        slots.insert(
            spec.id.clone(),
            Slot {
                spec,
                row,
                process,
                enabled,
                pipe,
            },
        );
    }
    *app.channels.pipes.lock().unwrap() = slots
        .iter()
        .filter_map(|(id, s)| Some((id.clone(), s.pipe.clone()?)))
        .collect();
    *app.channels.rows.lock().unwrap() = slots
        .iter()
        .map(|(id, s)| (id.clone(), s.row.clone()))
        .collect();
}

async fn persist_disabled(file: PathBuf, disabled: HashSet<String>) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
        let mut ids: Vec<_> = disabled.into_iter().collect();
        ids.sort();
        std::fs::create_dir_all(file.parent().unwrap()).map_err(|e| e.to_string())?;
        multicc_core::provider_store::atomic_write(&file, &json!(ids))
    })
    .await
    .map_err(|e| e.to_string())?
}

pub(crate) async fn start(app: &Arc<App>, port: u16) -> Worker {
    let app = app.clone();
    let (stop, mut stopped) = oneshot::channel();
    let (ready, started) = oneshot::channel();
    let (send, mut commands) = mpsc::channel(16);
    let _ = app.channels.control.set(send);
    let join = tokio::spawn(async move {
        let mut slots = BTreeMap::new();
        let mut suspended = HashSet::new();
        let config = discovery::user_base(&app).join("plugins-resident-disabled.json");
        let saved = config.clone();
        let mut disabled: HashSet<String> = tokio::task::spawn_blocking(move || {
            items(&read(&saved))
                .iter()
                .filter_map(Value::as_str)
                .filter(|id| valid_id(id))
                .map(str::to_owned)
                .collect()
        })
        .await
        .unwrap_or_default();
        reconcile(&app, port, &mut slots, &disabled, &suspended).await;
        let _ = ready.send(());
        let mut sweep = tokio::time::interval_at(
            tokio::time::Instant::now() + Duration::from_secs(30),
            Duration::from_secs(30),
        );
        loop {
            let Control(action, reply) = tokio::select! {
                biased;
                _ = &mut stopped => break,
                Some(cmd) = commands.recv() => cmd,
                _ = sweep.tick() => {
                    reconcile(&app, port, &mut slots, &disabled, &suspended).await;
                    continue;
                }
            };
            let result = match action {
                Action::Suspend(id) => {
                    suspended.insert(id);
                    Ok(())
                }
                Action::Resume(id) => {
                    suspended.remove(&id);
                    Ok(())
                }
                Action::Enabled(id, enabled) => {
                    let mut next = disabled.clone();
                    let changed = if enabled {
                        next.remove(&id)
                    } else {
                        next.insert(id)
                    };
                    if changed {
                        persist_disabled(config.clone(), next.clone())
                            .await
                            .map(|()| disabled = next)
                    } else {
                        Ok(())
                    }
                }
            };
            if result.is_ok() {
                reconcile(&app, port, &mut slots, &disabled, &suspended).await;
            }
            let _ = reply.send(result);
        }
        tokio::join!(
            app.channels.im.stop(),
            futures_util::future::join_all(slots.into_values().map(Slot::stop)),
        );
    });
    let _ = started.await;
    Worker(stop, join)
}
fn usage(
    root: &Path,
    records: Option<&multicc_core::session_records::SessionRecords>,
) -> Vec<Value> {
    let mut result = vec![];
    for sub in items(&read(&root.join("channel-subscriptions.json"))["subscriptions"]) {
        let p = sub["plugin"].as_str().unwrap_or("");
        let t = sub["target"].as_str().unwrap_or("");
        if sub["id"].is_string()
            && sub["enabled"] != false
            && valid_id(p)
            && p.len() <= 64
            && p.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            && !t.is_empty()
            && t.len() <= 64
            && t.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
        {
            result.push(json!({"plugin":p,"kind":"push"}));
        }
    }
    let mut add = |rule: &Value| {
        if truthy(&rule["enabled"]) {
            for a in items(&events::channel_actions(Some(rule))) {
                result.push(json!({"plugin":a["plugin"],"kind":"hook"}));
            }
        }
    };
    for rule in items(&read(&root.join("event_rules.json"))["rules"]) {
        add(rule);
    }
    if let Some(records) = records {
        if let Ok(rows) = records.read(|tables| {
            let mut found = Vec::new();
            for session in tables.sessions.values() {
                if let Some(multicc_core::js::JsValue::Array(triggers)) = session.get("triggers") {
                    for t in triggers {
                        if let Some(multicc_core::js::JsValue::String(kind)) = t.get("type") {
                            if kind == "event" {
                                found.push(multicc_core::js::to_serde(&t));
                            }
                        }
                    }
                }
            }
            found
        }) {
            for t in &rows {
                add(t);
            }
            return result;
        }
    }
    for session in super::directory_list::records(&root.join("sessions.json")).unwrap_or_default() {
        for t in items(&session["triggers"]) {
            if t["type"] == "event" {
                add(t);
            }
        }
    }
    result
}
pub(crate) async fn list(app: &Arc<App>, ctx: &RequestCtx) -> Response<Body> {
    let rows: Vec<_> = app
        .channels
        .rows
        .lock()
        .unwrap()
        .values()
        .map(|v| v.lock().unwrap().clone())
        .collect();
    let root = app.data_root.clone();
    let records = app.session_records().ok();
    match tokio::task::spawn_blocking(move || {
        plugin_routes::shape_channels(&rows, &usage(&root, records.as_deref()))
    })
    .await
    {
        Ok(Ok(rows)) => express::send(
            ctx,
            200,
            "application/json; charset=utf-8",
            plugin_routes::channels_response(true, &rows).into_bytes(),
            &[("Cache-Control", plugin_routes::CHANNELS_CACHE_CONTROL)],
        ),
        _ => express::error(ctx, 500, "channel status unavailable"),
    }
}

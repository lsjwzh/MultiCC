use super::*;
use crate::app::express::{self, RequestCtx};
use axum::{
    body::Body,
    http::{Method, Response},
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse,
    },
};
use multicc_core::{random_id, state_file};
use std::{
    convert::Infallible,
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
};
use tokio::sync::Mutex as AsyncMutex;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Status,
    Config,
    SaveConfig,
    Gateway,
    SetGateway,
    DeleteGateway,
    ResetGateway,
    Start,
    Stop,
    Send,
    Logs,
    Events,
    Qr,
    Login,
    Logout,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Route(Platform, Action);

pub(crate) fn claim(standalone: bool, method: &Method, path: &str) -> Option<Route> {
    if !standalone {
        return None;
    }
    let path = path.strip_suffix('/').unwrap_or(path).to_ascii_lowercase();
    let (platform, path) = path.strip_prefix("/api/")?.split_once('/')?;
    let platform = match platform {
        "wechat" => Platform::Wechat,
        "feishu" => Platform::Feishu,
        "telegram" => Platform::Telegram,
        "discord" => Platform::Discord,
        "slack" => Platform::Slack,
        _ => return None,
    };
    let action = match (method.as_str(), path) {
        ("GET" | "HEAD", "status") => Action::Status,
        ("GET" | "HEAD", "config") => Action::Config,
        ("POST", "config") => Action::SaveConfig,
        ("GET" | "HEAD", "gateway") => Action::Gateway,
        ("PUT", "gateway") => Action::SetGateway,
        ("DELETE", "gateway") => Action::DeleteGateway,
        ("POST", "gateway/reset") => Action::ResetGateway,
        ("POST", "start") => Action::Start,
        ("POST", "stop") => Action::Stop,
        ("POST", "send") => Action::Send,
        ("GET" | "HEAD", "log") => Action::Logs,
        ("GET", "events") => Action::Events,
        ("GET" | "HEAD", "qrcode") if platform == Platform::Wechat => Action::Qr,
        ("GET" | "HEAD", "login-status") if platform == Platform::Wechat => Action::Login,
        ("POST", "logout") if platform == Platform::Wechat => Action::Logout,
        _ => return None,
    };
    Some(Route(platform, action))
}

#[derive(Default)]
struct Slot {
    live: Arc<Live>,
    worker: Option<Worker>,
    manual: Option<mpsc::Sender<Manual>>,
    binding: Option<Binding>,
    qr: Option<String>,
    qr_generation: u64,
    login: Option<String>,
}

impl Slot {
    async fn stop(&mut self) {
        self.manual = None;
        self.binding = None;
        if let Some(worker) = self.worker.take() {
            worker.stop().await;
            self.live.note("system", "channel stopped");
        }
    }
}

#[derive(Default)]
pub(crate) struct Control {
    closing: AtomicBool,
    slots: [AsyncMutex<Slot>; 5],
}

impl Control {
    pub(in crate::app::resident_channels) async fn stop(&self) {
        self.closing.store(true, Ordering::Release);
        futures_util::future::join_all(self.slots.iter().map(|slot| async {
            slot.lock().await.stop().await;
        }))
        .await;
    }
}

fn config_file(app: &App, platform: Platform) -> PathBuf {
    app.data_root
        .join("bridges")
        .join(format!("{}-config.json", platform.name()))
}

async fn config(app: &App, platform: Platform) -> Result<Value> {
    let file = config_file(app, platform);
    let legacy = app
        .package_root
        .join("plugins/bridges")
        .join(file.file_name().unwrap());
    tokio::task::spawn_blocking(move || {
        let bytes = match std::fs::read(&file) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                match std::fs::read(legacy) {
                    Ok(bytes) => {
                        state_file::write_bytes_atomic(&file, &bytes, 0o600, 0o700)
                            .map_err(|_| Failure("cannot migrate channel config"))?;
                        bytes
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        return Ok(json!({}))
                    }
                    Err(_) => return Err(Failure("cannot read legacy channel config")),
                }
            }
            Err(_) => return Err(Failure("cannot read channel config")),
        };
        let value: Value =
            serde_json::from_slice(&bytes).map_err(|_| Failure("invalid channel config"))?;
        if !value.is_object() {
            return Err(Failure("invalid channel config"));
        }
        Ok(value)
    })
    .await
    .map_err(|_| Failure("channel configuration reader stopped"))?
}

async fn save(app: &App, platform: Platform, value: &Value) -> Result<()> {
    let file = config_file(app, platform);
    let data = serde_json::to_vec_pretty(value).map_err(|_| Failure("invalid channel config"))?;
    tokio::task::spawn_blocking(move || state_file::write_bytes_atomic(&file, &data, 0o600, 0o700))
        .await
        .map_err(|_| Failure("channel configuration writer stopped"))?
        .map_err(|_| Failure("cannot persist channel config"))
}

fn public_config(platform: Platform, config: &Value) -> Value {
    let configured = platform.configured(config);
    match platform {
        Platform::Wechat => {
            json!({"outputIdle":config["outputIdle"].as_i64().filter(|v| *v != 0).unwrap_or(5000),"loggedIn":configured})
        }
        Platform::Feishu => {
            json!({"appId":field(config,"appId"),"domain":domain(config),"configured":configured})
        }
        Platform::Slack => {
            json!({"configured":configured,"botTokenSet":!field(config,"botToken").is_empty(),
            "appTokenSet":!field(config,"appToken").is_empty()})
        }
        _ => json!({"botToken":if configured {"***"} else {""},"configured":configured}),
    }
}

fn domain(config: &Value) -> &str {
    config["domain"]
        .as_str()
        .filter(|domain| !domain.is_empty())
        .unwrap_or("feishu")
}

fn update(platform: Platform, config: &mut Value, body: &Value) -> Result<()> {
    let keys: &[&str] = match platform {
        Platform::Wechat => &["botToken", "baseUrl"],
        Platform::Feishu => &["appId", "appSecret", "domain"],
        Platform::Slack => &["botToken", "appToken"],
        _ => &["botToken"],
    };
    for key in keys
        .iter()
        .copied()
        .chain(["allowedSender", "allowedConversation", "taskId"])
    {
        let Some(raw) = body.get(key) else {
            continue;
        };
        let value = raw
            .as_str()
            .ok_or(Failure("channel config fields must be strings"))?
            .trim();
        if value.len() > 4096
            || (matches!(key, "allowedSender" | "allowedConversation" | "taskId")
                && value.len() > 256)
        {
            return Err(Failure("channel config field too long"));
        }
        if value != "***" {
            config[key] = json!(value);
        }
    }
    if platform == Platform::Wechat {
        if let Some(ms) = body["outputIdle"].as_i64() {
            config["outputIdle"] = json!(ms);
        }
    }
    Ok(())
}

fn status(platform: Platform, slot: &Slot, config: &Value, gateway: Value) -> Value {
    let info = slot.live.info.lock().unwrap();
    let target = info.target.as_ref().map(|event| event.target.as_str());
    let configured = platform.configured(config);
    let mut dto = json!({"running":info.running,"chatConnected":info.running && !gateway.is_null(),"gateway":gateway});
    match platform {
        Platform::Wechat => {
            if !dto["gateway"].is_null() {
                let gateway = &dto["gateway"];
                dto["gateway"] = json!({"id":gateway["id"],"cli":gateway["cli"],"cliSessionId":gateway["cliSessionId"]});
            }
            dto["loggedIn"] = json!(configured);
            dto["loginTime"] = json!(slot.login);
            dto["currentUser"] = target.map_or(Value::Null, |_| json!({"hasToken":true}));
        }
        Platform::Feishu => {
            if !dto["gateway"].is_null() {
                let gateway = &dto["gateway"];
                dto["gateway"] = json!({"id":gateway["id"],"cli":gateway["cli"],"cliSessionId":gateway["cliSessionId"]});
            }
            dto["configured"] = json!(configured);
            dto["domain"] = json!(domain(config));
            dto["startTime"] = json!(info.started);
            dto["wsConnected"] = json!(info.connected);
            dto["currentChat"] = target.map_or(Value::Null, |id| json!({"chatId":id}));
        }
        _ => {
            dto["configured"] = json!(configured);
            dto["startTime"] = json!(info.started);
            match platform {
                Platform::Telegram => {
                    dto["polling"] = json!(info.connected);
                    dto["currentChat"] =
                        target.map_or(Value::Null, |id| json!({"chatId":id.parse::<i64>().ok()}));
                }
                Platform::Discord => {
                    dto["wsConnected"] = json!(info.connected);
                    dto["currentChannel"] =
                        target.map_or(Value::Null, |id| json!({"channelId":id}));
                }
                _ => {
                    dto["socketConnected"] = json!(info.connected);
                    dto["currentChannel"] = target.map_or(Value::Null, |id| json!({"channel":id}));
                }
            }
        }
    }
    dto
}

fn error(ctx: &RequestCtx, status: u16, error: Failure) -> Response<Body> {
    express::json(ctx, status, &json!({"error":error.0}), &[])
}

fn record_result(result: std::result::Result<Value, String>) -> Result<Value> {
    result.map_err(|_| Failure("channel gateway operation failed"))
}

fn events(slot: &Slot) -> Response<Body> {
    let receiver = slot.live.events.subscribe();
    let stream = futures_util::stream::unfold(receiver, |mut receiver| async {
        loop {
            match receiver.recv().await {
                Ok(log) => {
                    return Some((
                        Ok::<_, Infallible>(Event::default().data(log.to_string())),
                        receiver,
                    ))
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    });
    let mut response = Sse::new(stream)
        .keep_alive(
            KeepAlive::new()
                .interval(Duration::from_secs(5))
                .text("heartbeat"),
        )
        .into_response();
    response
        .headers_mut()
        .insert("x-accel-buffering", "no".parse().unwrap());
    response
}

async fn launch(
    app: &Arc<App>,
    platform: Platform,
    slot: &mut Slot,
    config: &Value,
    gateway: &Value,
) -> Result<()> {
    if slot.worker.is_some() {
        return Err(Failure("Bridge is already running"));
    }
    if !platform.configured(config) {
        return Err(Failure("channel credentials are missing"));
    }
    let binding = Binding::read(config)?;
    if binding.task.is_none() && gateway.is_null() {
        return Err(Failure("Gateway not created"));
    }
    let transport = Transport::new(platform, config).await?;
    let identity = key(&[
        platform.name(),
        field(config, "botToken"),
        field(config, "appToken"),
        field(config, "appId"),
        field(config, "appSecret"),
        field(config, "domain"),
        field(config, "baseUrl"),
        &binding.sender,
        &binding.target,
        binding.task.as_deref().unwrap_or(""),
    ]);
    let file =
        app.data_root
            .join("bridges")
            .join(format!("{}-inbox-{}.json", platform.name(), identity));
    let inbox = Inbox::open(file, binding.clone()).await?;
    {
        let mut live = slot.live.info.lock().unwrap();
        live.running = true;
        live.started =
            Some(chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
    }
    let (worker, manual) = super::start(app, transport, inbox, slot.live.clone());
    slot.worker = Some(worker);
    slot.manual = Some(manual);
    slot.binding = Some(binding);
    slot.live.note("system", "channel started");
    Ok(())
}

async fn manual(
    slot: tokio::sync::MutexGuard<'_, Slot>,
    platform: Platform,
    body: &Value,
) -> Result<Value> {
    let binding = slot.binding.clone().ok_or(Failure("Bridge not started"))?;
    let output = field(body, "target") == platform.name();
    let output_target = match platform {
        Platform::Telegram => body.get("chatId"),
        Platform::Feishu => body.get("chatId"),
        Platform::Discord => body.get("channelId"),
        Platform::Slack => body.get("channel").or_else(|| body.get("chatId")),
        Platform::Wechat => None,
    };
    if let Some(target) = output_target {
        let id = target
            .as_str()
            .map(str::to_owned)
            .or_else(|| target.as_i64().map(|i| i.to_string()));
        if id.as_deref() != Some(&binding.target) {
            return Err(Failure(
                "channel recipient is outside the configured binding",
            ));
        }
    }
    let context = slot
        .live
        .info
        .lock()
        .unwrap()
        .target
        .as_ref()
        .map(|event| event.context.clone())
        .unwrap_or_default();
    if platform == Platform::Wechat && context.is_empty() {
        return Err(Failure("No WeChat user attached"));
    }
    let id = random_id::prefixed_id("manual")
        .map_err(|_| Failure("cannot generate channel message ID"))?;
    let event = Incoming::new(
        id,
        binding.sender,
        binding.target,
        &context,
        field(body, "text"),
    )
    .ok_or(Failure("text is required"))?;
    let queue = slot.manual.clone().ok_or(Failure("Bridge not started"))?;
    drop(slot);
    let (result, delivered) = oneshot::channel();
    queue
        .try_send(Manual {
            event,
            output,
            result,
        })
        .map_err(|_| Failure("channel request queue unavailable"))?;
    tokio::time::timeout(Duration::from_secs(30), delivered)
        .await
        .map_err(|_| Failure("channel request timed out"))?
        .map_err(|_| Failure("Bridge stopped"))?
        .map_err(|_| Failure("channel delivery failed"))?;
    Ok(json!({"ok":true}))
}

pub(crate) async fn handle(
    app: &Arc<App>,
    route: Route,
    ctx: &RequestCtx,
    body: &Value,
) -> Response<Body> {
    let Route(platform, action) = route;
    let control = &app.channels.im;
    let slot = control.slots[platform as usize].lock().await;
    if control.closing.load(Ordering::Acquire) {
        return error(ctx, 503, Failure("channel supervisor is stopping"));
    }
    if matches!(action, Action::Events) {
        return events(&slot);
    }
    let result = handle_action(app, platform, action, ctx, body, slot).await;
    match result {
        Ok(value) => express::json(ctx, 200, &value, &[("Cache-Control", "no-store")]),
        Err(err) => {
            let status = if err.0 != "channel delivery failed"
                && matches!(
                    action,
                    Action::Start | Action::SetGateway | Action::Send | Action::SaveConfig
                ) {
                400
            } else {
                500
            };
            error(ctx, status, err)
        }
    }
}

async fn handle_action(
    app: &Arc<App>,
    platform: Platform,
    action: Action,
    ctx: &RequestCtx,
    body: &Value,
    mut slot: tokio::sync::MutexGuard<'_, Slot>,
) -> Result<Value> {
    let id = platform.gateway();
    if matches!(action, Action::Stop) {
        slot.stop().await;
        return Ok(json!({"ok":true}));
    }
    if matches!(action, Action::Send) {
        return manual(slot, platform, body).await;
    }
    if matches!(action, Action::Qr | Action::Login) {
        return qr(app, action, slot).await;
    }
    let mut stored = config(app, platform).await?;
    match action {
        Action::Status | Action::Gateway | Action::Start => {
            let gateway =
                record_result(ws_chat_native::im_record(app, &id, None, None, "get").await)?;
            match action {
                Action::Status => Ok(status(platform, &slot, &stored, gateway)),
                Action::Gateway => Ok(gateway),
                _ => {
                    if platform == Platform::Wechat && body["outputIdle"].is_number() {
                        update(
                            platform,
                            &mut stored,
                            &json!({"outputIdle":body["outputIdle"]}),
                        )?;
                        save(app, platform, &stored).await?;
                    }
                    launch(app, platform, &mut slot, &stored, &gateway).await?;
                    Ok(json!({"ok":true}))
                }
            }
        }
        Action::Config => Ok(public_config(platform, &stored)),
        Action::SaveConfig => {
            let mut next = stored.clone();
            update(platform, &mut next, body)?;
            if next != stored {
                for name in ["allowedSender", "allowedConversation", "taskId"] {
                    if !field(&stored, name).is_empty()
                        && field(&stored, name) != field(&next, name)
                    {
                        let gateway = record_result(
                            ws_chat_native::im_record(app, &id, None, None, "get").await,
                        )?;
                        if !gateway.is_null() {
                            return Err(Failure(
                                "delete the gateway before changing its channel binding",
                            ));
                        }
                    }
                }
                slot.stop().await;
                save(app, platform, &next).await?;
            }
            if platform == Platform::Slack {
                Ok(json!({"ok":true,"configured":platform.configured(&next)}))
            } else {
                Ok(json!({"ok":true}))
            }
        }
        Action::SetGateway => {
            let cli = field(body, "cli").trim();
            if !matches!(cli, "claude" | "codex") {
                return Err(Failure("cli must be claude or codex"));
            }
            let label = format!("{} Gateway", platform.title());
            record_result(ws_chat_native::im_record(app, &id, Some(cli), Some(&label), "set").await)
        }
        Action::DeleteGateway | Action::ResetGateway => {
            let operation = if matches!(action, Action::DeleteGateway) {
                slot.stop().await;
                "delete"
            } else {
                "reset"
            };
            record_result(ws_chat_native::im_record(app, &id, None, None, operation).await)?;
            Ok(json!({"ok":true}))
        }
        Action::Logs => {
            let query = ctx
                .original_url
                .split_once('?')
                .map_or("", |(_, query)| query);
            let since: i64 = url::form_urlencoded::parse(query.as_bytes())
                .find(|(key, _)| key == "since")
                .and_then(|(_, value)| value.parse().ok())
                .unwrap_or(0);
            let live = slot.live.info.lock().unwrap();
            Ok(Value::Array(
                live.log
                    .iter()
                    .filter(|row| {
                        row["ts"]
                            .as_str()
                            .and_then(|ts| chrono::DateTime::parse_from_rfc3339(ts).ok())
                            .is_some_and(|ts| ts.timestamp_millis() > since)
                    })
                    .cloned()
                    .collect(),
            ))
        }
        Action::Logout => {
            slot.stop().await;
            stored["botToken"] = json!("");
            stored["baseUrl"] = json!("");
            save(app, platform, &stored).await?;
            slot.qr = None;
            slot.qr_generation = slot.qr_generation.wrapping_add(1);
            slot.login = None;
            Ok(json!({"ok":true}))
        }
        Action::Events | Action::Send | Action::Stop | Action::Qr | Action::Login => unreachable!(),
    }
}

async fn qr(
    app: &App,
    action: Action,
    mut slot: tokio::sync::MutexGuard<'_, Slot>,
) -> Result<Value> {
    let transport = Transport::new(Platform::Wechat, &json!({})).await?;
    let control = &app.channels.im;
    let is_qr = matches!(action, Action::Qr);
    let code = if is_qr {
        slot.qr_generation = slot.qr_generation.wrapping_add(1);
        slot.qr = None;
        None
    } else if let Some(code) = &slot.qr {
        Some(code.clone())
    } else {
        return Ok(json!({"status":"no_qrcode"}));
    };
    let generation = slot.qr_generation;
    drop(slot);
    let result = transport.qr(code.as_deref()).await;
    let mut slot = control.slots[Platform::Wechat as usize].lock().await;
    if control.closing.load(Ordering::Acquire)
        || generation != slot.qr_generation
        || slot.qr != code
    {
        return Ok(json!({"status":"no_qrcode"}));
    }
    if is_qr {
        let data = result?;
        slot.qr = data["qrcode"].as_str().map(str::to_owned);
        return Ok(json!({"qrcode":data["qrcode"],"image":data["qrcode_img_content"]}));
    }
    let data = match result {
        Ok(data) => data,
        Err(error) => return Ok(json!({"status":"error","error":error.0})),
    };
    if data["status"] == "confirmed" && !field(&data, "bot_token").is_empty() {
        let mut config = config(app, Platform::Wechat).await?;
        config["botToken"] = data["bot_token"].clone();
        config["baseUrl"] = data["baseurl"].clone();
        Transport::new(Platform::Wechat, &config).await?;
        slot.stop().await;
        save(app, Platform::Wechat, &config).await?;
        slot.login = Some(chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
        slot.qr = None;
    }
    Ok(json!({"status":data["status"].as_str().unwrap_or("waiting")}))
}

//! Built-in IM transports share the resident-channel daemon lifecycle.
use super::Worker;
use crate::{app::App, ws_chat_native};
use multicc_core::{bridge_gateway, js::JsString};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{broadcast, mpsc, oneshot, watch};

mod inbox;
mod routes;
mod transport;

use inbox::Inbox;
pub(crate) use routes::{claim, handle, Control, Route};
use transport::Transport;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum Platform {
    Wechat,
    Feishu,
    Telegram,
    Discord,
    Slack,
}

impl Platform {
    fn name(self) -> &'static str {
        match self {
            Self::Wechat => "wechat",
            Self::Feishu => "feishu",
            Self::Telegram => "telegram",
            Self::Discord => "discord",
            Self::Slack => "slack",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Wechat => "WeChat",
            Self::Feishu => "Feishu",
            Self::Telegram => "Telegram",
            Self::Discord => "Discord",
            Self::Slack => "Slack",
        }
    }

    fn gateway(self) -> String {
        if self == Self::Wechat {
            "__gateway__".into()
        } else {
            format!("__{}_gateway__", self.name())
        }
    }

    fn configured(self, config: &Value) -> bool {
        match self {
            Self::Feishu => {
                !field(config, "appId").is_empty() && !field(config, "appSecret").is_empty()
            }
            Self::Slack => {
                !field(config, "botToken").is_empty() && !field(config, "appToken").is_empty()
            }
            _ => !field(config, "botToken").is_empty(),
        }
    }

    fn limit(self) -> f64 {
        match self {
            Self::Telegram | Self::Slack => 4000.,
            Self::Discord | Self::Wechat => 1800.,
            Self::Feishu => 8000.,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Failure(&'static str);
type Result<T> = std::result::Result<T, Failure>;

fn field<'a>(data: &'a Value, key: &str) -> &'a str {
    data[key].as_str().unwrap_or_default()
}

fn key(parts: &[&str]) -> String {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part.as_bytes());
    }
    format!("{:x}", hash.finalize())
}

#[derive(Clone)]
struct Binding {
    sender: String,
    target: String,
    task: Option<String>,
}

impl Binding {
    fn read(config: &Value) -> Result<Self> {
        let checked = |name| {
            let value = field(config, name).trim();
            (!value.is_empty() && value.len() <= 256).then(|| value.to_owned())
        };
        let sender = checked("allowedSender").ok_or(Failure("allowedSender is required"))?;
        let target =
            checked("allowedConversation").ok_or(Failure("allowedConversation is required"))?;
        let task = checked("taskId");
        Ok(Self {
            sender,
            target,
            task,
        })
    }

    fn permits(&self, event: &Incoming) -> bool {
        self.sender == event.sender && self.target == event.target
    }
}

#[derive(Clone, Deserialize, Serialize)]
struct Incoming {
    id: String,
    sender: String,
    target: String,
    context: String,
    text: String,
}

impl Incoming {
    fn new(id: String, sender: String, target: String, context: &str, text: &str) -> Option<Self> {
        let text = text.trim();
        if text.is_empty() || text.len() > 32 * 1024 {
            return None;
        }
        Some(Self {
            id,
            sender,
            target,
            context: context.into(),
            text: text.into(),
        })
    }

    fn key(&self, platform: Platform) -> String {
        key(&[platform.name(), &self.sender, &self.target, &self.id])
    }
}

struct Live {
    info: Mutex<Info>,
    events: broadcast::Sender<Value>,
}

#[derive(Default)]
struct Info {
    connected: bool,
    running: bool,
    started: Option<String>,
    target: Option<Incoming>,
    log: VecDeque<Value>,
}

impl Default for Live {
    fn default() -> Self {
        Self {
            info: Default::default(),
            events: broadcast::channel(64).0,
        }
    }
}

impl Live {
    fn connected(&self, connected: bool) {
        self.info.lock().unwrap().connected = connected;
    }

    fn note(&self, kind: &str, content: &str) {
        let row = json!({"type":kind,"text":content,"ts":chrono::Utc::now()
            .to_rfc3339_opts(chrono::SecondsFormat::Millis,true)});
        let mut info = self.info.lock().unwrap();
        info.log.push_back(row.clone());
        if info.log.len() > 300 {
            info.log.pop_front();
        }
        let _ = self.events.send(row);
    }
}

struct Manual {
    event: Incoming,
    output: bool,
    result: oneshot::Sender<Result<()>>,
}

fn chunks(platform: Platform, text: &str) -> Vec<JsString> {
    bridge_gateway::chunks(
        &bridge_gateway::strip(&JsString::from_rust_str(text)),
        platform.limit(),
    )
}

async fn write_reply(
    transport: &Transport,
    event: &Incoming,
    text: &str,
    start: usize,
    inbox: Option<&Inbox>,
) -> Result<()> {
    for (index, part) in chunks(transport.platform, text)
        .into_iter()
        .enumerate()
        .skip(start)
    {
        transport
            .send(event, &part.to_string_lossy(), index)
            .await?;
        if let Some(inbox) = inbox {
            inbox.advance(&event.id).await?;
        }
    }
    Ok(())
}

async fn command(app: &Arc<App>, platform: Platform, input: &str) -> Option<String> {
    let word = input.split_whitespace().next()?.to_ascii_lowercase();
    if !word.starts_with('/') {
        return None;
    }
    Some(match word.as_str() {
        "/help" => {
            "📋 可用命令:\n/status — 网关状态\n/reset — 清空对话历史\n/help — 显示此帮助".into()
        }
        "/sessions" if platform == Platform::Wechat => format!("📂 {}", platform.gateway()),
        "/status" => format!("🔗 桥接: 运行中\n🤖 Gateway: {}", platform.title()),
        "/reset" => {
            if ws_chat_native::im_record(app, &platform.gateway(), None, None, "reset")
                .await
                .is_ok()
            {
                "✅ 已清空对话历史".into()
            } else {
                "⚠ 当前无法清空对话历史".into()
            }
        }
        _ => format!("未知命令: {word}，输入 /help 查看帮助"),
    })
}

async fn answer(
    app: &Arc<App>,
    platform: Platform,
    event: &Incoming,
    binding: &Binding,
    stop: &mut watch::Receiver<bool>,
) -> Result<Option<String>> {
    if let Some(reply) = command(app, platform, &event.text).await {
        return Ok(Some(reply));
    }
    let key = format!("im-{}", event.key(platform));
    let (session, client_id) = if let Some(task) = &binding.task {
        let delivered = ws_chat_native::shell_delivery(
            app,
            json!({"op":"task-message","taskId":task,
            "body":{"text":event.text,"clientMsgId":key}}),
        )
        .await
        .map_err(|_| Failure("channel task admission failed"))?;
        let session = delivered["sessionId"]
            .as_str()
            .ok_or(Failure("channel task admission returned no session"))?;
        let receipt = delivered["receiptId"]
            .as_str()
            .ok_or(Failure("channel task admission returned no receipt"))?;
        (session.to_owned(), receipt.to_owned())
    } else {
        let id = platform.gateway();
        match ws_chat_native::im_admit(app, &id, &key, &event.text).await {
            Ok(()) => (id, key),
            Err("session_busy" | "message_not_durable" | "session_work_owner_unavailable") => {
                return Err(Failure("channel gateway is temporarily unavailable"));
            }
            Err(_) => return Ok(Some("⚠ 无法向网关提交本次消息。".into())),
        }
    };
    tokio::select! {
        _ = stop.changed() => Ok(None),
        reply = ws_chat_native::im_wait(app, &session, &client_id) => Ok(Some(reply
            .unwrap_or_else(|| "⚠ 本次回合未生成回复。".into()))),
    }
}

async fn consume(
    app: &Arc<App>,
    transport: &Transport,
    inbox: &Inbox,
    live: &Live,
    mut manual: mpsc::Receiver<Manual>,
    mut stop: watch::Receiver<bool>,
) {
    loop {
        let pending = tokio::select! {
            biased;
            _ = stop.changed() => break,
            Some(request) = manual.recv() => {
                // Dropping a caller before this starts also drops its queued send.
                if request.result.is_closed() { continue; }
                let result = if request.output {
                    tokio::select! {
                        _ = stop.changed() => break,
                        result = write_reply(transport, &request.event, &request.event.text, 0, None) => result,
                    }
                } else {
                    inbox.push(transport.platform, vec![request.event], None).await
                };
                let _ = request.result.send(result);
                continue;
            }
            pending = inbox.next() => pending,
        };
        let result = if let Some(reply) = pending.text() {
            tokio::select! {
                biased;
                _ = stop.changed() => break,
                result = write_reply(transport, &pending.event, reply, pending.sent, Some(inbox)) => result,
            }
        } else {
            live.note("in", "channel message received");
            live.info.lock().unwrap().target = Some(pending.event.clone());
            match answer(
                app,
                transport.platform,
                &pending.event,
                &inbox.binding,
                &mut stop,
            )
            .await
            {
                Ok(Some(reply)) => {
                    if let Err(e) = inbox.reply(&pending.event.id, reply).await {
                        live.note("error", e.0);
                        if pause(&mut stop).await {
                            break;
                        }
                    }
                    continue;
                }
                Ok(None) => break,
                Err(e) => Err(e),
            }
        };
        let result = match result {
            Ok(()) => inbox.finish(transport.platform, &pending.event.id).await,
            Err(error) => Err(error),
        };
        match result {
            Ok(()) => live.note("out", "channel reply sent"),
            Err(error) => {
                live.note("error", error.0);
                if pause(&mut stop).await {
                    break;
                }
            }
        }
    }
}

async fn pause(stop: &mut watch::Receiver<bool>) -> bool {
    tokio::select! {
        _ = stop.changed() => true,
        _ = tokio::time::sleep(Duration::from_secs(2)) => false,
    }
}

fn start(
    app: &Arc<App>,
    transport: Transport,
    inbox: Inbox,
    live: Arc<Live>,
) -> (Worker, mpsc::Sender<Manual>) {
    let (stop, mut stopped) = oneshot::channel();
    let (manual, requests) = mpsc::channel(16);
    let app = app.clone();
    let join = tokio::spawn(async move {
        let (signal, cancel) = watch::channel(false);
        let network = async {
            tokio::select! {
                _ = &mut stopped => { let _ = signal.send(true); }
                _ = transport.run(&inbox, &live) => { let _ = signal.send(true); }
            };
        };
        tokio::join!(
            network,
            consume(&app, &transport, &inbox, &live, requests, cancel)
        );
        inbox.drained_write().await;
        let mut info = live.info.lock().unwrap();
        info.running = false;
        info.connected = false;
        info.target = None;
    });
    (Worker(stop, join), manual)
}

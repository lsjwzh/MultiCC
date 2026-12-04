use super::{field, inbox::Inbox, key, Failure, Incoming, Live, Platform};
use base64::{engine::general_purpose::STANDARD, Engine};
use futures_util::{SinkExt, StreamExt};
use reqwest::{Client, Method, RequestBuilder, Url};
use serde_json::{json, Value};
use std::{net::IpAddr, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
    sync::Mutex,
    time,
};
use tokio_tungstenite::{
    tungstenite::{protocol::WebSocketConfig, Message},
    WebSocketStream,
};

mod feishu;
mod socket;

pub(super) const MAX_BODY: usize = 4 * 1024 * 1024;
const WORK: Duration = Duration::from_secs(15);
const POLL: Duration = Duration::from_secs(50);

#[derive(Clone)]
pub(super) struct Transport {
    pub(super) platform: Platform,
    client: Client,
    base: Url,
    isolated: bool,
    token: String,
    app_token: String,
    app_id: String,
    app_secret: String,
    tenant: Arc<Mutex<String>>,
}

fn loopback(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Ipv4(ip)) => IpAddr::V4(ip).is_loopback(),
        Some(url::Host::Ipv6(ip)) => IpAddr::V6(ip).is_loopback(),
        _ => false,
    }
}

impl Transport {
    pub async fn new(platform: Platform, config: &Value) -> Result<Self, Failure> {
        let host = match platform {
            Platform::Wechat => config["baseUrl"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("https://ilinkai.weixin.qq.com"),
            Platform::Telegram => "https://api.telegram.org",
            Platform::Discord => "https://discord.com",
            Platform::Slack => "https://slack.com",
            Platform::Feishu => match field(config, "domain") {
                "" | "feishu" => "https://open.feishu.cn",
                "lark" => "https://open.larksuite.com",
                domain => domain,
            },
        };
        let override_url = std::env::var(format!(
            "MULTICC_IM_{}_API",
            platform.name().to_ascii_uppercase()
        ))
        .ok();
        let base = Url::parse(override_url.as_deref().unwrap_or(host))
            .map_err(|_| Failure("invalid channel endpoint"))?;
        let isolated = override_url.is_some();
        if (isolated && !loopback(&base))
            || (!matches!(base.scheme(), "http" | "https"))
            || (!loopback(&base) && base.scheme() != "https")
            || !base.username().is_empty()
            || base.password().is_some()
            || base.query().is_some()
            || base.fragment().is_some()
        {
            return Err(Failure("invalid channel endpoint"));
        }
        let direct = isolated || loopback(&base);
        let client = tokio::task::spawn_blocking(move || {
            let builder = Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(WORK);
            let builder = if direct { builder.no_proxy() } else { builder };
            builder
                .build()
                .map_err(|_| Failure("cannot initialize channel client"))
        })
        .await
        .map_err(|_| Failure("channel client builder stopped"))??;
        let token = field(config, "botToken").to_owned();
        if platform == Platform::Telegram
            && !token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_:".contains(&b))
        {
            return Err(Failure("invalid Telegram token format"));
        }
        Ok(Self {
            platform,
            client,
            base,
            isolated,
            token,
            app_id: field(config, "appId").to_owned(),
            app_secret: field(config, "appSecret").to_owned(),
            app_token: field(config, "appToken").to_owned(),
            tenant: Default::default(),
        })
    }

    fn http(&self, method: Method, path: &str) -> Result<RequestBuilder, Failure> {
        let url = Url::parse(&format!(
            "{}/{}",
            self.base.as_str().trim_end_matches('/'),
            path
        ))
        .map_err(|_| Failure("invalid channel request URL"))?;
        Ok(self.client.request(method, url))
    }

    fn telegram(&self, operation: &str) -> Result<RequestBuilder, Failure> {
        self.http(Method::POST, &format!("bot{}/{operation}", self.token))
    }

    fn ilink(&self, operation: &str) -> Result<RequestBuilder, Failure> {
        let mut bytes = [0; 4];
        getrandom::fill(&mut bytes).map_err(|_| Failure("cannot generate iLink UIN"))?;
        Ok(self
            .http(Method::POST, &format!("ilink/bot/{operation}"))?
            .header("AuthorizationType", "ilink_bot_token")
            .header(
                "X-WECHAT-UIN",
                STANDARD.encode(u32::from_be_bytes(bytes).to_string()),
            )
            .bearer_auth(&self.token))
    }

    pub(super) async fn qr(&self, code: Option<&str>) -> Result<Value, Failure> {
        match code {
            Some(code) => {
                Self::request(
                    self.http(Method::GET, "ilink/bot/get_qrcode_status")?
                        .query(&[("qrcode", code)]),
                    Duration::from_secs(40),
                )
                .await
            }
            None => {
                Self::request(
                    self.http(Method::GET, "ilink/bot/get_bot_qrcode")?
                        .query(&[("bot_type", "3")]),
                    WORK,
                )
                .await
            }
        }
    }

    async fn request(request: RequestBuilder, deadline: Duration) -> Result<Value, Failure> {
        time::timeout(deadline, async move {
            let result = request
                .send()
                .await
                .map_err(|_| Failure("channel request failed"))?;
            if !result.status().is_success() {
                return Err(Failure("channel HTTP request rejected"));
            }
            let mut bytes = Vec::new();
            let mut stream = result.bytes_stream();
            while let Some(part) = stream.next().await {
                let part = part.map_err(|_| Failure("channel response interrupted"))?;
                if bytes.len() + part.len() > MAX_BODY {
                    return Err(Failure("channel response too large"));
                }
                bytes.extend_from_slice(&part);
            }
            if bytes.is_empty() {
                return Ok(json!({}));
            }
            serde_json::from_slice(&bytes).map_err(|_| Failure("invalid channel response"))
        })
        .await
        .map_err(|_| Failure("channel request timed out"))?
    }

    fn ok(&self, data: Value) -> Result<Value, Failure> {
        let accepted = match self.platform {
            Platform::Telegram | Platform::Slack => data["ok"] == true,
            Platform::Wechat => ["ret", "errcode"]
                .iter()
                .all(|name| data.get(*name).is_none_or(|code| code.as_i64() == Some(0))),
            Platform::Feishu => data["code"] == 0,
            Platform::Discord => data.get("code").is_none(),
        };
        accepted
            .then_some(data)
            .ok_or(Failure("channel protocol request rejected"))
    }

    pub async fn run(&self, inbox: &Inbox, live: &Live) {
        let mut discord = socket::Discord::default();
        let mut failures = 0;
        loop {
            let start = time::Instant::now();
            let result = match self.platform {
                Platform::Wechat | Platform::Telegram => self.poll(inbox, live).await,
                Platform::Discord => self.discord(inbox, live, &mut discord).await,
                Platform::Slack => self.slack(inbox, live).await,
                Platform::Feishu => self.feishu(inbox, live).await,
            };
            live.connected(false);
            if let Err(error) = result {
                if self.platform == Platform::Discord && error.0 == "Discord resume expired" {
                    discord = socket::Discord::default();
                }
                live.note("error", error.0);
            }
            if start.elapsed() >= Duration::from_secs(30) {
                failures = 0;
            }
            let delay = [1, 2, 5, 10, 30][failures];
            failures = (failures + 1).min(4);
            time::sleep(Duration::from_secs(delay)).await;
        }
    }

    async fn poll(&self, inbox: &Inbox, live: &Live) -> Result<(), Failure> {
        loop {
            let old = inbox.cursor().await;
            let (updates, cursor, events) = if self.platform == Platform::Telegram {
                let offset = old.parse::<i64>().unwrap_or(0);
                let data = self.ok(Self::request(
                    self.telegram("getUpdates")?.json(&json!({
                        "offset":offset,"timeout":35,"limit":100,"allowed_updates":["message"]
                    })),
                    POLL,
                )
                .await?)?;
                let updates = data["result"]
                    .as_array()
                    .ok_or(Failure("invalid Telegram updates"))?;
                let mut next = offset;
                let mut events = Vec::new();
                for update in updates {
                    let Some(seq) = update["update_id"].as_i64().filter(|seq| *seq >= offset)
                    else {
                        continue;
                    };
                    next = next.max(seq.saturating_add(1));
                    if let Some(event) = telegram_event(update) {
                        events.push(event);
                    }
                }
                (updates.len(), next.to_string(), events)
            } else {
                let data = self.ok(Self::request(
                    self.ilink("getupdates")?.json(&json!({
                        "get_updates_buf":old,"base_info":{"channel_version":"1.0.2"}
                    })),
                    POLL,
                )
                .await?)?;
                let msgs = data["msgs"].as_array().map(Vec::as_slice).unwrap_or(&[]);
                let cursor = data["get_updates_buf"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&old)
                    .to_string();
                (
                    msgs.len(),
                    cursor,
                    msgs.iter().filter_map(ilink_event).collect(),
                )
            };
            inbox.push(self.platform, events, Some(cursor)).await?;
            live.connected(true);
            if updates == 0 {
                time::sleep(Duration::from_millis(250)).await;
            }
        }
    }

    pub async fn send(&self, event: &Incoming, text: &str, part: usize) -> Result<(), Failure> {
        let id = key(&[&event.key(self.platform), &part.to_string()]);
        let request = match self.platform {
            Platform::Wechat => self.ilink("sendmessage")?.json(&json!({
                "base_info":{"channel_version":"1.0.2"},
                "msg":{"from_user_id":"","to_user_id":event.target,"client_id":&id[..32],
                "message_type":2,"message_state":2,"context_token":event.context,
                "item_list":[{"type":1,"text_item":{"text":text}}]}
            })),
            Platform::Telegram => self.telegram("sendMessage")?.json(&json!({
                "chat_id":event.target.parse::<i64>().map_err(|_| Failure("invalid Telegram chat"))?,
                "text":text
            })),
            Platform::Discord => {
                if !event.target.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(Failure("invalid Discord channel"));
                }
                self.http(Method::POST, &format!("api/v10/channels/{}/messages", event.target))?
                    .header("Authorization", format!("Bot {}", self.token))
                    .json(&json!({"content":text,"nonce":&id[..24],"enforce_nonce":true,
                        "allowed_mentions":{"parse":[]}}))
            }
            Platform::Slack => self.http(Method::POST, "api/chat.postMessage")?.bearer_auth(&self.token)
                .json(&json!({"channel":event.target,"text":text,"mrkdwn":false,"unfurl_links":false,
                    "unfurl_media":false,"client_msg_id":format!("{}-{}-{}-{}-{}", &id[..8],
                        &id[8..12], &id[12..16], &id[16..20], &id[20..32])})),
            Platform::Feishu => {
                let tenant = self.tenant().await?;
                let request = self.http(Method::POST, "open-apis/im/v1/messages")?
                    .query(&[("receive_id_type", "chat_id")]).bearer_auth(tenant)
                    .json(&json!({"receive_id":event.target,"msg_type":"text",
                        "content":json!({"text":text}).to_string(),"uuid":&id[..32]}));
                let data = Self::request(request, WORK).await?;
                if matches!(data["code"].as_i64(), Some(99991663 | 99991664 | 99991668)) {
                    self.tenant.lock().await.clear();
                }
                self.ok(data)?;
                return Ok(());
            }
        };
        self.ok(Self::request(request, WORK).await?)?;
        Ok(())
    }

    async fn websocket(&self, value: &str) -> Result<Wire, Failure> {
        let url = Url::parse(value).map_err(|_| Failure("invalid channel socket URL"))?;
        if !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
            || (self.isolated && (!loopback(&url) || url.scheme() != "ws"))
            || (!self.isolated && url.scheme() != "wss")
        {
            return Err(Failure("invalid channel socket URL"));
        }
        let host = url
            .host_str()
            .ok_or(Failure("missing channel socket host"))?;
        let port = url
            .port()
            .unwrap_or(if url.scheme() == "wss" { 443 } else { 80 });
        time::timeout(WORK, async {
            let stream = TcpStream::connect((host.trim_matches(&['[', ']'][..]), port))
                .await
                .map_err(|_| Failure("channel socket connect failed"))?;
            let io: Box<dyn SocketIo> = if url.scheme() == "wss" {
                Box::new(
                    crate::ws_tls::connect(stream, host)
                        .await
                        .map_err(Failure)?,
                )
            } else {
                Box::new(stream)
            };
            let config = WebSocketConfig::default()
                .max_message_size(Some(MAX_BODY))
                .max_frame_size(Some(MAX_BODY));
            tokio_tungstenite::client_async_with_config(url.as_str(), io, Some(config))
                .await
                .map(|(socket, _)| socket)
                .map_err(|_| Failure("channel socket handshake failed"))
        })
        .await
        .map_err(|_| Failure("channel socket connect timed out"))?
    }
}

trait SocketIo: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> SocketIo for T {}
type Wire = WebSocketStream<Box<dyn SocketIo>>;

async fn send(socket: &mut Wire, msg: Message) -> Result<(), Failure> {
    time::timeout(WORK, socket.send(msg))
        .await
        .map_err(|_| Failure("channel socket write timed out"))?
        .map_err(|_| Failure("channel socket write failed"))
}

async fn receive(socket: &mut Wire) -> Result<Message, Failure> {
    loop {
        match socket.next().await {
            Some(Ok(Message::Ping(_))) => {
                time::timeout(WORK, socket.flush())
                    .await
                    .map_err(|_| Failure("channel socket pong timed out"))?
                    .map_err(|_| Failure("channel socket pong failed"))?;
            }
            Some(Ok(Message::Pong(_))) => (),
            Some(Ok(Message::Close(Some(frame))))
                if u16::from(frame.code) == 4007 || u16::from(frame.code) == 4009 =>
            {
                return Err(Failure("Discord resume expired"))
            }
            Some(Ok(Message::Close(_))) | None => {
                return Err(Failure("channel socket disconnected"))
            }
            Some(Ok(msg)) => return Ok(msg),
            Some(Err(_)) => return Err(Failure("channel socket read failed")),
        }
    }
}

fn identifier(value: &Value) -> Option<String> {
    if let Some(s) = value.as_str().filter(|s| !s.is_empty() && s.len() <= 256) {
        Some(s.to_owned())
    } else {
        value.as_i64().map(|n| n.to_string())
    }
}

fn telegram_event(update: &Value) -> Option<Incoming> {
    let msg = &update["message"];
    if msg["from"]["is_bot"] != false || msg["sender_chat"].is_object() {
        return None;
    }
    Incoming::new(
        identifier(&update["update_id"])?,
        identifier(&msg["from"]["id"])?,
        identifier(&msg["chat"]["id"])?,
        "",
        msg["text"].as_str()?,
    )
}

fn ilink_event(msg: &Value) -> Option<Incoming> {
    if msg["message_type"] != 1 {
        return None;
    }
    let user = identifier(&msg["from_user_id"])?;
    let context = msg["context_token"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 4096)?;
    let text = msg["item_list"].as_array()?.iter().find_map(|item| {
        (item["type"] == 1)
            .then(|| item["text_item"]["text"].as_str())
            .flatten()
    })?;
    let id = identifier(&msg["message_id"])
        .or_else(|| identifier(&msg["seq"]))
        .or_else(|| identifier(&msg["client_id"]))
        .unwrap_or_else(|| key(&[&user, context, text, &msg["create_time_ms"].to_string()]));
    Incoming::new(id, user.clone(), user, context, text)
}

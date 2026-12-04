use super::*;

#[derive(Default)]
pub(super) struct Discord {
    session: Option<String>,
    resume_url: Option<String>,
    sequence: Option<u64>,
}

async fn send_json(socket: &mut Wire, value: Value) -> Result<(), Failure> {
    send(socket, Message::Text(value.to_string().into())).await
}

async fn receive_json(socket: &mut Wire) -> Result<Value, Failure> {
    let message = receive(socket).await?;
    let Message::Text(text) = message else {
        return Err(Failure("unexpected channel socket frame"));
    };
    serde_json::from_str(text.as_str()).map_err(|_| Failure("invalid channel socket frame"))
}

fn discord_event(data: &Value) -> Option<Incoming> {
    if data["author"]["bot"] == true || !data["webhook_id"].is_null() {
        return None;
    }
    Incoming::new(
        identifier(&data["id"])?,
        identifier(&data["author"]["id"])?,
        identifier(&data["channel_id"])?,
        "",
        data["content"].as_str()?,
    )
}

fn slack_event(payload: &Value) -> Option<Incoming> {
    let data = &payload["event"];
    if data["type"] != "message" || !data["subtype"].is_null() || !data["bot_id"].is_null() {
        return None;
    }
    Incoming::new(
        identifier(&payload["event_id"])?,
        identifier(&data["user"])?,
        identifier(&data["channel"])?,
        "",
        data["text"].as_str()?,
    )
}

impl Transport {
    pub(super) async fn discord(
        &self,
        inbox: &Inbox,
        live: &Live,
        resume: &mut Discord,
    ) -> Result<(), Failure> {
        let gateway = match resume.resume_url.clone() {
            Some(url) => url,
            None => {
                let data = self.ok(Self::request(
                    self.http(Method::GET, "api/v10/gateway/bot")?
                        .header("Authorization", format!("Bot {}", self.token)),
                    WORK,
                )
                .await?)?;
                data["url"]
                    .as_str()
                    .ok_or(Failure("missing Discord gateway URL"))?
                    .to_owned()
            }
        };
        let mut gateway =
            Url::parse(&gateway).map_err(|_| Failure("invalid Discord gateway URL"))?;
        gateway
            .query_pairs_mut()
            .append_pair("v", "10")
            .append_pair("encoding", "json");
        let mut socket = self.websocket(gateway.as_str()).await?;
        let hello = time::timeout(WORK, receive_json(&mut socket))
            .await
            .map_err(|_| Failure("Discord hello timed out"))??;
        let duration = hello["d"]["heartbeat_interval"]
            .as_u64()
            .filter(|ms| (100..=120_000).contains(ms) && hello["op"] == 10)
            .ok_or(Failure("invalid Discord hello"))?;
        let duration = Duration::from_millis(duration);
        let login = match (&resume.session, resume.sequence) {
            (Some(session), Some(sequence)) => json!({"op":6,"d":{
                "token":self.token,"session_id":session,"seq":sequence}}),
            _ => json!({"op":2,"d":{"token":self.token,"intents":(1<<9)|(1<<12)|(1<<15),
                "properties":{"os":std::env::consts::OS,"browser":"MultiCC","device":"MultiCC"}}}),
        };
        send_json(&mut socket, login).await?;
        let mut tick = time::interval(duration);
        tick.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
        tick.tick().await;
        let mut awaiting_ack = false;
        loop {
            let packet = tokio::select! {
                _ = tick.tick() => {
                    if awaiting_ack {
                        return Err(Failure("Discord heartbeat timed out"));
                    }
                    send_json(&mut socket, json!({"op":1,"d":resume.sequence})).await?;
                    awaiting_ack = true;
                    continue;
                }
                msg = receive_json(&mut socket) => msg?,
            };
            match packet["op"].as_u64() {
                Some(0) => {
                    match packet["t"].as_str() {
                        Some("READY") => {
                            resume.session = identifier(&packet["d"]["session_id"]);
                            resume.resume_url = packet["d"]["resume_gateway_url"]
                                .as_str()
                                .map(str::to_owned);
                            live.connected(true);
                        }
                        Some("RESUMED") => live.connected(true),
                        Some("MESSAGE_CREATE") if resume.session.is_some() => {
                            if let Some(event) = discord_event(&packet["d"]) {
                                inbox.push(self.platform, vec![event], None).await?;
                            }
                        }
                        _ => (),
                    }
                    if let Some(seq) = packet["s"].as_u64() {
                        resume.sequence = Some(resume.sequence.map_or(seq, |old| old.max(seq)));
                    }
                }
                Some(1) => {
                    send_json(&mut socket, json!({"op":1,"d":resume.sequence})).await?;
                    awaiting_ack = true;
                }
                Some(7) => return Err(Failure("Discord requested reconnect")),
                Some(9) => {
                    if packet["d"] != true {
                        *resume = Discord::default();
                    }
                    return Err(Failure("Discord session invalidated"));
                }
                Some(11) => awaiting_ack = false,
                _ => (),
            }
        }
    }

    pub(super) async fn slack(&self, inbox: &Inbox, live: &Live) -> Result<(), Failure> {
        let data = self.ok(Self::request(
            self.http(Method::POST, "api/apps.connections.open")?
                .bearer_auth(&self.app_token)
                .header("Content-Type", "application/x-www-form-urlencoded"),
            WORK,
        )
        .await?)?;
        let url = data["url"]
            .as_str()
            .ok_or(Failure("missing Slack socket URL"))?;
        let mut socket = self.websocket(url).await?;
        loop {
            let packet = time::timeout(Duration::from_secs(90), receive_json(&mut socket))
                .await
                .map_err(|_| Failure("Slack socket idle timeout"))??;
            match packet["type"].as_str() {
                Some("hello") => live.connected(true),
                Some("disconnect") => return Err(Failure("Slack requested reconnect")),
                Some("events_api") => {
                    let id = identifier(&packet["envelope_id"])
                        .ok_or(Failure("missing Slack envelope ID"))?;
                    if let Some(event) = slack_event(&packet["payload"]) {
                        inbox.push(self.platform, vec![event], None).await?;
                    }
                    send_json(&mut socket, json!({"envelope_id":id})).await?;
                }
                _ => {
                    if let Some(id) = identifier(&packet["envelope_id"]) {
                        send_json(&mut socket, json!({"envelope_id":id})).await?;
                    }
                }
            }
        }
    }
}

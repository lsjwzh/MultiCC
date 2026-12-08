//! Feishu/Lark's pbbp2.Frame wire envelope. Unknown fields are skipped.
use super::*;
use std::collections::BTreeMap;

#[derive(Default)]
struct Packet {
    seq: u64,
    log: u64,
    service: u64,
    method: u64,
    headers: Vec<(String, String)>,
    encoding: Vec<u8>,
    payload_type: Vec<u8>,
    payload: Vec<u8>,
    log_new: Vec<u8>,
}

fn invalid() -> Failure {
    Failure("invalid Feishu packet")
}

fn varint(input: &mut &[u8]) -> Result<u64, Failure> {
    let mut result = 0;
    for shift in (0..64).step_by(7) {
        let (&byte, rest) = input.split_first().ok_or_else(invalid)?;
        *input = rest;
        if shift == 63 && byte > 1 {
            return Err(invalid());
        }
        result |= u64::from(byte & 127) << shift;
        if byte < 128 {
            return Ok(result);
        }
    }
    Err(invalid())
}

fn take<'a>(input: &mut &'a [u8], count: usize) -> Result<&'a [u8], Failure> {
    if count > input.len() {
        return Err(invalid());
    }
    let (value, rest) = input.split_at(count);
    *input = rest;
    Ok(value)
}

enum Field<'a> {
    Number(u64),
    Bytes(&'a [u8]),
    Other,
}

fn field_value<'a>(input: &mut &'a [u8]) -> Result<(u64, Field<'a>), Failure> {
    let tag = varint(input)?;
    let item = match tag & 7 {
        0 => Field::Number(varint(input)?),
        1 => {
            take(input, 8)?;
            Field::Other
        }
        2 => {
            let len = usize::try_from(varint(input)?).map_err(|_| invalid())?;
            Field::Bytes(take(input, len)?)
        }
        5 => {
            take(input, 4)?;
            Field::Other
        }
        _ => return Err(invalid()),
    };
    Ok((tag >> 3, item))
}

fn header(mut input: &[u8]) -> Result<(String, String), Failure> {
    let mut pair = (String::new(), String::new());
    while !input.is_empty() {
        match field_value(&mut input)? {
            (1, Field::Bytes(bytes)) => pair.0 = String::from_utf8_lossy(bytes).into_owned(),
            (2, Field::Bytes(bytes)) => pair.1 = String::from_utf8_lossy(bytes).into_owned(),
            _ => (),
        }
    }
    Ok(pair)
}

fn put_varint(output: &mut Vec<u8>, mut n: u64) {
    while n >= 128 {
        output.push((n as u8 & 127) | 128);
        n >>= 7;
    }
    output.push(n as u8);
}

fn put_bytes(output: &mut Vec<u8>, tag: u64, bytes: &[u8]) {
    put_varint(output, (tag << 3) | 2);
    put_varint(output, bytes.len() as u64);
    output.extend_from_slice(bytes);
}

impl Packet {
    fn parse(mut input: &[u8]) -> Result<Self, Failure> {
        let mut out = Self::default();
        while !input.is_empty() {
            match field_value(&mut input)? {
                (1, Field::Number(n)) => out.seq = n,
                (2, Field::Number(n)) => out.log = n,
                (3, Field::Number(n)) => out.service = n,
                (4, Field::Number(n)) => out.method = n,
                (5, Field::Bytes(bytes)) if out.headers.len() < 64 => {
                    out.headers.push(header(bytes)?)
                }
                (6, Field::Bytes(bytes)) => out.encoding = bytes.to_vec(),
                (7, Field::Bytes(bytes)) => out.payload_type = bytes.to_vec(),
                (8, Field::Bytes(bytes)) => out.payload = bytes.to_vec(),
                (9, Field::Bytes(bytes)) => out.log_new = bytes.to_vec(),
                _ => (),
            }
        }
        Ok(out)
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    fn wire(&self) -> Message {
        let mut out = Vec::new();
        for (tag, number) in [
            (1, self.seq),
            (2, self.log),
            (3, self.service),
            (4, self.method),
        ] {
            put_varint(&mut out, tag << 3);
            put_varint(&mut out, number);
        }
        for (name, value) in &self.headers {
            let mut header = Vec::new();
            put_bytes(&mut header, 1, name.as_bytes());
            put_bytes(&mut header, 2, value.as_bytes());
            put_bytes(&mut out, 5, &header);
        }
        if !self.encoding.is_empty() {
            put_bytes(&mut out, 6, &self.encoding);
        }
        if !self.payload_type.is_empty() {
            put_bytes(&mut out, 7, &self.payload_type);
        }
        if !self.payload.is_empty() {
            put_bytes(&mut out, 8, &self.payload);
        }
        if !self.log_new.is_empty() {
            put_bytes(&mut out, 9, &self.log_new);
        }
        Message::Binary(out.into())
    }
}

type Fragments = BTreeMap<String, Vec<Option<Vec<u8>>>>;

fn fragments(packet: &mut Packet, waiting: &mut Fragments) -> Result<bool, Failure> {
    let sum = packet
        .header("sum")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(1);
    if sum == 1 {
        return Ok(true);
    }
    let index = packet
        .header("seq")
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|index| *index < sum)
        .ok_or_else(invalid)?;
    let id = packet
        .header("message_id")
        .filter(|id| !id.is_empty() && id.len() <= 256)
        .ok_or_else(invalid)?
        .to_owned();
    if sum > 32 || (!waiting.contains_key(&id) && waiting.len() >= 8) {
        return Err(Failure("Feishu fragment limit exceeded"));
    }
    let parts = waiting.entry(id.clone()).or_insert_with(|| vec![None; sum]);
    if sum != parts.len() {
        return Err(invalid());
    }
    parts[index] = Some(std::mem::take(&mut packet.payload));
    if waiting
        .values()
        .flatten()
        .flatten()
        .map(Vec::len)
        .sum::<usize>()
        > MAX_BODY
    {
        return Err(Failure("Feishu event too large"));
    }
    if waiting[&id].iter().all(Option::is_some) {
        packet.payload = waiting
            .remove(&id)
            .unwrap()
            .into_iter()
            .flatten()
            .flatten()
            .collect();
        Ok(true)
    } else {
        Ok(false)
    }
}

fn extract_post_text(body: &Value) -> Option<String> {
    // Feishu `post` payloads arrive either wrapped by locale (`zh_cn` / `en_us`
    // / any locale key containing a `content` paragraph matrix) or directly as
    // `{ title?, content: [[...]] }` in event callbacks.
    let locale = body
        .get("zh_cn")
        .filter(|v| v.is_object())
        .or_else(|| body.get("en_us").filter(|v| v.is_object()))
        .or_else(|| {
            if body.get("content").is_some_and(Value::is_array) {
                Some(body)
            } else {
                body.as_object().and_then(|map| {
                    map.values()
                        .find(|v| v.get("content").is_some_and(Value::is_array))
                })
            }
        })?;

    let mut lines: Vec<String> = Vec::new();
    if let Some(title) = locale
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        lines.push(title.to_owned());
    }
    if let Some(paragraphs) = locale.get("content").and_then(Value::as_array) {
        for paragraph in paragraphs {
            let Some(segments) = paragraph.as_array() else {
                continue;
            };
            let mut line = String::new();
            for seg in segments {
                let tag = seg.get("tag").and_then(Value::as_str).unwrap_or("");
                if let Some(text) = seg.get("text").and_then(Value::as_str) {
                    line.push_str(text);
                } else if tag == "at" {
                    if let Some(name) = seg
                        .get("user_name")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        line.push('@');
                        line.push_str(name);
                    }
                }
            }
            lines.push(line);
        }
    }
    let text = lines.join("\n").trim().to_owned();
    (!text.is_empty()).then_some(text)
}

fn extract_message_text(msg_type: &str, content_raw: &str) -> Option<String> {
    let body: Value = serde_json::from_str(content_raw).ok()?;
    match msg_type {
        "text" => {
            let text = body["text"].as_str()?;
            (!text.trim().is_empty()).then(|| text.to_owned())
        }
        "post" => extract_post_text(&body),
        _ => None,
    }
}

fn message(data: &Value) -> Option<Incoming> {
    if data["header"]["event_type"] != "im.message.receive_v1"
        || data["event"]["sender"]["sender_type"] != "user"
    {
        return None;
    }
    let event = &data["event"];
    let msg = &event["message"];
    let msg_type = msg["message_type"].as_str()?;
    let text = extract_message_text(msg_type, msg["content"].as_str()?)?;
    Incoming::new(
        identifier(&msg["message_id"])?,
        identifier(&event["sender"]["sender_id"]["open_id"])?,
        identifier(&msg["chat_id"])?,
        "",
        &text,
    )
}

impl Transport {
    pub(super) async fn tenant(&self) -> Result<String, Failure> {
        let mut token = self.tenant.lock().await;
        if token.is_empty() {
            let data = self.ok(Self::request(
                self.http(
                    Method::POST,
                    "open-apis/auth/v3/tenant_access_token/internal",
                )?
                .json(&json!({"app_id":self.app_id,"app_secret":self.app_secret})),
                WORK,
            )
            .await?)?;
            *token = identifier(&data["tenant_access_token"])
                .ok_or(Failure("missing Feishu tenant token"))?;
        }
        Ok(token.clone())
    }

    pub(super) async fn feishu(&self, inbox: &Inbox, live: &Live) -> Result<(), Failure> {
        let data = self.ok(Self::request(
            self.http(Method::POST, "callback/ws/endpoint")?
                .json(&json!({"AppID":self.app_id,"AppSecret":self.app_secret})),
            WORK,
        )
        .await?)?;
        let endpoint = data["data"]["URL"]
            .as_str()
            .ok_or(Failure("missing Feishu socket URL"))?;
        let address = Url::parse(endpoint).map_err(|_| Failure("invalid Feishu socket URL"))?;
        let service = address
            .query_pairs()
            .find(|(name, _)| name == "service_id")
            .and_then(|(_, number)| number.parse::<u64>().ok())
            .ok_or(Failure("missing Feishu service ID"))?;
        let interval = data["data"]["ClientConfig"]["PingInterval"]
            .as_u64()
            .unwrap_or(120)
            .clamp(1, 180);
        let mut socket = self.websocket(endpoint).await?;
        let mut ticks = time::interval(Duration::from_secs(interval));
        ticks.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
        let mut waiting = Fragments::new();
        let mut awaiting_pong = false;
        loop {
            let msg = tokio::select! {
                _ = ticks.tick() => {
                    if awaiting_pong {
                        return Err(Failure("Feishu heartbeat timed out"));
                    }
                    let ping = Packet { service, headers: vec![("type".into(), "ping".into())], ..Default::default() };
                    send(&mut socket, ping.wire()).await?;
                    awaiting_pong = true;
                    continue;
                }
                frame = receive(&mut socket) => frame?,
            };
            let Message::Binary(bytes) = msg else {
                return Err(invalid());
            };
            let mut packet = Packet::parse(&bytes)?;
            match (packet.method, packet.header("type")) {
                (0, Some("pong")) => {
                    awaiting_pong = false;
                    live.connected(true);
                }
                (1, Some("event")) => {
                    if !fragments(&mut packet, &mut waiting)? {
                        continue;
                    }
                    let started = time::Instant::now();
                    let data: Value =
                        serde_json::from_slice(&packet.payload).map_err(|_| invalid())?;
                    if let Some(event) = message(&data) {
                        inbox.push(self.platform, vec![event], None).await?;
                    }
                    packet.encoding.clear();
                    packet.payload = br#"{"code":200}"#.to_vec();
                    packet
                        .headers
                        .push(("biz_rt".into(), started.elapsed().as_millis().to_string()));
                    send(&mut socket, packet.wire()).await?;
                }
                _ => (),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event_payload(msg_type: &str, content: Value) -> Value {
        json!({
            "header": { "event_type": "im.message.receive_v1" },
            "event": {
                "sender": {
                    "sender_type": "user",
                    "sender_id": { "open_id": "ou_123" }
                },
                "message": {
                    "message_id": "om_456",
                    "chat_id": "oc_789",
                    "message_type": msg_type,
                    "content": content.to_string()
                }
            }
        })
    }

    #[test]
    fn extracts_plain_text_and_localized_or_direct_post_rich_text() {
        let plain = message(&event_payload("text", json!({ "text": "hello" })))
            .expect("plain text must be extracted");
        assert_eq!(plain.text, "hello");

        let post_zh = message(&event_payload(
            "post",
            json!({
                "zh_cn": {
                    "title": "标题",
                    "content": [
                        [
                            { "tag": "text", "text": "hello " },
                            { "tag": "a", "text": "world", "href": "https://example.com" }
                        ],
                        [
                            { "tag": "at", "user_id": "ou_1", "user_name": "Alice" },
                            { "tag": "text", "text": " 第二行" }
                        ]
                    ]
                }
            }),
        ))
        .expect("zh_cn post must be extracted");
        assert_eq!(post_zh.text, "标题\nhello world\n@Alice 第二行");

        let post_en = message(&event_payload(
            "post",
            json!({
                "en_us": {
                    "content": [[{ "tag": "text", "text": "hello" }]]
                }
            }),
        ))
        .expect("en_us post must be extracted");
        assert_eq!(post_en.text, "hello");

        let post_direct = message(&event_payload(
            "post",
            json!({
                "title": "Direct",
                "content": [[{ "tag": "text", "text": "body" }]]
            }),
        ))
        .expect("unwrapped post payload must be extracted");
        assert_eq!(post_direct.text, "Direct\nbody");

        assert!(message(&event_payload(
            "post",
            json!({ "zh_cn": { "content": [] } })
        ))
        .is_none());
        assert!(message(&event_payload("image", json!({ "image_key": "img_1" }))).is_none());
    }
}

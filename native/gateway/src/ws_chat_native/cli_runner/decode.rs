//! Stream decoders for all non-Claude/Codex native chat CLIs.
//! Translates each CLI's stdout JSONL protocol into the shared `codex::Event`
//! and `chat_turn_host::Outcome` frames consumed by `ws_chat_native`.
use super::super::codex::Event;
use multicc_core::{
    agy_stream::AgyStreamDecoder, api_error_policy, chat_turn_host::Outcome, js::JsValue,
    zcode_app_server::is_zcode_session_id,
};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Protocol {
    Agy,
    Acp,
    Zcode,
    Qoder,
    Codebuddy,
    Kimi,
    Dsh,
    CommandCode,
    Pi,
}

impl Protocol {
    pub(super) fn of(cli: &str) -> Option<Self> {
        match multicc_core::cli_capability::name_of(cli).as_str() {
            "agy" => Some(Self::Agy),
            "opencode" | "grok" => Some(Self::Acp),
            "zcode" => Some(Self::Zcode),
            "qoder" => Some(Self::Qoder),
            "codebuddy" => Some(Self::Codebuddy),
            "kimi" => Some(Self::Kimi),
            "dsh" => Some(Self::Dsh),
            "commandcode" => Some(Self::CommandCode),
            "pi" => Some(Self::Pi),
            _ => None,
        }
    }
}

pub(super) struct Decoded {
    pub events: Vec<Event>,
    pub outcome: Option<Outcome>,
}

impl Decoded {
    fn events(events: Vec<Event>) -> Self {
        Self {
            events,
            outcome: None,
        }
    }

    fn terminal(events: Vec<Event>, outcome: Outcome) -> Self {
        Self {
            events,
            outcome: Some(outcome),
        }
    }

    fn from_result(res: Result<Vec<Event>, Outcome>) -> Self {
        match res {
            Ok(events) => Self::events(events),
            Err(outcome) => Self::terminal(Vec::new(), outcome),
        }
    }
}

pub(super) struct Decoder {
    protocol: Protocol,
    cli: String,
    agy: AgyStreamDecoder,
    acp_thoughts: HashMap<String, (String, String)>,
    acp_tools: HashMap<String, Value>,
    started_tools: HashSet<String>,
    seen_session_id: Option<String>,
    usage: Value,
    cost: Option<f64>,
    saw_output: bool,
    sequence: u64,
    last_error: Option<String>,
    /// CodeBuddy emits upstream API failures (e.g. 429 quota exhausted, 502 TLS
    /// failure) as a plain `type: "assistant"` text frame right before the
    /// terminal `type: "result"` (`is_error: true`) frame without setting
    /// `isApiErrorMessage`. Hold a single pre-output synthetic-error candidate
    /// until the next frame proves whether it is real output or an error echo.
    pending_codebuddy_assistant: Option<Value>,
}

impl Decoder {
    pub(super) fn new(cli: &str, protocol: Protocol) -> Self {
        Self {
            protocol,
            cli: cli.to_owned(),
            agy: AgyStreamDecoder::new(),
            acp_thoughts: HashMap::new(),
            acp_tools: HashMap::new(),
            started_tools: HashSet::new(),
            seen_session_id: None,
            usage: json!({}),
            cost: None,
            saw_output: false,
            sequence: 0,
            last_error: None,
            pending_codebuddy_assistant: None,
        }
    }

    pub(super) fn seen_session_id(&self) -> Option<&str> {
        self.seen_session_id.as_deref()
    }

    pub(super) fn has_last_error(&self) -> bool {
        self.last_error.is_some()
    }

    pub(super) fn decode_frame(&mut self, frame: Value) -> Decoded {
        match self.protocol {
            Protocol::Agy => Decoded::from_result(self.decode_agy(frame)),
            Protocol::Acp => Decoded::from_result(self.decode_acp(frame)),
            Protocol::Zcode => Decoded::from_result(self.decode_zcode(frame)),
            Protocol::Qoder | Protocol::Codebuddy => self.decode_result_stream(frame),
            Protocol::Kimi => Decoded::from_result(self.decode_kimi(frame)),
            Protocol::Dsh => Decoded::from_result(self.decode_dsh(frame)),
            Protocol::CommandCode => Decoded::from_result(self.decode_command_code(frame)),
            Protocol::Pi => Decoded::from_result(self.decode_pi(frame)),
        }
    }

    pub(super) fn finish_on_eof(
        &mut self,
        exit_code: Option<i32>,
        diagnostic: &str,
    ) -> (Vec<Event>, Outcome) {
        if let Some(error) = self.last_error.take() {
            self.pending_codebuddy_assistant = None;
            return (Vec::new(), Outcome::Failed(error));
        }
        let trimmed = diagnostic.trim();
        if let Some(pending) = self.pending_codebuddy_assistant.take() {
            if exit_code == Some(0) && trimmed.is_empty() {
                self.saw_output = true;
                return (
                    vec![Event::Frame(pending)],
                    completion_outcome(self.usage.take(), self.cost.take()),
                );
            }
            if let Some(mut msg) = assistant_text_only(&pending) {
                if !trimmed.is_empty() && !msg.contains(trimmed) {
                    msg.push('\n');
                    msg.push_str(trimmed);
                }
                return (Vec::new(), Outcome::Failed(msg));
            }
        }
        if exit_code == Some(0) && self.saw_output {
            return (
                Vec::new(),
                completion_outcome(self.usage.take(), self.cost.take()),
            );
        }
        let mut msg = match exit_code {
            Some(code) => format!(
                "{} exited with code {code} before completing the turn",
                self.cli
            ),
            None => format!("{} exited before completing the turn", self.cli),
        };
        if !trimmed.is_empty() {
            msg.push('\n');
            msg.push_str(trimmed);
        }
        (Vec::new(), Outcome::Failed(msg))
    }

    fn emit_session_id(&mut self, id: &str, out: &mut Vec<Event>) {
        let trimmed = id.trim();
        if trimmed.is_empty() {
            return;
        }
        if self.seen_session_id.as_deref() != Some(trimmed) {
            self.seen_session_id = Some(trimmed.to_owned());
            out.push(Event::Thread(trimmed.to_owned()));
        }
    }

    fn translate_adapter_events(&mut self, items: Vec<Value>) -> Result<Vec<Event>, Outcome> {
        let mut out = Vec::new();
        for item in items {
            let kind = item["type"].as_str().unwrap_or("");
            match kind {
                "session_started" => {
                    if let Some(id) = item["sessionId"].as_str() {
                        self.emit_session_id(id, &mut out);
                    }
                }
                "assistant_text" => {
                    let text = item["text"].as_str().unwrap_or("");
                    if !text.is_empty() {
                        self.saw_output = true;
                        let frame = if item["delta"] == true {
                            text_delta_frame(text)
                        } else {
                            text_frame(text)
                        };
                        out.push(Event::Frame(frame));
                    }
                }
                "thinking" => {
                    let text = item["text"].as_str().unwrap_or("");
                    if !text.is_empty() {
                        let id = item["id"].as_str().map(Value::from).unwrap_or(Value::Null);
                        out.push(Event::Frame(json!({
                            "type": "reasoning",
                            "id": id,
                            "text": text,
                            "snapshot": true,
                        })));
                    }
                }
                "tool_start" => {
                    self.saw_output = true;
                    let id = tool_id(&item["id"], &mut self.sequence);
                    let name = item["name"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .unwrap_or("tool");
                    let input = if item["input"].is_object() {
                        item["input"].clone()
                    } else {
                        json!({})
                    };
                    self.started_tools.insert(id.clone());
                    out.push(Event::Frame(tool_use_frame(&id, name, input)));
                }
                "tool_result" => {
                    self.saw_output = true;
                    let id = tool_id(&item["id"], &mut self.sequence);
                    let content = value_to_text(&item["content"]);
                    let is_error = item["isError"] == true;
                    out.push(Event::Frame(tool_result_frame(&id, content, is_error)));
                }
                "tool_update" => {
                    self.saw_output = true;
                    let id = tool_id(&item["id"], &mut self.sequence);
                    let name = item["name"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .unwrap_or("tool");
                    let input = if item["input"].is_object() {
                        item["input"].clone()
                    } else {
                        json!({})
                    };
                    let completed = item["completed"] == true;
                    if !completed {
                        self.started_tools.insert(id.clone());
                        out.push(Event::Frame(tool_use_frame(&id, name, input)));
                    } else {
                        if self.started_tools.insert(id.clone()) {
                            out.push(Event::Frame(tool_use_frame(&id, name, input)));
                        }
                        let content = value_to_text(&item["content"]);
                        let is_error = item["isError"] == true;
                        out.push(Event::Frame(tool_result_frame(&id, content, is_error)));
                    }
                }
                "complete" => {
                    if item["usage"].is_object() {
                        self.usage = item["usage"].clone();
                    }
                    if let Some(cost) = item["cost"].as_f64() {
                        self.cost = Some(cost);
                    }
                    return Err(completion_outcome(self.usage.take(), self.cost.take()));
                }
                "error" => {
                    let message = item["message"]
                        .as_str()
                        .or_else(|| item["error"]["message"].as_str())
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or("CLI turn failed")
                        .to_owned();
                    self.last_error = Some(message.clone());
                    return Err(Outcome::Failed(message));
                }
                _ => {}
            }
        }
        Ok(out)
    }

    fn decode_agy(&mut self, frame: Value) -> Result<Vec<Event>, Outcome> {
        let items = self.agy.decode(&frame);
        self.translate_adapter_events(items)
    }

    fn decode_acp(&mut self, frame: Value) -> Result<Vec<Event>, Outcome> {
        let method = frame["method"].as_str().unwrap_or("");
        let params = &frame["params"];
        let mut items = Vec::new();
        match method {
            "multicc/session" => {
                if let Some(sid) = params["sessionId"].as_str().filter(|s| !s.is_empty()) {
                    items.push(json!({"type": "session_started", "sessionId": sid}));
                }
            }
            "session/update" => {
                let sid = params["sessionId"].as_str().unwrap_or("default");
                let update = &params["update"];
                let kind = update["sessionUpdate"].as_str().unwrap_or("");
                match kind {
                    "agent_message_chunk" => {
                        let text = acp_content_text(&update["content"]);
                        if !text.is_empty() {
                            items.push(
                                json!({"type": "assistant_text", "text": text, "delta": true}),
                            );
                        }
                    }
                    "agent_thought_chunk" => {
                        let chunk = acp_content_text(&update["content"]);
                        if !chunk.is_empty() {
                            let key = format!(
                                "{sid}:{}",
                                update["messageId"].as_str().unwrap_or("thought")
                            );
                            let entry = self.acp_thoughts.entry(key).or_insert_with(|| {
                                self.sequence += 1;
                                (format!("acp_think_{}", self.sequence), String::new())
                            });
                            entry.1.push_str(&chunk);
                            items.push(json!({
                                "type": "thinking",
                                "id": entry.0,
                                "text": entry.1,
                                "snapshot": true,
                                "delta": true,
                                "completed": false,
                            }));
                        }
                    }
                    "tool_call" => {
                        let id = update["toolCallId"].as_str().unwrap_or("").to_owned();
                        let name = acp_tool_name(update);
                        let input = if update["rawInput"].is_object() {
                            update["rawInput"].clone()
                        } else {
                            json!({})
                        };
                        let done =
                            matches!(update["status"].as_str(), Some("completed" | "failed"));
                        let key = format!("{sid}:{id}");
                        let content = acp_tool_output(update);
                        if !done {
                            self.acp_tools
                                .insert(key, json!({"name": name, "input": input}));
                        }
                        items.push(json!({
                            "type": "tool_update",
                            "id": id,
                            "name": name,
                            "input": input,
                            "completed": done,
                            "content": content,
                            "isError": update["status"] == "failed",
                        }));
                    }
                    "tool_call_update" => {
                        let id = update["toolCallId"].as_str().unwrap_or("").to_owned();
                        let key = format!("{sid}:{id}");
                        let prev = self
                            .acp_tools
                            .get(&key)
                            .cloned()
                            .unwrap_or_else(|| json!({}));
                        let name = update["kind"]
                            .as_str()
                            .filter(|s| !s.is_empty() && *s != "other")
                            .or_else(|| update["title"].as_str().filter(|s| !s.is_empty()))
                            .or_else(|| prev["name"].as_str())
                            .unwrap_or("tool")
                            .to_owned();
                        let input = if update["rawInput"].is_object() {
                            update["rawInput"].clone()
                        } else if prev["input"].is_object() {
                            prev["input"].clone()
                        } else {
                            json!({})
                        };
                        let done =
                            matches!(update["status"].as_str(), Some("completed" | "failed"));
                        if done {
                            self.acp_tools.remove(&key);
                        } else {
                            self.acp_tools
                                .insert(key, json!({"name": name, "input": input}));
                        }
                        items.push(json!({
                            "type": "tool_update",
                            "id": id,
                            "name": name,
                            "input": input,
                            "completed": done,
                            "content": acp_tool_output(update),
                            "isError": update["status"] == "failed",
                        }));
                    }
                    "usage_update" => {
                        if let Some(usage) = normalize_acp_usage(update) {
                            self.usage = usage;
                        }
                    }
                    _ => {}
                }
            }
            "multicc/turn_end" => {
                if let Some(usage) = normalize_acp_usage(params) {
                    self.usage = usage;
                }
                if let Some(cost) = params["cost"].as_f64() {
                    self.cost = Some(cost);
                }
                let stop = params["stopReason"].as_str().unwrap_or("end_turn");
                if stop == "cancelled" {
                    return Err(Outcome::Cancelled);
                }
                items.push(json!({"type": "complete", "usage": self.usage, "cost": self.cost}));
            }
            "multicc/error" => {
                let message = params["message"]
                    .as_str()
                    .or_else(|| params["rpcError"]["message"].as_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("ACP turn failed");
                items.push(json!({"type": "error", "message": message}));
            }
            _ => {}
        }
        self.translate_adapter_events(items)
    }

    fn decode_zcode(&mut self, frame: Value) -> Result<Vec<Event>, Outcome> {
        let mut items = Vec::new();
        let kind = frame["type"].as_str().unwrap_or("");
        if kind != "error" {
            if let Some(sid) = frame["sessionID"]
                .as_str()
                .filter(|s| is_zcode_session_id(s))
            {
                items.push(json!({"type": "session_started", "sessionId": sid}));
            }
        }
        let part = frame.get("part").and_then(Value::as_object);
        match kind {
            "step_start" => items.push(json!({"type": "status", "status": "thinking"})),
            "text" => {
                if let Some(text) = part.and_then(|p| p.get("text")).and_then(Value::as_str) {
                    if !text.is_empty() {
                        items.push(json!({"type": "assistant_text", "text": text, "delta": true}));
                    }
                }
            }
            "reasoning" => {
                if let Some(text) = part.and_then(|p| p.get("text")).and_then(Value::as_str) {
                    if !text.is_empty() {
                        let id = part
                            .and_then(|p| p.get("id").or_else(|| p.get("partID")))
                            .and_then(Value::as_str)
                            .unwrap_or("zcode_reasoning");
                        items.push(json!({
                            "type": "thinking",
                            "id": id,
                            "text": text,
                            "snapshot": true,
                        }));
                    }
                }
            }
            "tool_use" | "tool_call" => {
                if let Some(p) = part {
                    let state = p.get("state").and_then(Value::as_object);
                    let id = p
                        .get("callID")
                        .or_else(|| p.get("id"))
                        .cloned()
                        .unwrap_or(Value::Null);
                    let name = p
                        .get("tool")
                        .or_else(|| p.get("name"))
                        .and_then(Value::as_str)
                        .unwrap_or("tool");
                    let input = state
                        .and_then(|s| s.get("input"))
                        .or_else(|| p.get("args"))
                        .cloned()
                        .unwrap_or_else(|| json!({}));
                    let status = state.and_then(|s| s.get("status")).and_then(Value::as_str);
                    let output = state.and_then(|s| s.get("output"));
                    let completed = matches!(status, Some("completed" | "error" | "failed"))
                        || output.is_some();
                    let is_error = matches!(status, Some("error" | "failed"));
                    let content = output.map(value_to_text).unwrap_or_default();
                    items.push(json!({
                        "type": "tool_update",
                        "id": id,
                        "name": name,
                        "input": input,
                        "completed": completed,
                        "content": content,
                        "isError": is_error,
                    }));
                }
            }
            "step_finish" => {
                let reason = part.and_then(|p| p.get("reason")).and_then(Value::as_str);
                if reason.is_none_or(|r| r == "stop" || r == "end_turn") {
                    let usage = zcode_usage(part);
                    let cost = part.and_then(|p| p.get("cost")).and_then(Value::as_f64);
                    items.push(json!({"type": "complete", "usage": usage, "cost": cost}));
                }
            }
            "multicc_turn_end" => {
                if frame["status"] == "cancelled" {
                    return Err(Outcome::Cancelled);
                }
                if frame["status"] == "failed" {
                    let msg = frame["error"].as_str().unwrap_or("ZCode turn failed");
                    items.push(json!({"type": "error", "message": msg}));
                } else {
                    items.push(json!({"type": "complete", "usage": self.usage, "cost": self.cost}));
                }
            }
            "error" => {
                let msg = frame["error"]["message"]
                    .as_str()
                    .or_else(|| frame["message"].as_str())
                    .or_else(|| part.and_then(|p| p.get("message")).and_then(Value::as_str))
                    .unwrap_or("ZCode turn failed");
                items.push(json!({"type": "error", "message": msg}));
            }
            _ => {}
        }
        self.translate_adapter_events(items)
    }

    fn decode_result_stream(&mut self, mut frame: Value) -> Decoded {
        let mut out = Vec::new();
        let kind = frame["type"].as_str().unwrap_or("").to_owned();
        if kind == "system" && frame["subtype"] == "init" {
            if let Some(sid) = frame["session_id"].as_str() {
                self.emit_session_id(sid, &mut out);
            }
            return Decoded::events(out);
        }
        if kind == "result" {
            // Ignore subagent/child result frames if parent_tool_use_id is present.
            if frame
                .get("parent_tool_use_id")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
            {
                return Decoded::events(out);
            }
            let is_error_result = frame["is_error"] == true
                || matches!(
                    frame["subtype"].as_str(),
                    Some("error" | "error_during_execution")
                );
            if is_error_result {
                let pending = self.pending_codebuddy_assistant.take();
                let message = extract_result_stream_error(&frame, self.protocol == Protocol::Qoder)
                    .or_else(|| pending.as_ref().and_then(assistant_text_only));
                if let Some(msg) = message {
                    if frame.get("errors").is_none() {
                        frame["errors"] = json!([msg]);
                    }
                    if frame.get("result").is_none() {
                        frame["result"] = json!(msg);
                    }
                }
            } else if let Some(pending) = self.pending_codebuddy_assistant.take() {
                self.saw_output = true;
                out.push(Event::Frame(pending));
            }
            return Decoded::terminal(out, Outcome::Result(frame));
        }
        if self.protocol == Protocol::Qoder
            && kind == "assistant"
            && frame["isApiErrorMessage"] == true
            && frame.get("api_error_status").is_none()
            && frame.get("apiErrorStatus").is_none()
        {
            if let Some(code) = frame["displayErrorCode"].as_f64() {
                if code.fract() == 0.0 && (400.0..=599.0).contains(&code) {
                    frame["api_error_status"] = json!(code);
                }
            }
        }
        if matches!(kind.as_str(), "assistant" | "stream_event" | "user") {
            let is_explicit_api_error = kind == "assistant"
                && (frame["is_api_error_message"] == true || frame["isApiErrorMessage"] == true);
            if self.protocol == Protocol::Codebuddy
                && !self.saw_output
                && self.pending_codebuddy_assistant.is_none()
                && !is_explicit_api_error
                && is_codebuddy_synthetic_error_candidate(&frame)
            {
                self.pending_codebuddy_assistant = Some(frame);
                return Decoded::events(out);
            }
            if let Some(pending) = self.pending_codebuddy_assistant.take() {
                self.saw_output = true;
                out.push(Event::Frame(pending));
            }
            if !is_explicit_api_error {
                self.saw_output = true;
            }
            out.push(Event::Frame(frame));
        }
        Decoded::events(out)
    }

    fn decode_kimi(&mut self, frame: Value) -> Result<Vec<Event>, Outcome> {
        let mut items = Vec::new();
        let role = frame["role"].as_str().unwrap_or("");
        match role {
            "assistant" => {
                if let Some(content) = frame["content"].as_str().filter(|s| !s.is_empty()) {
                    items.push(json!({"type": "assistant_text", "text": content, "delta": false}));
                } else if let Some(parts) = frame["content"].as_array() {
                    for part in parts {
                        match part["type"].as_str() {
                            Some("text") => {
                                if let Some(text) = part["text"].as_str().filter(|s| !s.is_empty())
                                {
                                    items.push(json!({"type": "assistant_text", "text": text, "delta": false}));
                                }
                            }
                            Some("think" | "thinking") => {
                                let text = part["think"]
                                    .as_str()
                                    .or_else(|| part["thinking"].as_str())
                                    .or_else(|| part["text"].as_str())
                                    .unwrap_or("");
                                if !text.is_empty() {
                                    self.sequence += 1;
                                    items.push(json!({
                                        "type": "thinking",
                                        "id": format!("kimi_think_{}", self.sequence),
                                        "text": text,
                                        "snapshot": true,
                                    }));
                                }
                            }
                            _ => {}
                        }
                    }
                }
                if let Some(calls) = frame["tool_calls"].as_array() {
                    for call in calls {
                        let func = &call["function"];
                        let input = match &func["arguments"] {
                            Value::Object(_) => func["arguments"].clone(),
                            Value::String(raw) => serde_json::from_str::<Value>(raw)
                                .ok()
                                .filter(Value::is_object)
                                .unwrap_or_else(|| json!({})),
                            _ => json!({}),
                        };
                        items.push(json!({
                            "type": "tool_update",
                            "id": call["id"],
                            "name": func["name"].as_str().unwrap_or("tool"),
                            "input": input,
                            "completed": false,
                            "content": "",
                            "isError": false,
                        }));
                    }
                }
            }
            "tool" => {
                items.push(json!({
                    "type": "tool_update",
                    "id": frame["tool_call_id"],
                    "name": "tool",
                    "input": {},
                    "completed": true,
                    "content": value_to_text(&frame["content"]),
                    "isError": false,
                }));
            }
            "meta" => {
                let kind = frame["type"].as_str().unwrap_or("");
                if kind == "session.resume_hint" {
                    if let Some(sid) = frame["session_id"].as_str().filter(|s| !s.is_empty()) {
                        items.push(json!({"type": "session_started", "sessionId": sid}));
                    }
                } else if kind == "error" || frame["error"].is_object() {
                    let msg = frame["message"]
                        .as_str()
                        .or_else(|| frame["details"]["message"].as_str())
                        .or_else(|| frame["error"]["message"].as_str())
                        .unwrap_or("Kimi Code turn failed");
                    items.push(json!({"type": "error", "message": msg}));
                }
            }
            _ => {
                if frame["type"] == "error" {
                    let msg = frame["message"]
                        .as_str()
                        .or_else(|| frame["details"]["message"].as_str())
                        .unwrap_or("Kimi Code turn failed");
                    items.push(json!({"type": "error", "message": msg}));
                }
            }
        }
        self.translate_adapter_events(items)
    }

    fn decode_dsh(&mut self, frame: Value) -> Result<Vec<Event>, Outcome> {
        let kind = frame["type"].as_str().unwrap_or("");
        let items = match kind {
            "session_started" | "assistant_text" | "thinking" | "tool_update" | "status"
            | "complete" | "error" => vec![frame],
            _ => Vec::new(),
        };
        self.translate_adapter_events(items)
    }

    fn decode_command_code(&mut self, frame: Value) -> Result<Vec<Event>, Outcome> {
        let mut items = Vec::new();
        let e = frame
            .get("event")
            .filter(|v| v.is_object())
            .unwrap_or(&frame);
        let kind = e["type"].as_str().unwrap_or("");
        match kind {
            "run_start" => {
                if let Some(sid) = e["sessionId"].as_str().filter(|s| !s.is_empty()) {
                    items.push(json!({"type": "session_started", "sessionId": sid}));
                }
            }
            "text_delta" => {
                if let Some(delta) = e["delta"].as_str().filter(|s| !s.is_empty()) {
                    items.push(json!({"type": "assistant_text", "text": delta, "delta": true}));
                }
            }
            "message_end" => {
                for part in e["content"].as_array().into_iter().flatten() {
                    if part["type"] == "thinking" {
                        if let Some(text) = part["thinking"].as_str().filter(|s| !s.is_empty()) {
                            self.sequence += 1;
                            items.push(json!({
                                "type": "thinking",
                                "id": format!("commandcode-thinking-{}", self.sequence),
                                "text": text,
                                "completed": true,
                            }));
                        }
                    }
                }
            }
            "tool_queued" => {
                items.push(json!({
                    "type": "tool_update",
                    "id": e["toolCallId"],
                    "name": e["toolName"],
                    "input": if e["input"].is_object() { e["input"].clone() } else { json!({}) },
                    "completed": false,
                }));
            }
            "tool_completed" | "tool_failed" | "tool_errored" | "tool_error" | "tool_denied" => {
                let content = if !e["result"].is_null() {
                    value_to_text(&e["result"])
                } else {
                    value_to_text(&e["error"])
                };
                items.push(json!({
                    "type": "tool_update",
                    "id": e["toolCallId"],
                    "name": e["toolName"],
                    "completed": true,
                    "isError": kind != "tool_completed",
                    "content": content,
                }));
            }
            "error" => {
                let msg = e["message"]
                    .as_str()
                    .or_else(|| e["error"]["message"].as_str())
                    .or_else(|| e["error"].as_str())
                    .unwrap_or("Command Code turn failed");
                items.push(json!({"type": "error", "message": msg}));
            }
            _ if frame["type"] == "result" => {
                if frame["subtype"] != "success" || frame["stopReason"] != "end_turn" {
                    let msg = frame["message"]
                        .as_str()
                        .or_else(|| frame["error"]["message"].as_str())
                        .or_else(|| frame["error"].as_str())
                        .unwrap_or("Command Code turn failed");
                    items.push(json!({"type": "error", "message": msg}));
                } else {
                    let u = &frame["usage"];
                    let usage = json!({
                        "input_tokens": u["inputTokens"].as_u64().unwrap_or(0),
                        "output_tokens": u["outputTokens"].as_u64().unwrap_or(0),
                        "cache_read_input_tokens": u["cacheReadTokens"].as_u64().unwrap_or(0),
                        "cache_creation_input_tokens": u["cacheWriteTokens"].as_u64().unwrap_or(0),
                    });
                    items.push(json!({"type": "complete", "usage": usage, "cost": Value::Null}));
                }
            }
            _ => {}
        }
        self.translate_adapter_events(items)
    }

    fn decode_pi(&mut self, frame: Value) -> Result<Vec<Event>, Outcome> {
        let mut items = Vec::new();
        let kind = frame["type"].as_str().unwrap_or("");
        match kind {
            "session" => {
                if let Some(id) = frame["id"].as_str().filter(|s| !s.is_empty()) {
                    items.push(json!({"type": "session_started", "sessionId": id}));
                }
            }
            "message_update" => {
                let update = &frame["assistantMessageEvent"];
                match update["type"].as_str().unwrap_or("") {
                    "text_delta" => {
                        if let Some(delta) = update["delta"].as_str().filter(|s| !s.is_empty()) {
                            items.push(
                                json!({"type": "assistant_text", "text": delta, "delta": true}),
                            );
                        }
                    }
                    "thinking_delta" | "thinking_end" => {
                        let idx = update["contentIndex"].as_u64().unwrap_or(0);
                        let thought = frame["message"]["content"]
                            .as_array()
                            .and_then(|arr| arr.get(idx as usize))
                            .and_then(|item| item["thinking"].as_str())
                            .or_else(|| update["content"].as_str())
                            .or_else(|| update["delta"].as_str())
                            .unwrap_or("");
                        if !thought.is_empty() {
                            let ts = frame["message"]["timestamp"].as_u64().unwrap_or(0);
                            items.push(json!({
                                "type": "thinking",
                                "id": format!("pi_thinking_{ts}_{idx}"),
                                "text": thought,
                                "snapshot": true,
                            }));
                        }
                    }
                    _ => {}
                }
            }
            "tool_execution_start" => {
                items.push(json!({
                    "type": "tool_start",
                    "id": frame["toolCallId"],
                    "name": frame["toolName"],
                    "input": if frame["args"].is_object() { frame["args"].clone() } else { json!({}) },
                }));
            }
            "tool_execution_end" => {
                let content = frame["result"]["content"]
                    .as_array()
                    .map(|parts| {
                        parts
                            .iter()
                            .filter(|p| p["type"] == "text")
                            .filter_map(|p| p["text"].as_str())
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .unwrap_or_else(|| value_to_text(&frame["result"]));
                items.push(json!({
                    "type": "tool_result",
                    "id": frame["toolCallId"],
                    "content": content,
                    "isError": frame["isError"] == true,
                }));
            }
            "auto_retry_end" if frame["success"] == false => {
                let msg = frame["finalError"].as_str().unwrap_or("Pi 自动重试失败");
                items.push(json!({"type": "error", "message": msg}));
            }
            "agent_end" => {
                let assistants: Vec<&Value> = frame["messages"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|m| m["role"] == "assistant")
                    .collect();
                let mut sums = [0_u64; 4];
                let mut cost = 0.0_f64;
                for msg in &assistants {
                    let u = &msg["usage"];
                    for (i, key) in ["input", "output", "cacheRead", "cacheWrite"]
                        .iter()
                        .enumerate()
                    {
                        sums[i] = sums[i].saturating_add(u[*key].as_u64().unwrap_or(0));
                    }
                    cost += u["cost"]["total"].as_f64().unwrap_or(0.0);
                }
                if frame["willRetry"] == false {
                    if let Some(last) = assistants.last() {
                        let reason = last["stopReason"].as_str().unwrap_or("");
                        if matches!(reason, "length" | "error") {
                            let default_msg = if reason == "length" {
                                "Pi 达到模型输出长度限制，回复未完成"
                            } else {
                                "Pi 请求失败"
                            };
                            let msg = last["errorMessage"].as_str().unwrap_or(default_msg);
                            items.push(json!({"type": "error", "message": msg}));
                        }
                    }
                }
                let usage = json!({
                    "input_tokens": sums[0],
                    "output_tokens": sums[1],
                    "cache_read_input_tokens": sums[2],
                    "cache_creation_input_tokens": sums[3],
                });
                items.push(json!({"type": "complete", "usage": usage, "cost": cost}));
            }
            _ => {}
        }
        self.translate_adapter_events(items)
    }
}

fn tool_id(raw: &Value, seq: &mut u64) -> String {
    if let Some(id) = raw.as_str().filter(|s| !s.is_empty()) {
        return id.to_owned();
    }
    *seq += 1;
    format!("cli_tool_{}", *seq)
}

fn text_delta_frame(text: &str) -> Value {
    json!({
        "type": "stream_event",
        "event": {
            "type": "content_block_delta",
            "index": 0,
            "delta": {"type": "text_delta", "text": text}
        }
    })
}

fn text_frame(text: &str) -> Value {
    json!({"type": "assistant", "message": {"content": [{"type": "text", "text": text}]}})
}

fn tool_use_frame(id: &str, name: &str, input: Value) -> Value {
    json!({
        "type": "assistant",
        "message": {"content": [{"type": "tool_use", "id": id, "name": name, "input": input}]}
    })
}

fn tool_result_frame(id: &str, content: String, is_error: bool) -> Value {
    json!({
        "type": "user",
        "message": {"content": [{"type": "tool_result", "tool_use_id": id, "content": content, "is_error": is_error}]}
    })
}

fn completion_outcome(mut usage: Value, cost: Option<f64>) -> Outcome {
    if !usage.is_object() {
        usage = json!({});
    }
    if let Some(obj) = usage.as_object_mut() {
        if !obj.is_empty() && !obj.contains_key("total_tokens") {
            let total = [
                "input_tokens",
                "cache_read_input_tokens",
                "cache_creation_input_tokens",
                "output_tokens",
            ]
            .into_iter()
            .fold(0_u64, |sum, key| {
                sum.saturating_add(obj.get(key).and_then(Value::as_u64).unwrap_or(0))
            });
            obj.insert("total_tokens".into(), json!(total));
        }
    }
    let mut result =
        json!({"type": "result", "subtype": "success", "is_error": false, "usage": usage});
    if let Some(cost) = cost {
        result["total_cost_usd"] = json!(cost);
    }
    Outcome::Result(result)
}

fn value_to_text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn acp_content_text(v: &Value) -> String {
    if v.is_null() {
        return String::new();
    }
    if let Some(s) = v.as_str() {
        return s.to_owned();
    }
    if let Some(arr) = v.as_array() {
        return arr
            .iter()
            .map(acp_content_text)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
    }
    match v["type"].as_str().unwrap_or("") {
        "text" => v["text"].as_str().unwrap_or("").to_owned(),
        "content" => acp_content_text(&v["content"]),
        "diff" => {
            let path = v["path"].as_str().unwrap_or("");
            let next = v["newText"].as_str().unwrap_or("");
            format!("{path}\n{next}").trim().to_owned()
        }
        "terminal" => format!("[terminal {}]", v["terminalId"].as_str().unwrap_or("")),
        "resource_link" => v["uri"]
            .as_str()
            .or_else(|| v["name"].as_str())
            .unwrap_or("")
            .to_owned(),
        "resource" => v["resource"]["text"]
            .as_str()
            .or_else(|| v["resource"]["uri"].as_str())
            .unwrap_or("")
            .to_owned(),
        _ => String::new(),
    }
}

fn acp_tool_name(update: &Value) -> String {
    update["kind"]
        .as_str()
        .filter(|s| !s.is_empty() && *s != "other")
        .or_else(|| update["title"].as_str().filter(|s| !s.is_empty()))
        .unwrap_or("tool")
        .to_owned()
}

fn acp_tool_output(update: &Value) -> String {
    let text = acp_content_text(&update["content"]);
    if !text.is_empty() {
        return text;
    }
    if !update["rawOutput"].is_null() {
        return value_to_text(&update["rawOutput"]);
    }
    String::new()
}

fn normalize_acp_usage(source: &Value) -> Option<Value> {
    let u = source
        .get("usage")
        .filter(|v| v.is_object())
        .unwrap_or(source);
    let input = u["inputTokens"]
        .as_u64()
        .or_else(|| u["input_tokens"].as_u64())
        .or_else(|| u["promptTokens"].as_u64());
    let output = u["outputTokens"]
        .as_u64()
        .or_else(|| u["output_tokens"].as_u64())
        .or_else(|| u["completionTokens"].as_u64());
    let cache_read = u["cachedReadTokens"]
        .as_u64()
        .or_else(|| u["cache_read_input_tokens"].as_u64())
        .unwrap_or(0);
    let cache_write = u["cachedWriteTokens"]
        .as_u64()
        .or_else(|| u["cache_creation_input_tokens"].as_u64())
        .unwrap_or(0);
    if input.is_none() && output.is_none() {
        return None;
    }
    Some(json!({
        "input_tokens": input.unwrap_or(0),
        "output_tokens": output.unwrap_or(0),
        "cache_read_input_tokens": cache_read,
        "cache_creation_input_tokens": cache_write,
    }))
}

fn zcode_usage(part: Option<&Map<String, Value>>) -> Value {
    let Some(tokens) = part
        .and_then(|p| p.get("tokens"))
        .and_then(Value::as_object)
    else {
        return json!({});
    };
    let cache = tokens.get("cache").and_then(Value::as_object);
    json!({
        "input_tokens": tokens.get("input").and_then(Value::as_u64).unwrap_or(0),
        "output_tokens": tokens.get("output").and_then(Value::as_u64).unwrap_or(0),
        "cache_read_input_tokens": cache.and_then(|c| c.get("read")).and_then(Value::as_u64).unwrap_or(0),
        "cache_creation_input_tokens": cache.and_then(|c| c.get("write")).and_then(Value::as_u64).unwrap_or(0),
    })
}

fn assistant_text_only(frame: &Value) -> Option<String> {
    let blocks = frame["message"]["content"].as_array()?;
    if blocks.is_empty() {
        return None;
    }
    let mut joined = String::new();
    for block in blocks {
        if block["type"].as_str() != Some("text") {
            return None;
        }
        if let Some(text) = block["text"].as_str() {
            joined.push_str(text);
        }
    }
    if joined.trim().is_empty() {
        None
    } else {
        Some(joined)
    }
}

fn starts_with_http_error_status(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() < 4 || !bytes[..3].iter().all(u8::is_ascii_digit) {
        return false;
    }
    let Ok(code) = text[..3].parse::<u16>() else {
        return false;
    };
    if !(400..=599).contains(&code) {
        return false;
    }
    let rest = &text[3..];
    rest.starts_with(|c: char| c.is_whitespace() || matches!(c, ':' | '：' | '-' | '/'))
}

fn looks_like_bare_error_text(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    if starts_with_http_error_status(trimmed) {
        return true;
    }
    let envelope = api_error_policy::detect_error_envelope(
        &JsValue::from("codebuddy"),
        &JsValue::from(trimmed),
    );
    matches!(envelope, JsValue::Object(_))
        && envelope.get("body").is_none_or(|body| {
            body.is_nullish()
                || matches!(body, JsValue::String(s) if s.to_string_lossy().trim().is_empty())
        })
}

fn is_codebuddy_synthetic_error_candidate(frame: &Value) -> bool {
    if frame["type"].as_str() != Some("assistant") {
        return false;
    }
    let Some(text) = assistant_text_only(frame) else {
        return false;
    };
    let has_llm_message_id = frame["_messageId"]
        .as_str()
        .is_some_and(|s| !s.trim().is_empty())
        || frame["_meta"]["codebuddy.ai/llmMessageId"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty());
    let zero_usage = frame["message"]["usage"]["input_tokens"]
        .as_u64()
        .unwrap_or(0)
        == 0
        && frame["message"]["usage"]["output_tokens"]
            .as_u64()
            .unwrap_or(0)
            == 0;
    (!has_llm_message_id && zero_usage) || looks_like_bare_error_text(&text)
}

fn extract_result_stream_error(frame: &Value, is_qoder: bool) -> Option<String> {
    if is_qoder {
        if let Some(msg) = frame["error_message"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
        {
            return Some(msg.to_owned());
        }
    } else if let Some(info) = frame["errors_info"]
        .as_array()
        .and_then(|arr| arr.iter().find(|item| item.is_object()))
    {
        if let Some(detail) = info["details"].as_str().filter(|s| !s.trim().is_empty()) {
            return Some(detail.to_owned());
        }
    }
    frame["errors"]
        .as_array()
        .and_then(|arr| {
            arr.iter()
                .find_map(|v| v.as_str().filter(|s| !s.trim().is_empty()))
        })
        .map(ToOwned::to_owned)
}

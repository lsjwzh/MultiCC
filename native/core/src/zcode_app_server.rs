//! Pure Rust ZCode app-server protocol helpers shared by the native CLI bridge.
//! Mirrors `native/addon/src/zcode_app_server/` without any JS runtime dependency.

use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

pub const DEFAULT_MODE: &str = "yolo";
pub const DELIVERY_KIND: &str = "v4";
pub const PROTOCOL_CLIENT_ID: &str = "multicc-zcode-bridge";
pub const TERMINAL_ERROR_CODE: &str = "zcode_terminal_error";

pub fn runtime_preferences() -> Value {
    json!({
        "askUserQuestionAutoResolutionEnabled": true
    })
}

pub fn is_zcode_session_id(value: &str) -> bool {
    let Some(suffix) = value.strip_prefix("sess_") else {
        return false;
    };
    !suffix.is_empty()
        && suffix
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub fn is_zcode_script_path(engine: &str) -> bool {
    let lower = engine.to_ascii_lowercase();
    lower.ends_with(".js") || lower.ends_with(".cjs")
}

/// Resolve the sibling `../config/provider/zcode-builtin.json` file for a JS ZCode engine.
pub fn zcode_builtin_provider_config(engine: &str) -> Option<PathBuf> {
    if engine.is_empty() || !is_zcode_script_path(engine) {
        return None;
    }
    let dir = Path::new(engine).parent()?;
    let candidate = dir
        .join("..")
        .join("config")
        .join("provider")
        .join("zcode-builtin.json");
    let resolved = if candidate.is_absolute() {
        candidate
    } else {
        std::env::current_dir().ok()?.join(candidate)
    };
    std::fs::metadata(&resolved)
        .is_ok_and(|meta| meta.is_file())
        .then_some(resolved)
}

fn token_count(value: Option<&Value>) -> i64 {
    let n = match value {
        Some(Value::Number(num)) => num.as_f64().unwrap_or(0.0),
        Some(Value::String(s)) => s.trim().parse::<f64>().unwrap_or(0.0),
        Some(Value::Bool(b)) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        _ => 0.0,
    };
    if n.is_finite() && n > 0.0 {
        n.round() as i64
    } else {
        0
    }
}

pub fn normalize_tokens(usage: Option<&Value>) -> Value {
    let obj = usage.and_then(Value::as_object);
    let input = token_count(obj.and_then(|m| m.get("inputTokens")));
    let output = token_count(obj.and_then(|m| m.get("outputTokens")));
    let read = token_count(obj.and_then(|m| m.get("cacheReadTokens")));
    let write = token_count(obj.and_then(|m| m.get("cacheWriteTokens")));
    json!({
        "input": input,
        "output": output,
        "cache": {
            "read": read,
            "write": write,
        }
    })
}

pub fn build_runtime_model(config: Option<&Value>, now_ms: u64) -> Option<Value> {
    let config = config?.as_object()?;
    let raw = config
        .get("model")
        .and_then(Value::as_str)
        .filter(|s| s.contains('/'))
        .map(|s| s.split('/').collect::<Vec<_>>());
    let parts = raw.as_deref()?;
    let provider_id = *parts.first()?;
    if provider_id.is_empty() {
        return None;
    }
    let model_id = parts[1..].join("/");
    if model_id.is_empty() {
        return None;
    }
    let provider = config
        .get("provider")
        .and_then(Value::as_object)
        .and_then(|m| m.get(provider_id))
        .and_then(Value::as_object)?;
    let options = provider
        .get("options")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let declared: Vec<String> = provider
        .get("models")
        .and_then(Value::as_object)
        .map(|models| {
            models
                .keys()
                .filter(|k| !k.is_empty())
                .cloned()
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let models: Vec<Value> = if !declared.is_empty() {
        declared
            .into_iter()
            .map(|id| json!({ "modelId": id }))
            .collect()
    } else {
        vec![json!({ "modelId": model_id })]
    };

    let mut provider_entry = Map::new();
    provider_entry.insert("providerId".into(), Value::String(provider_id.to_string()));
    if let Some(kind) = provider
        .get("kind")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        provider_entry.insert("kind".into(), Value::String(kind.to_string()));
    } else if let Some(npm) = provider
        .get("npm")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        provider_entry.insert("npm".into(), Value::String(npm.to_string()));
    }
    if let Some(base_url) = options
        .get("baseURL")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        provider_entry.insert("baseURL".into(), Value::String(base_url.to_string()));
    }
    if let Some(api_key) = options
        .get("apiKey")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        provider_entry.insert("apiKey".into(), Value::String(api_key.to_string()));
    }
    provider_entry.insert("models".into(), Value::Array(models));

    Some(json!({
        "model": {
            "providerId": provider_id,
            "modelId": model_id,
        },
        "providerCatalog": {
            "revision": format!("multicc-zcode-{model_id}"),
            "generatedAt": now_ms,
            "providers": [Value::Object(provider_entry)],
        }
    }))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnDone {
    Success,
    Cancelled,
    Failed,
}

impl TurnDone {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
        }
    }
}

pub struct ZcodeTurnMapper {
    session_id: String,
    seen: bool,
    step: bool,
    tools: bool,
    text: bool,
    separator: bool,
    current_message_id: Option<String>,
    open_order: Vec<String>,
    open_set: HashSet<String>,
    reasoning: HashMap<String, String>,
    emits: HashMap<String, (u64, usize)>,
    names: HashMap<String, String>,
    inputs: HashMap<String, Value>,
    buffers: HashMap<String, String>,
}

impl ZcodeTurnMapper {
    pub fn new(session_id: String, separate_first_text: bool) -> Self {
        Self {
            session_id,
            seen: false,
            step: false,
            tools: false,
            text: false,
            separator: separate_first_text,
            current_message_id: None,
            open_order: Vec::new(),
            open_set: HashSet::new(),
            reasoning: HashMap::new(),
            emits: HashMap::new(),
            names: HashMap::new(),
            inputs: HashMap::new(),
            buffers: HashMap::new(),
        }
    }

    fn emit_event(&self, out: &mut Vec<Value>, kind: &str, part: Value) {
        out.push(json!({
            "sessionID": self.session_id,
            "type": kind,
            "part": part,
        }));
    }

    fn flush(&mut self, out: &mut Vec<Value>) {
        let ids: Vec<String> = self.open_order.drain(..).collect();
        for id in ids {
            self.open_set.remove(&id);
            let text_val = self.reasoning.remove(&id).unwrap_or_default();
            self.emits.remove(&id);
            if !text_val.is_empty() {
                self.emit_event(
                    out,
                    "reasoning",
                    json!({
                        "id": id,
                        "text": text_val,
                        "completed": true,
                    }),
                );
            }
        }
    }

    fn step(&mut self, out: &mut Vec<Value>) {
        self.step = true;
        self.tools = false;
        self.flush(out);
        self.emit_event(out, "step_start", json!({}));
    }

    fn append(&mut self, out: &mut Vec<Value>, delta: &str) {
        if delta.is_empty() {
            return;
        }
        if self.separator {
            self.separator = false;
            self.emit_event(out, "text", json!({ "text": "\n\n" }));
        }
        self.text = true;
        self.emit_event(out, "text", json!({ "text": delta }));
    }

    fn mark_tool(
        &mut self,
        out: &mut Vec<Value>,
        id: Option<String>,
        name: String,
        input: Option<Value>,
        status: &str,
        output: Option<Value>,
    ) {
        self.tools = true;
        if let Some(ref call_id) = id {
            if !call_id.is_empty() {
                self.names.insert(call_id.clone(), name.clone());
                if let Some(ref inp) = input {
                    self.inputs.insert(call_id.clone(), inp.clone());
                }
            }
        }
        let mut state = Map::new();
        if let Some(inp) = input {
            state.insert("input".into(), inp);
        }
        state.insert("status".into(), Value::String(status.to_string()));
        if let Some(out_val) = output {
            let normalized = if out_val.is_null() {
                Value::String(String::new())
            } else {
                out_val
            };
            state.insert("output".into(), normalized);
        }
        self.emit_event(
            out,
            "tool_call",
            json!({
                "callID": id,
                "tool": name,
                "state": Value::Object(state),
            }),
        );
    }

    fn tool_id(payload: &Map<String, Value>) -> Option<String> {
        payload
            .get("toolCallId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                payload
                    .get("callID")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
            })
            .map(ToString::to_string)
    }

    fn error_message(error: Option<&Value>) -> String {
        match error {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Object(map)) => {
                if let Some(msg) = map
                    .get("message")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    return msg.to_string();
                }
                if let Some(ty) = map.get("type").and_then(Value::as_str) {
                    return ty.to_string();
                }
                String::new()
            }
            _ => String::new(),
        }
    }

    fn handle_streaming(
        &mut self,
        payload: &Map<String, Value>,
        now_ms: u64,
        out: &mut Vec<Value>,
    ) {
        let mid = payload
            .get("assistantMessageId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        if let Some(ref m) = mid {
            if self.current_message_id.as_deref() != Some(m.as_str()) {
                if self.current_message_id.is_some() || !self.step {
                    self.step(out);
                    if self.text {
                        self.separator = true;
                    }
                }
                self.current_message_id = Some(m.clone());
            }
        }
        let kind = payload.get("kind").and_then(Value::as_str).unwrap_or("");
        if kind == "text_delta" {
            if let Some(delta) = payload.get("delta").and_then(Value::as_str) {
                self.append(out, delta);
            }
            return;
        }
        if kind == "reasoning_delta" {
            if let Some(delta) = payload
                .get("delta")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                let id = payload
                    .get("assistantMessageId")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .unwrap_or_else(|| format!("{}_reasoning", self.session_id));
                let entry = self.reasoning.entry(id.clone()).or_default();
                entry.push_str(delta);
                let full_text = entry.clone();
                let len = full_text.encode_utf16().count();
                if self.open_set.insert(id.clone()) {
                    self.open_order.push(id.clone());
                }
                let should_emit = match self.emits.get(&id) {
                    None => true,
                    Some(&(last_at, last_len)) => {
                        now_ms.saturating_sub(last_at) >= 200
                            || len.saturating_sub(last_len) >= 4000
                    }
                };
                if should_emit {
                    self.emits.insert(id.clone(), (now_ms, len));
                    self.emit_event(
                        out,
                        "reasoning",
                        json!({
                            "id": id,
                            "text": full_text,
                        }),
                    );
                }
            }
            return;
        }
        let id = Self::tool_id(payload);
        if kind == "tool_input_start" {
            if let Some(ref call_id) = id {
                let name = payload
                    .get("toolName")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .or_else(|| self.names.get(call_id).cloned())
                    .unwrap_or_else(|| "tool".to_string());
                self.names.insert(call_id.clone(), name);
                self.buffers.insert(call_id.clone(), String::new());
            }
        } else if kind == "tool_input_delta" {
            if let Some(ref call_id) = id {
                let delta = payload.get("delta").and_then(Value::as_str).unwrap_or("");
                self.buffers
                    .entry(call_id.clone())
                    .or_default()
                    .push_str(delta);
            }
        } else if kind == "tool_call" {
            let name = payload
                .get("toolName")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .or_else(|| id.as_ref().and_then(|cid| self.names.get(cid).cloned()))
                .unwrap_or_else(|| "tool".to_string());
            let mut input = payload.get("input").cloned();
            if input.is_none() {
                if let Some(ref call_id) = id {
                    if let Some(buffered) = self.buffers.remove(call_id) {
                        if !buffered.is_empty() {
                            input = Some(
                                serde_json::from_str::<Value>(&buffered)
                                    .unwrap_or(Value::String(buffered)),
                            );
                        }
                    }
                }
            }
            let input = input.unwrap_or_else(|| json!({}));
            self.mark_tool(out, id, name, Some(input), "running", None);
        }
    }

    fn handle_tool_updated(&mut self, payload: &Map<String, Value>, out: &mut Vec<Value>) {
        let id = Self::tool_id(payload);
        let name = payload
            .get("toolName")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| id.as_ref().and_then(|cid| self.names.get(cid).cloned()))
            .unwrap_or_else(|| "tool".to_string());
        let kind = payload.get("kind").and_then(Value::as_str).unwrap_or("");
        let stored_input = id.as_ref().and_then(|cid| self.inputs.get(cid).cloned());
        if kind == "result" {
            let result = payload.get("result").and_then(Value::as_object);
            let status = if result
                .and_then(|r| r.get("success"))
                .and_then(Value::as_bool)
                == Some(false)
            {
                "error"
            } else {
                "completed"
            };
            let content = result.and_then(|r| r.get("content")).cloned();
            self.mark_tool(out, id, name, stored_input, status, content);
        } else if kind == "error" {
            let msg = Self::error_message(payload.get("error"));
            self.mark_tool(
                out,
                id,
                name,
                stored_input,
                "error",
                Some(Value::String(msg)),
            );
        }
    }

    fn terminal_error(&self, out: &mut Vec<Value>, message: String) -> TurnDone {
        out.push(json!({
            "sessionID": self.session_id,
            "type": "error",
            "error": {
                "code": TERMINAL_ERROR_CODE,
                "message": message,
            }
        }));
        TurnDone::Failed
    }

    fn complete(&mut self, payload: &Map<String, Value>, out: &mut Vec<Value>) -> TurnDone {
        self.flush(out);
        let result = payload
            .get("resultType")
            .and_then(Value::as_str)
            .unwrap_or("");
        if result == "success" || result == "cancelled" {
            if !self.text {
                if let Some(resp) = payload
                    .get("response")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    self.append(out, resp);
                }
            }
            let success = result == "success";
            if success && self.step && self.tools {
                self.step(out);
            }
            let part = json!({
                "reason": if success { "stop" } else { "cancelled" },
                "tokens": normalize_tokens(payload.get("usage")),
            });
            self.emit_event(out, "step_finish", part);
            return if success {
                TurnDone::Success
            } else {
                TurnDone::Cancelled
            };
        }
        let label = if !result.is_empty() { result } else { "error" };
        self.terminal_error(out, format!("ZCode ended: {label}"))
    }

    pub fn map(&mut self, params: &Value, now_ms: u64) -> (Vec<Value>, Option<TurnDone>) {
        let mut events = Vec::new();
        let mut done = None;
        let Some(map) = params.as_object() else {
            return (events, done);
        };
        let empty = Map::new();
        let payload = map
            .get("payload")
            .and_then(Value::as_object)
            .unwrap_or(&empty);
        let kind = map.get("type").and_then(Value::as_str).unwrap_or("");
        match kind {
            "turn.started" => {
                self.seen = true;
                self.step(&mut events);
            }
            "model.streaming" => {
                self.handle_streaming(payload, now_ms, &mut events);
            }
            "tool.updated" => {
                self.handle_tool_updated(payload, &mut events);
            }
            "turn.completed" if self.seen => {
                done = Some(self.complete(payload, &mut events));
            }
            "turn.failed" if self.seen => {
                self.flush(&mut events);
                let err = payload.get("error");
                let detail = Self::error_message(err);
                let detail = if detail.is_empty() {
                    "error".to_string()
                } else {
                    detail
                };
                let code_suffix = err
                    .and_then(Value::as_object)
                    .and_then(|m| m.get("code"))
                    .and_then(|c| match c {
                        Value::String(s) if !s.is_empty() => Some(format!(" ({s})")),
                        Value::Number(n) => Some(format!(" ({n})")),
                        _ => None,
                    })
                    .unwrap_or_default();
                done = Some(
                    self.terminal_error(&mut events, format!("ZCode ended: {detail}{code_suffix}")),
                );
            }
            _ => {}
        }
        (events, done)
    }
}

#[derive(Default)]
pub struct BackgroundTaskTracker {
    entries: Vec<(String, Option<i32>)>,
}

impl BackgroundTaskTracker {
    pub fn active(&self) -> usize {
        self.entries.len()
    }

    pub fn observe(&mut self, params: &Value) -> bool {
        let Some(map) = params.as_object() else {
            return false;
        };
        if map.get("type").and_then(Value::as_str) != Some("session.updated") {
            return false;
        }
        let Some(payload) = map.get("payload").and_then(Value::as_object) else {
            return false;
        };
        let Some(task_id) = payload
            .get("taskId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            return false;
        };
        let Some(status) = payload.get("status").and_then(Value::as_str) else {
            return false;
        };
        let before = self.entries.len();
        let running = matches!(status, "running" | "pending" | "queued" | "starting");
        if running {
            let pid = payload
                .get("pid")
                .and_then(Value::as_i64)
                .filter(|&p| p > 0 && p <= i32::MAX as i64)
                .map(|p| p as i32);
            if let Some((_, existing)) = self.entries.iter_mut().find(|(k, _)| k == task_id) {
                if pid.is_some() {
                    *existing = pid;
                }
            } else {
                self.entries.push((task_id.to_string(), pid));
            }
        } else {
            self.entries.retain(|(k, _)| k != task_id);
        }
        self.entries.len() != before
    }

    pub fn prune<F>(&mut self, mut is_alive: F) -> bool
    where
        F: FnMut(i32) -> bool,
    {
        let before = self.entries.len();
        self.entries.retain(|(_, pid)| match *pid {
            Some(p) => is_alive(p),
            None => true,
        });
        self.entries.len() != before
    }
}

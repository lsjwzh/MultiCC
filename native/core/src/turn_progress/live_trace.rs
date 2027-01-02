//! Live execution progress tracker shared across all native chat CLIs.
//!
//! Pure state machine owned by `ws_chat_native::Active`: consumes every raw
//! CLI event (`stream_event`, `assistant`, `user`, `reasoning`, `part_delta`,
//! and live `command_output` deltas) and distills a compact, human-readable
//! `turn_progress` snapshot describing:
//! - the current execution phase (exploring / editing / verifying / git /
//!   delegating / thinking / waiting for next step / writing output),
//! - the latest concise thought summary when the CLI streams reasoning, and
//! - a grouped timeline of actions + extracted verification outcomes so users
//!   can see what each tool checked and what it returned while the turn runs.

use regex::Regex;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::LazyLock;

const MAX_ENTRIES: usize = 12;
const MAX_STORED_TOOLS: usize = 160;
const DELTA_EMIT_INTERVAL_MS: f64 = 350.0;
const MAX_THOUGHT_BUFFER_BYTES: usize = 16_384;

static RE_RUST_TEST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"test result:\s*(ok|FAILED)\.\s*(\d+)\s+passed;\s*(\d+)\s+failed")
        .expect("rust test regex")
});
static RE_NODE_PASS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^#\s*pass\s+(\d+)\b").expect("node pass regex"));
static RE_NODE_FAIL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^#\s*fail\s+(\d+)\b").expect("node fail regex"));
static RE_GENERIC_TESTS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(\d+)\s+passed(?:,\s*(\d+)\s+failed)?\b").expect("generic passed regex")
});
static RE_GENERIC_FAILED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(\d+)\s+failed\b").expect("generic failed regex"));
static RE_EXIT_CODE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:command exited with code|exit(?:ed with)?(?: status| code)?)\s+(-?\d+)")
        .expect("exit code regex")
});
static RE_API_PATH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(/api/[A-Za-z0-9_./:-]{1,64})").expect("api path regex"));
static RE_HTTP_STATUS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bHTTP/\d(?:\.\d)?\s+(\d{3})\b").expect("http status regex"));
static RE_GIT_DIFFSTAT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(\d+)\s+files?\s+changed(?:,\s*(\d+)\s+insertions?\(\+\))?(?:,\s*(\d+)\s+deletions?\(-\))?")
        .expect("git diffstat regex")
});
static RE_SHOWING_LINES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)showing lines\s+(\d+)\s*[-–]\s*(\d+)").expect("showing lines regex")
});
static RE_CARGO_TARGET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\bcargo\s+(test|check|build|clippy|run)\b([^\n;&|]*)").expect("cargo regex")
});
static RE_FLUTTER_COUNTS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\+(\d+)(?:\s+-(\d+))?:").expect("flutter test counts regex"));

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Category {
    Explore,
    Edit,
    Verify,
    Git,
    Delegate,
    Plan,
}

impl Category {
    fn as_str(self) -> &'static str {
        match self {
            Self::Explore => "explore",
            Self::Edit => "edit",
            Self::Verify => "verify",
            Self::Git => "git",
            Self::Delegate => "delegate",
            Self::Plan => "plan",
        }
    }

    fn running_stage_label(self) -> &'static str {
        match self {
            Self::Explore => "正在排查代码与上下文",
            Self::Edit => "正在修改文件",
            Self::Verify => "正在执行验证",
            Self::Git => "正在执行 Git / 发布操作",
            Self::Delegate => "正在调用工具 / 外部任务",
            Self::Plan => "正在更新执行计划",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ToolStatus {
    Running,
    Done,
    Failed,
}

impl ToolStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Done => "done",
            Self::Failed => "failed",
        }
    }
}

#[derive(Clone, Debug)]
struct ToolRecord {
    id: String,
    tool_name: String,
    category: Category,
    title: String,
    target_hint: String,
    input_preview: String,
    result_preview: String,
    outcome: String,
    status: ToolStatus,
    started_at: f64,
    ended_at: Option<f64>,
}

#[derive(Debug)]
pub struct LiveTrace {
    turn_id: String,
    tools: Vec<ToolRecord>,
    index_by_id: HashMap<String, usize>,
    stream_index_to_id: HashMap<u64, String>,
    stream_partial_json: HashMap<u64, String>,
    thought_blocks: HashMap<String, String>,
    active_thought_key: Option<String>,
    thought_summary: String,
    in_thinking_block: bool,
    has_text_output: bool,
    dirty: bool,
    last_emit_ms: f64,
    last_phase: &'static str,
}

impl LiveTrace {
    pub fn new(turn_id: impl Into<String>) -> Self {
        Self {
            turn_id: turn_id.into(),
            tools: Vec::new(),
            index_by_id: HashMap::new(),
            stream_index_to_id: HashMap::new(),
            stream_partial_json: HashMap::new(),
            thought_blocks: HashMap::new(),
            active_thought_key: None,
            thought_summary: String::new(),
            in_thinking_block: false,
            has_text_output: false,
            dirty: false,
            last_emit_ms: 0.0,
            last_phase: "starting",
        }
    }

    /// Observe a single native chat frame. Returns `Some(turn_progress)` when
    /// clients should update their live execution progress view.
    pub fn observe(&mut self, event: &Value, now_ms: f64) -> Option<Value> {
        if has_parent_tool_use(event) {
            return None;
        }
        let kind = event.get("type").and_then(Value::as_str)?;
        let mut structural = false;
        let mut delta_updated = false;

        match kind {
            "stream_event" => {
                let inner = event.get("event")?;
                let inner_type = inner.get("type").and_then(Value::as_str).unwrap_or("");
                match inner_type {
                    "content_block_start" => {
                        let block = inner.get("content_block")?;
                        let block_type = block.get("type").and_then(Value::as_str).unwrap_or("");
                        let index = inner.get("index").and_then(Value::as_u64).unwrap_or(0);
                        match block_type {
                            "thinking" | "redacted_thinking" => {
                                self.in_thinking_block = true;
                                self.active_thought_key = Some(format!("stream:{index}"));
                                structural = true;
                            }
                            "text" => {
                                self.in_thinking_block = false;
                            }
                            "tool_use" => {
                                self.in_thinking_block = false;
                                let id = block
                                    .get("id")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_owned();
                                let name =
                                    block.get("name").and_then(Value::as_str).unwrap_or("Tool");
                                if !id.is_empty() && !is_thinking_tool_name(name) {
                                    self.stream_index_to_id.insert(index, id.clone());
                                    self.stream_partial_json.insert(index, String::new());
                                    let input = block.get("input").filter(|v| v.is_object());
                                    if self.upsert_tool(&id, name, input, now_ms) {
                                        structural = true;
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    "content_block_delta" => {
                        let delta = inner.get("delta")?;
                        let delta_type = delta.get("type").and_then(Value::as_str).unwrap_or("");
                        let index = inner.get("index").and_then(Value::as_u64).unwrap_or(0);
                        match delta_type {
                            "thinking_delta" => {
                                if let Some(chunk) = delta.get("thinking").and_then(Value::as_str) {
                                    if !chunk.is_empty() {
                                        self.in_thinking_block = true;
                                        let key = self
                                            .active_thought_key
                                            .clone()
                                            .unwrap_or_else(|| format!("stream:{index}"));
                                        if self.push_thought(&key, chunk, false) {
                                            delta_updated = true;
                                        }
                                    }
                                }
                            }
                            "input_json_delta" => {
                                if let Some(chunk) =
                                    delta.get("partial_json").and_then(Value::as_str)
                                {
                                    if let Some(buf) = self.stream_partial_json.get_mut(&index) {
                                        if buf.len() + chunk.len() <= 32_768 {
                                            buf.push_str(chunk);
                                        }
                                    }
                                }
                            }
                            "text_delta"
                                if delta
                                    .get("text")
                                    .and_then(Value::as_str)
                                    .is_some_and(|t| !t.trim().is_empty()) =>
                            {
                                let was_output = self.has_text_output;
                                self.in_thinking_block = false;
                                self.has_text_output = true;
                                if !was_output && !self.tools.is_empty() {
                                    structural = true;
                                }
                            }
                            _ => {}
                        }
                    }
                    "content_block_stop" => {
                        let index = inner.get("index").and_then(Value::as_u64).unwrap_or(0);
                        if let Some(id) = self.stream_index_to_id.remove(&index) {
                            if let Some(raw) = self.stream_partial_json.remove(&index) {
                                if let Ok(parsed) = serde_json::from_str::<Value>(&raw) {
                                    if parsed.is_object() {
                                        let name = self
                                            .index_by_id
                                            .get(&id)
                                            .and_then(|&idx| self.tools.get(idx))
                                            .map(|t| t.tool_name.clone())
                                            .unwrap_or_else(|| "Tool".to_string());
                                        if self.upsert_tool(&id, &name, Some(&parsed), now_ms) {
                                            structural = true;
                                        }
                                    }
                                }
                            }
                        }
                        if self.in_thinking_block {
                            self.in_thinking_block = false;
                        }
                    }
                    _ => {}
                }
            }
            "assistant" => {
                if let Some(blocks) = event
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .and_then(Value::as_array)
                {
                    for (idx, block) in blocks.iter().enumerate() {
                        match block.get("type").and_then(Value::as_str) {
                            Some("thinking") => {
                                let text = block
                                    .get("thinking")
                                    .or_else(|| block.get("text"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("");
                                if !text.is_empty()
                                    && self.push_thought(&format!("assistant:{idx}"), text, true)
                                {
                                    delta_updated = true;
                                }
                            }
                            Some("text") => {
                                if block
                                    .get("text")
                                    .and_then(Value::as_str)
                                    .is_some_and(|t| !t.trim().is_empty())
                                {
                                    let was_output = self.has_text_output;
                                    self.in_thinking_block = false;
                                    self.has_text_output = true;
                                    if !was_output && !self.tools.is_empty() {
                                        structural = true;
                                    }
                                }
                            }
                            Some("tool_use") => {
                                self.in_thinking_block = false;
                                let id = block.get("id").and_then(Value::as_str).unwrap_or("");
                                let name =
                                    block.get("name").and_then(Value::as_str).unwrap_or("Tool");
                                if is_thinking_tool_name(name) {
                                    if let Some(text) = block
                                        .get("input")
                                        .and_then(|i| i.get("text"))
                                        .and_then(Value::as_str)
                                    {
                                        if self.push_thought(id, text, true) {
                                            delta_updated = true;
                                        }
                                    }
                                    continue;
                                }
                                if !id.is_empty() {
                                    let input = block.get("input").filter(|v| v.is_object());
                                    if self.upsert_tool(id, name, input, now_ms) {
                                        structural = true;
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            "user" => {
                if let Some(blocks) = event
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .and_then(Value::as_array)
                {
                    for block in blocks {
                        if block.get("type").and_then(Value::as_str) != Some("tool_result") {
                            continue;
                        }
                        let id = block
                            .get("tool_use_id")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        if id.is_empty() {
                            continue;
                        }
                        let is_error = block.get("is_error") == Some(&Value::Bool(true));
                        let text = extract_result_text(block.get("content"));
                        if self.settle_tool(id, &text, is_error, now_ms) {
                            structural = true;
                        }
                    }
                }
            }
            "reasoning" => {
                let text = event.get("text").and_then(Value::as_str).unwrap_or("");
                if !text.is_empty() {
                    self.in_thinking_block = true;
                    let key = event
                        .get("id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("reasoning")
                        .to_owned();
                    let snapshot = event.get("snapshot") == Some(&Value::Bool(true));
                    if self.push_thought(&key, text, snapshot) {
                        delta_updated = true;
                    }
                }
            }
            "part_delta" => {
                if let Some(delta) = event.get("delta") {
                    match delta.get("type").and_then(Value::as_str) {
                        Some("reasoning") => {
                            if let Some(text) = delta.get("text").and_then(Value::as_str) {
                                if !text.is_empty() {
                                    self.in_thinking_block = true;
                                    if self.push_thought("sidecar:reasoning", text, false) {
                                        delta_updated = true;
                                    }
                                }
                            }
                        }
                        Some("text") => {
                            if delta
                                .get("text")
                                .and_then(Value::as_str)
                                .is_some_and(|t| !t.trim().is_empty())
                            {
                                let was_output = self.has_text_output;
                                self.in_thinking_block = false;
                                self.has_text_output = true;
                                if !was_output && !self.tools.is_empty() {
                                    structural = true;
                                }
                            }
                        }
                        Some("tool") => {
                            if let (Some(id), Some(name)) = (
                                delta.get("toolId").and_then(Value::as_str),
                                delta
                                    .get("tool")
                                    .and_then(|t| t.get("name"))
                                    .and_then(Value::as_str),
                            ) {
                                if !id.is_empty() && !is_thinking_tool_name(name) {
                                    self.in_thinking_block = false;
                                    if self.upsert_tool(id, name, None, now_ms) {
                                        structural = true;
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            "command_output" => {
                let id = event
                    .get("tool_use_id")
                    .or_else(|| event.get("id"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let chunk = event
                    .get("delta")
                    .or_else(|| event.get("text"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if !id.is_empty() && !chunk.is_empty() && self.update_running_output(id, chunk) {
                    delta_updated = true;
                }
            }
            _ => return None,
        }

        let current_phase = self.current_phase().0;
        if current_phase != self.last_phase {
            structural = true;
        }
        if delta_updated {
            self.dirty = true;
        }

        if !structural && !self.dirty {
            return None;
        }
        if !structural && (now_ms - self.last_emit_ms) < DELTA_EMIT_INTERVAL_MS {
            return None;
        }
        let snapshot = self.snapshot(now_ms)?;
        self.dirty = false;
        self.last_emit_ms = now_ms;
        self.last_phase = current_phase;
        Some(snapshot)
    }

    pub fn explain_context(&self) -> Value {
        let (phase, stage_label) = self.current_phase();
        let visible_tools: Vec<&ToolRecord> = self
            .tools
            .iter()
            .filter(|t| t.category != Category::Plan)
            .collect();
        let total_tools = visible_tools.len();
        let running_tools = visible_tools
            .iter()
            .filter(|t| t.status == ToolStatus::Running)
            .count();
        let failed_tools = visible_tools
            .iter()
            .filter(|t| t.status == ToolStatus::Failed)
            .count();
        let recent_start = visible_tools.len().saturating_sub(18);
        let steps: Vec<Value> = visible_tools[recent_start..]
            .iter()
            .enumerate()
            .map(|(offset, t)| {
                let mut item = json!({
                    "seq": recent_start + offset + 1,
                    "toolName": t.tool_name,
                    "category": t.category.as_str(),
                    "title": t.title,
                    "status": t.status.as_str(),
                    "outcome": t.outcome,
                    "inputPreview": t.input_preview,
                    "resultPreview": t.result_preview,
                });
                if let Some(ended) = t.ended_at {
                    if ended >= t.started_at {
                        item["durationMs"] = json!((ended - t.started_at).round() as u64);
                    }
                }
                item
            })
            .collect();
        let raw_thought = self
            .active_thought_key
            .as_deref()
            .and_then(|k| self.thought_blocks.get(k))
            .map(|s| truncate_tail_chars(s, 900))
            .unwrap_or_else(|| self.thought_summary.clone());
        json!({
            "turnId": self.turn_id,
            "phase": phase,
            "stageLabel": stage_label,
            "totalTools": total_tools,
            "runningTools": running_tools,
            "failedTools": failed_tools,
            "thoughtSummary": self.thought_summary,
            "thoughtDetail": raw_thought,
            "steps": steps,
        })
    }

    /// Settle any open thinking/tool state at turn end and produce a final
    /// `turnProgress` snapshot suitable for durable persistence.
    pub fn settled_snapshot(&mut self, now_ms: f64, failed_turn: bool) -> Option<Value> {
        self.in_thinking_block = false;
        for tool in &mut self.tools {
            if tool.status == ToolStatus::Running {
                tool.status = if failed_turn {
                    ToolStatus::Failed
                } else {
                    ToolStatus::Done
                };
                if tool.ended_at.is_none() {
                    tool.ended_at = Some(now_ms);
                }
                if failed_turn && tool.outcome.is_empty() {
                    tool.outcome = "已中断".to_string();
                }
            }
        }
        self.snapshot(now_ms)
    }

    pub fn snapshot(&self, _now_ms: f64) -> Option<Value> {
        let visible_tools: Vec<&ToolRecord> = self
            .tools
            .iter()
            .filter(|t| t.category != Category::Plan)
            .collect();
        if visible_tools.is_empty() && self.thought_summary.is_empty() {
            return None;
        }

        let (phase, stage_label) = self.current_phase();
        let total_tools = visible_tools.len();
        let running_tools = visible_tools
            .iter()
            .filter(|t| t.status == ToolStatus::Running)
            .count();
        let failed_tools = visible_tools
            .iter()
            .filter(|t| t.status == ToolStatus::Failed)
            .count();
        let completed_tools = total_tools.saturating_sub(running_tools);

        let active_summary = visible_tools
            .iter()
            .rev()
            .find(|t| t.status == ToolStatus::Running)
            .map(|t| {
                if !t.outcome.is_empty() {
                    format!("{} · {}", t.title, t.outcome)
                } else {
                    t.title.clone()
                }
            })
            .or_else(|| {
                if self.in_thinking_block && !self.thought_summary.is_empty() {
                    Some(truncate_chars(&self.thought_summary, 96))
                } else {
                    visible_tools.last().map(|t| {
                        if !t.outcome.is_empty() {
                            format!("{} → {}", t.title, t.outcome)
                        } else {
                            t.title.clone()
                        }
                    })
                }
            })
            .unwrap_or_default();

        let entries = build_grouped_entries(&visible_tools);

        Some(json!({
            "type": "turn_progress",
            "turnId": self.turn_id,
            "phase": phase,
            "stageLabel": stage_label,
            "totalTools": total_tools,
            "completedTools": completed_tools,
            "runningTools": running_tools,
            "failedTools": failed_tools,
            "thought": self.thought_summary,
            "activeSummary": active_summary,
            "entries": entries,
        }))
    }

    fn current_phase(&self) -> (&'static str, &'static str) {
        if let Some(running) = self
            .tools
            .iter()
            .rev()
            .find(|t| t.status == ToolStatus::Running && t.category != Category::Plan)
        {
            return (
                running.category.as_str(),
                running.category.running_stage_label(),
            );
        }
        if self.has_text_output {
            return ("output", "正在整理输出");
        }
        if self.in_thinking_block {
            if self.tools.is_empty() {
                return ("thinking", "正在分析与规划");
            }
            return ("thinking", "正在分析结果，规划下一步");
        }
        if !self.tools.is_empty() {
            return ("waiting", "正在分析结果，准备下一步");
        }
        if !self.thought_summary.is_empty() {
            return ("thinking", "正在思考");
        }
        ("starting", "正在启动")
    }

    fn push_thought(&mut self, key: &str, text: &str, snapshot: bool) -> bool {
        let entry = self.thought_blocks.entry(key.to_owned()).or_default();
        if snapshot {
            let trimmed = truncate_tail_bytes(text, MAX_THOUGHT_BUFFER_BYTES);
            if *entry == trimmed {
                return false;
            }
            *entry = trimmed;
        } else {
            entry.push_str(text);
            if entry.len() > MAX_THOUGHT_BUFFER_BYTES {
                *entry = truncate_tail_bytes(entry, MAX_THOUGHT_BUFFER_BYTES);
            }
        }
        self.active_thought_key = Some(key.to_owned());
        let summary = extract_thought_summary(entry);
        if summary.is_empty() || summary == self.thought_summary {
            return false;
        }
        self.thought_summary = summary;
        true
    }

    fn upsert_tool(&mut self, id: &str, name: &str, input: Option<&Value>, now_ms: f64) -> bool {
        let (category, title, target_hint) = describe_tool(name, input);
        let input_preview = input.map(summarize_raw_input).unwrap_or_default();
        if let Some(&idx) = self.index_by_id.get(id) {
            if let Some(existing) = self.tools.get_mut(idx) {
                let mut changed = false;
                if !title.is_empty() && existing.title != title {
                    existing.title = title;
                    changed = true;
                }
                if existing.category != category && input.is_some() {
                    existing.category = category;
                    changed = true;
                }
                if !target_hint.is_empty() && existing.target_hint != target_hint {
                    existing.target_hint = target_hint;
                    changed = true;
                }
                if !input_preview.is_empty() {
                    existing.input_preview = input_preview;
                }
                return changed;
            }
        }
        if self.tools.len() >= MAX_STORED_TOOLS {
            return false;
        }
        let idx = self.tools.len();
        self.tools.push(ToolRecord {
            id: id.to_owned(),
            tool_name: name.to_owned(),
            category,
            title,
            target_hint,
            input_preview,
            result_preview: String::new(),
            outcome: String::new(),
            status: ToolStatus::Running,
            started_at: now_ms,
            ended_at: None,
        });
        self.index_by_id.insert(id.to_owned(), idx);
        true
    }

    fn update_running_output(&mut self, id: &str, chunk: &str) -> bool {
        let Some(&idx) = self.index_by_id.get(id) else {
            return false;
        };
        let Some(tool) = self.tools.get_mut(idx) else {
            return false;
        };
        if tool.status != ToolStatus::Running {
            return false;
        }
        let line = last_meaningful_line(chunk);
        if line.is_empty() {
            return false;
        }
        let preview = truncate_chars(&line, 64);
        if tool.outcome == preview {
            return false;
        }
        tool.outcome = preview;
        true
    }

    fn settle_tool(&mut self, id: &str, result_text: &str, is_error: bool, now_ms: f64) -> bool {
        let Some(&idx) = self.index_by_id.get(id) else {
            return false;
        };
        let Some(tool) = self.tools.get_mut(idx) else {
            return false;
        };
        let exit_nonzero = extract_exit_code(result_text).is_some_and(|code| code != 0);
        let failed = is_error || exit_nonzero;
        let next_status = if failed {
            ToolStatus::Failed
        } else {
            ToolStatus::Done
        };
        let outcome = extract_outcome(&tool.tool_name, tool.category, result_text, failed);
        let changed =
            tool.status != next_status || tool.outcome != outcome || tool.ended_at.is_none();
        tool.status = next_status;
        tool.outcome = outcome;
        tool.result_preview = truncate_chars(result_text.trim(), 420);
        if tool.ended_at.is_none() {
            tool.ended_at = Some(now_ms);
        }
        changed
    }
}

fn build_history_trace(tools: &[Value], content: &str, turn_id: &str) -> LiveTrace {
    let mut trace = LiveTrace::new(turn_id);
    for (idx, tool) in tools.iter().enumerate() {
        let id = tool
            .get("id")
            .or_else(|| tool.get("tool_use_id"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("hist_{idx}"));
        let name = tool.get("name").and_then(Value::as_str).unwrap_or("Tool");
        let input = tool.get("input").filter(|v| v.is_object());
        let started_at = tool.get("startedAt").and_then(Value::as_f64).unwrap_or(0.0);
        if is_thinking_tool_name(name) {
            if let Some(text) = input.and_then(|v| v.get("text")).and_then(Value::as_str) {
                trace.push_thought(&id, text, true);
            }
            continue;
        }
        trace.upsert_tool(&id, name, input, started_at);
        let is_error = tool.get("is_error") == Some(&Value::Bool(true))
            || tool.get("isError") == Some(&Value::Bool(true));
        let result_text = extract_result_text(tool.get("result"));
        let ended_at = tool
            .get("endedAt")
            .and_then(Value::as_f64)
            .unwrap_or(started_at);
        trace.settle_tool(&id, &result_text, is_error, ended_at);
    }
    if !content.trim().is_empty() {
        trace.has_text_output = true;
    }
    trace
}

/// Build a `turnProgress` summary snapshot from persisted history tools so
/// historical assistant turns keep their settled progress card across reloads.
pub fn turn_progress_from_history_tools(
    tools: &[Value],
    content: &str,
    turn_id: &str,
) -> Option<Value> {
    if tools.is_empty() {
        return None;
    }
    build_history_trace(tools, content, turn_id).snapshot(0.0)
}

/// Build an explain-progress context from persisted history tools when the
/// user asks to explain a completed assistant turn.
pub fn explain_context_from_history_tools(tools: &[Value], content: &str) -> Value {
    let trace = build_history_trace(tools, content, "history");
    let mut ctx = trace.explain_context();
    if !content.trim().is_empty() {
        let limit = if tools.is_empty() { 1500 } else { 500 };
        ctx["replyPreview"] = json!(truncate_chars(content.trim(), limit));
    }
    ctx
}

fn summarize_raw_input(input: &Value) -> String {
    if let Some(obj) = input.as_object() {
        if let Some(cmd) = first_str(obj, &["command", "CommandLine", "cmd"]) {
            return truncate_chars(cmd, 360);
        }
        if let Some(path) = first_str(
            obj,
            &["file_path", "path", "Path", "TargetFile", "AbsolutePath"],
        ) {
            if let Some(query) = first_str(obj, &["pattern", "Query", "query"]) {
                return truncate_chars(&format!("{query} in {path}"), 240);
            }
            return truncate_chars(path, 240);
        }
        if let Some(prompt) = first_str(
            obj,
            &[
                "description",
                "toolSummary",
                "prompt",
                "Prompt",
                "query",
                "Query",
                "url",
            ],
        ) {
            return truncate_chars(prompt, 320);
        }
    }
    truncate_chars(&input.to_string(), 280)
}

fn truncate_tail_chars(s: &str, max_chars: usize) -> String {
    let total = s.chars().count();
    if total <= max_chars {
        return s.to_owned();
    }
    s.chars().skip(total - max_chars).collect()
}

fn has_parent_tool_use(event: &Value) -> bool {
    match event.get("parent_tool_use_id") {
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(Value::Null) | None => false,
        Some(_) => true,
    }
}

fn is_thinking_tool_name(name: &str) -> bool {
    name.eq_ignore_ascii_case("thinking") || name.eq_ignore_ascii_case("reasoning")
}

fn canonical_tool_key(name: &str) -> (&str, Option<&str>) {
    let trimmed = name.trim();
    if let Some(rest) = trimmed.strip_prefix("mcp__") {
        if let Some((server, tool)) = rest.split_once("__") {
            return (tool, Some(server));
        }
    }
    (trimmed, None)
}

fn describe_tool(name: &str, input: Option<&Value>) -> (Category, String, String) {
    let (base, mcp_server) = canonical_tool_key(name);
    let lower = base.to_ascii_lowercase();
    let obj = input.and_then(Value::as_object);

    if matches!(
        lower.as_str(),
        "update_steps"
            | "todowrite"
            | "todo_write"
            | "update_plan"
            | "todo_list"
            | "taskcreate"
            | "taskupdate"
    ) {
        return (Category::Plan, "更新执行步骤".into(), String::new());
    }

    if let Some(server) = mcp_server {
        let hint = obj
            .and_then(|m| {
                first_str(
                    m,
                    &[
                        "summary",
                        "description",
                        "title",
                        "query",
                        "session",
                        "sessionId",
                        "target",
                        "url",
                        "path",
                    ],
                )
            })
            .unwrap_or("");
        let label = if hint.is_empty() {
            format!("调用 {server} · {base}")
        } else {
            format!("调用 {base} · {}", truncate_chars(hint, 48))
        };
        return (Category::Delegate, label, server.to_owned());
    }

    match lower.as_str() {
        "read" | "read_file" | "view_file" | "view_file_outline" | "view_code_item" => {
            let path = obj
                .and_then(|m| {
                    first_str(
                        m,
                        &["file_path", "path", "Path", "AbsolutePath", "TargetFile"],
                    )
                })
                .unwrap_or("");
            let short = short_path(path);
            let title = if short.is_empty() {
                "读取文件".into()
            } else {
                format!("读取 {short}")
            };
            (Category::Explore, title, short)
        }
        "grep" | "grep_search" | "search" => {
            let query = obj
                .and_then(|m| first_str(m, &["pattern", "Query", "query"]))
                .unwrap_or("");
            let title = if query.is_empty() {
                "搜索代码".into()
            } else {
                format!("搜索 \"{}\"", truncate_chars(query, 36))
            };
            (Category::Explore, title, truncate_chars(query, 24))
        }
        "glob" | "find_by_name" | "list_dir" | "ls" => {
            let target = obj
                .and_then(|m| {
                    first_str(
                        m,
                        &[
                            "pattern",
                            "Pattern",
                            "DirectoryPath",
                            "SearchPath",
                            "path",
                            "Path",
                        ],
                    )
                })
                .unwrap_or("");
            let short = short_path(target);
            let title = if short.is_empty() {
                "查找文件".into()
            } else {
                format!("查找 {short}")
            };
            (Category::Explore, title, short)
        }
        "edit"
        | "edit_file"
        | "multiedit"
        | "replace_file_content"
        | "multi_replace_file_content"
        | "apply_patch"
        | "filechange"
        | "file_change" => {
            let path = obj
                .and_then(|m| {
                    first_str(
                        m,
                        &["file_path", "path", "Path", "TargetFile", "AbsolutePath"],
                    )
                })
                .unwrap_or("");
            let short = short_path(path);
            let title = if short.is_empty() {
                "修改文件".into()
            } else {
                format!("修改 {short}")
            };
            (Category::Edit, title, short)
        }
        "write" | "write_file" | "write_to_file" => {
            let path = obj
                .and_then(|m| {
                    first_str(
                        m,
                        &["file_path", "path", "Path", "TargetFile", "AbsolutePath"],
                    )
                })
                .unwrap_or("");
            let short = short_path(path);
            let title = if short.is_empty() {
                "写入文件".into()
            } else {
                format!("写入 {short}")
            };
            (Category::Edit, title, short)
        }
        "bash" | "run_command" | "host_run_command" | "shell" | "exec" | "commandexecution" => {
            let cmd = obj
                .and_then(|m| first_str(m, &["command", "CommandLine", "cmd"]))
                .unwrap_or("");
            let hint = obj.and_then(|m| first_str(m, &["toolSummary", "description"]));
            let (cat, title) = classify_command(cmd, hint);
            let target = short_command_target(cmd);
            (cat, title, target)
        }
        "webfetch" | "websearch" | "search_web" | "web_search" => {
            let target = obj
                .and_then(|m| first_str(m, &["query", "Query", "url", "Url"]))
                .unwrap_or("");
            let title = if target.is_empty() {
                "检索网络信息".into()
            } else {
                format!("检索 {}", truncate_chars(target, 48))
            };
            (Category::Explore, title, truncate_chars(target, 28))
        }
        "agent" | "task" | "invoke_subagent" | "run_workflow" => {
            let desc = obj
                .and_then(|m| {
                    first_str(
                        m,
                        &["description", "Role", "Description", "prompt", "Prompt"],
                    )
                })
                .unwrap_or("");
            let title = if desc.is_empty() {
                "执行子任务".into()
            } else {
                format!("子任务 · {}", truncate_chars(desc, 48))
            };
            (Category::Delegate, title, String::new())
        }
        _ => {
            let hint = obj
                .and_then(|m| {
                    first_str(
                        m,
                        &[
                            "toolSummary",
                            "description",
                            "command",
                            "CommandLine",
                            "file_path",
                            "path",
                            "Path",
                            "query",
                            "url",
                        ],
                    )
                })
                .unwrap_or("");
            let title = if hint.is_empty() {
                format!("执行 {base}")
            } else {
                format!("{base} · {}", truncate_chars(hint, 48))
            };
            (Category::Delegate, title, String::new())
        }
    }
}

fn classify_command(raw_cmd: &str, hint: Option<&str>) -> (Category, String) {
    let trimmed = raw_cmd.trim();
    let lower = trimmed.to_ascii_lowercase();
    let clean_hint = hint
        .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|s| !s.is_empty() && !looks_like_raw_script(s));

    let category = detect_command_category(trimmed, &lower);

    if let Some(summary) = clean_hint {
        return (category, truncate_chars(&summary, 64));
    }
    if trimmed.is_empty() {
        return (category, "执行命令".into());
    }

    // Inline script detection (python3 - <<'PY', node -e, bash -c, etc.)
    if looks_like_inline_script(trimmed, &lower) {
        if let Some(cap) = RE_API_PATH.captures(trimmed) {
            let api = cap.get(1).map(|m| m.as_str()).unwrap_or("/api");
            let verb =
                if lower.contains("post") || lower.contains("delete") || lower.contains("put") {
                    "调用接口"
                } else {
                    "探测接口"
                };
            return (category, format!("{verb} {api}"));
        }
        if let Some(comment) = extract_script_comment(trimmed) {
            return (category, truncate_chars(&comment, 60));
        }
        let runtime = if lower.contains("python") {
            "Python"
        } else if lower.contains("node") {
            "Node"
        } else {
            "Shell"
        };
        let label = match category {
            Category::Verify => format!("运行 {runtime} 校验脚本"),
            Category::Git => format!("运行 {runtime} 发布脚本"),
            Category::Explore => format!("运行 {runtime} 查询脚本"),
            _ => format!("运行 {runtime} 脚本"),
        };
        return (category, label);
    }

    // Cargo commands
    if let Some(cap) = RE_CARGO_TARGET.captures(trimmed) {
        let sub = cap.get(1).map(|m| m.as_str()).unwrap_or("test");
        let rest = cap.get(2).map(|m| m.as_str().trim()).unwrap_or("");
        let target = extract_cargo_filter(rest);
        let action = match sub {
            "test" => "运行 Rust 测试",
            "check" => "Rust 编译检查",
            "build" => "构建 Rust 产物",
            "clippy" => "Rust Clippy 检查",
            _ => "运行 Cargo 命令",
        };
        return (
            Category::Verify,
            if target.is_empty() {
                action.into()
            } else {
                format!("{action} ({target})")
            },
        );
    }

    // Node / JS / Flutter / Python test & build commands
    if lower.contains("flutter test") {
        return (Category::Verify, "运行 Flutter 测试".into());
    }
    if lower.contains("flutter analyze") {
        return (Category::Verify, "运行 Flutter 静态检查".into());
    }
    if lower.contains("flutter build") {
        return (Category::Verify, "构建 Flutter 应用".into());
    }
    if lower.contains("node --test") || lower.contains("npm test") || lower.contains("npm run test")
    {
        let target = extract_test_file_hint(trimmed);
        return (
            Category::Verify,
            if target.is_empty() {
                "运行测试套件".into()
            } else {
                format!("运行测试 ({target})")
            },
        );
    }
    if lower.contains("pytest") || lower.contains("vitest") || lower.contains("jest") {
        return (Category::Verify, "运行测试套件".into());
    }
    if lower.contains("npm run build") || lower.contains("tsc") || lower.contains("vite build") {
        return (Category::Verify, "执行前端构建/类型检查".into());
    }
    if lower.contains("check-source-line-budget") {
        return (Category::Verify, "检查源码行数预算".into());
    }

    // Git / GitHub CLI commands
    if lower.contains("gh release") {
        return (Category::Git, "执行 GitHub Release 发布".into());
    }
    if lower.contains("gh pr") {
        return (Category::Git, "操作 GitHub Pull Request".into());
    }
    let core = strip_shell_prefix(trimmed);
    let core_lower = core.to_ascii_lowercase();
    if core_lower.starts_with("git ") {
        let sub = core.split_whitespace().nth(1).unwrap_or("");
        let label = match sub {
            "push" => "推送代码到远端 (git push)",
            "commit" => "提交代码变更 (git commit)",
            "merge" => "合并分支 (git merge)",
            "rebase" => "变基同步 (git rebase)",
            "tag" => "处理 Git 标签 (git tag)",
            "status" => "检查 Git 工作区状态",
            "diff" => "查看 Git 变更差异",
            "log" => "查看 Git 提交历史",
            "branch" | "rev-parse" | "show" => "查看 Git 分支/提交信息",
            _ => "",
        };
        if !label.is_empty() {
            return (category, label.into());
        }
    }

    // HTTP curl/wget
    if core_lower.starts_with("curl ") || core_lower.starts_with("wget ") {
        if let Some(cap) = RE_API_PATH.captures(trimmed) {
            let api = cap.get(1).map(|m| m.as_str()).unwrap_or("/api");
            return (category, format!("请求接口 {api}"));
        }
        return (category, "发起网络请求验证".into());
    }

    // Search / listing commands
    if core_lower.starts_with("rg ") || core_lower.starts_with("grep ") {
        return (
            Category::Explore,
            format!("检索文本 · {}", truncate_chars(core, 44)),
        );
    }
    if core_lower.starts_with("ls ") || core_lower == "ls" || core_lower.starts_with("find ") {
        return (
            Category::Explore,
            format!("查看目录 · {}", truncate_chars(core, 44)),
        );
    }

    let single_line = core.lines().next().unwrap_or(core).trim();
    (category, truncate_chars(single_line, 60))
}

fn detect_command_category(trimmed: &str, lower: &str) -> Category {
    if lower.contains("git push")
        || lower.contains("git commit")
        || lower.contains("git merge")
        || lower.contains("git rebase")
        || lower.contains("git tag")
        || lower.contains("gh release")
        || lower.contains("gh pr")
        || lower.contains("npm publish")
    {
        return Category::Git;
    }
    if lower.contains("cargo test")
        || lower.contains("cargo check")
        || lower.contains("cargo build")
        || lower.contains("cargo clippy")
        || lower.contains("npm test")
        || lower.contains("npm run test")
        || lower.contains("npm run build")
        || lower.contains("npm run lint")
        || lower.contains("node --test")
        || lower.contains("flutter test")
        || lower.contains("flutter analyze")
        || lower.contains("flutter build")
        || lower.contains("pytest")
        || lower.contains("vitest")
        || lower.contains("jest")
        || lower.contains("tsc ")
        || lower.contains("check-source-line-budget")
        || lower.contains("curl ")
        || RE_API_PATH.is_match(trimmed)
    {
        return Category::Verify;
    }
    let core = strip_shell_prefix(trimmed).to_ascii_lowercase();
    if core.starts_with("ls")
        || core.starts_with("rg ")
        || core.starts_with("grep ")
        || core.starts_with("find ")
        || core.starts_with("cat ")
        || core.starts_with("head ")
        || core.starts_with("tail ")
        || core.starts_with("wc ")
        || core.starts_with("pwd")
        || core.starts_with("git status")
        || core.starts_with("git log")
        || core.starts_with("git diff")
        || core.starts_with("git branch")
        || core.starts_with("git show")
        || core.starts_with("git rev-parse")
    {
        return Category::Explore;
    }
    Category::Delegate
}

fn looks_like_inline_script(raw: &str, lower: &str) -> bool {
    raw.contains("<<")
        || raw.lines().count() >= 3
        || lower.starts_with("python3 -c")
        || lower.starts_with("python -c")
        || lower.starts_with("node -e")
        || lower.starts_with("python3 - <<")
        || lower.starts_with("python - <<")
}

fn looks_like_raw_script(s: &str) -> bool {
    s.contains("<<'PY'") || s.contains("<<\"PY\"") || s.contains("import json")
}

fn extract_script_comment(raw: &str) -> Option<String> {
    for line in raw.lines().skip(1) {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix('#') {
            if rest.starts_with('!') {
                continue;
            }
            let text = rest.trim();
            if text.chars().count() >= 4 && !text.starts_with('-') && !text.starts_with('=') {
                return Some(text.to_owned());
            }
        }
        if let Some(rest) = trimmed.strip_prefix("//") {
            let text = rest.trim();
            if text.chars().count() >= 4 {
                return Some(text.to_owned());
            }
        }
    }
    None
}

fn extract_cargo_filter(rest: &str) -> String {
    let tokens: Vec<&str> = rest.split_whitespace().collect();
    let mut pkg = None;
    let mut filter = None;
    let mut i = 0;
    while i < tokens.len() {
        let t = tokens[i];
        if (t == "-p" || t == "--package" || t == "--test") && i + 1 < tokens.len() {
            pkg = Some(tokens[i + 1]);
            i += 2;
            continue;
        }
        if !t.starts_with('-') && filter.is_none() {
            filter = Some(t);
        }
        i += 1;
    }
    match (pkg, filter) {
        (Some(p), Some(f)) => truncate_chars(&format!("{p}::{f}"), 36),
        (Some(p), None) => truncate_chars(p, 32),
        (None, Some(f)) => truncate_chars(f, 32),
        (None, None) => String::new(),
    }
}

fn extract_test_file_hint(cmd: &str) -> String {
    for token in cmd.split_whitespace() {
        if token.contains("test-") || token.ends_with(".test.js") || token.ends_with("_test.dart") {
            return short_path(token);
        }
    }
    String::new()
}

fn strip_shell_prefix(cmd: &str) -> &str {
    let mut cur = cmd.trim();
    if let Some((_, rhs)) = cur.split_once("&&") {
        let lhs = cur[..cur.len() - rhs.len() - 2].trim();
        if lhs.starts_with("cd ") {
            cur = rhs.trim();
        }
    }
    while let Some((first, rest)) = cur.split_once(' ') {
        if first.contains('=') && !first.starts_with('-') && !first.starts_with('/') {
            cur = rest.trim_start();
        } else {
            break;
        }
    }
    cur
}

fn short_command_target(cmd: &str) -> String {
    if let Some(cap) = RE_API_PATH.captures(cmd) {
        return cap.get(1).map(|m| m.as_str()).unwrap_or("").to_owned();
    }
    let core = strip_shell_prefix(cmd);
    truncate_chars(core.lines().next().unwrap_or(core).trim(), 28)
}

fn extract_exit_code(text: &str) -> Option<i32> {
    RE_EXIT_CODE
        .captures(text)
        .and_then(|c| c.get(1))
        .and_then(|m| m.as_str().parse::<i32>().ok())
}

fn extract_outcome(tool_name: &str, category: Category, raw: &str, is_error: bool) -> String {
    let trimmed = raw.trim();
    if is_error {
        let exit = extract_exit_code(trimmed).filter(|&c| c != 0);
        let err_line = first_error_line(trimmed);
        return match (exit, err_line.is_empty()) {
            (Some(code), false) => format!("exit {code} · {}", truncate_chars(&err_line, 56)),
            (Some(code), true) => format!("exit {code}"),
            (None, false) => truncate_chars(&err_line, 64),
            (None, true) => "执行失败".into(),
        };
    }

    if trimmed.is_empty() {
        return match category {
            Category::Edit => "已更新".into(),
            Category::Verify => "通过".into(),
            _ => "完成".into(),
        };
    }

    // Rust test results
    if let Some(cap) = RE_RUST_TEST.captures(trimmed) {
        let status = cap.get(1).map(|m| m.as_str()).unwrap_or("ok");
        let passed = cap.get(2).map(|m| m.as_str()).unwrap_or("0");
        let failed = cap.get(3).map(|m| m.as_str()).unwrap_or("0");
        if status == "ok" && failed == "0" {
            return format!("{passed} passed");
        }
        return format!("{failed} failed · {passed} passed");
    }

    // Node test runner (# pass N / # fail M)
    if let Some(pass_cap) = RE_NODE_PASS.captures(trimmed) {
        let passed = pass_cap.get(1).map(|m| m.as_str()).unwrap_or("0");
        let failed = RE_NODE_FAIL
            .captures(trimmed)
            .and_then(|c| c.get(1))
            .map(|m| m.as_str())
            .unwrap_or("0");
        if failed == "0" {
            return format!("{passed} passed");
        }
        return format!("{failed} failed · {passed} passed");
    }

    // Flutter test results
    if trimmed.contains("All tests passed!") {
        if let Some(cap) = RE_FLUTTER_COUNTS.captures_iter(trimmed).last() {
            let passed = cap.get(1).map(|m| m.as_str()).unwrap_or("");
            if !passed.is_empty() {
                return format!("{passed} passed");
            }
        }
        return "全部测试通过".into();
    }

    // Generic passed / failed counts (pytest, jest, vitest)
    if category == Category::Verify {
        if let Some(cap) = RE_GENERIC_TESTS.captures(trimmed) {
            let passed = cap.get(1).map(|m| m.as_str()).unwrap_or("0");
            let failed = cap.get(2).map(|m| m.as_str());
            if let Some(f) = failed.filter(|&f| f != "0") {
                return format!("{f} failed · {passed} passed");
            }
            return format!("{passed} passed");
        }
        if let Some(cap) = RE_GENERIC_FAILED.captures(trimmed) {
            let failed = cap.get(1).map(|m| m.as_str()).unwrap_or("1");
            if failed != "0" {
                return format!("{failed} failed");
            }
        }
        if trimmed.contains("Finished `")
            || trimmed.contains("Finished dev")
            || trimmed.contains("Finished release")
        {
            return "编译通过".into();
        }
        if trimmed.contains("No issues found!") {
            return "无静态检查问题".into();
        }
    }

    // Git outcomes
    if category == Category::Git || trimmed.contains("Everything up-to-date") {
        if trimmed.contains("Everything up-to-date") {
            return "远端已是最新".into();
        }
        if let Some(cap) = RE_GIT_DIFFSTAT.captures(trimmed) {
            let files = cap.get(1).map(|m| m.as_str()).unwrap_or("0");
            return format!("{files} 个文件变更");
        }
        if trimmed.contains("nothing to commit") {
            return "工作区干净".into();
        }
    }

    // JSON API responses
    if trimmed.starts_with('{') {
        if let Ok(parsed) = serde_json::from_str::<Value>(trimmed) {
            if parsed.get("ok") == Some(&Value::Bool(true)) {
                return "返回 ok".into();
            }
            if parsed.get("ok") == Some(&Value::Bool(false)) {
                if let Some(err) = parsed.get("error").and_then(Value::as_str) {
                    return format!("返回错误: {}", truncate_chars(err, 48));
                }
                return "返回失败".into();
            }
            if let Some(status) = parsed.get("status").and_then(Value::as_str) {
                return format!("status: {}", truncate_chars(status, 36));
            }
        }
    }
    if let Some(cap) = RE_HTTP_STATUS.captures(trimmed) {
        let code = cap.get(1).map(|m| m.as_str()).unwrap_or("");
        return format!("HTTP {code}");
    }

    // Explore / file tools
    let lower_name = tool_name.to_ascii_lowercase();
    if matches!(lower_name.as_str(), "read" | "read_file" | "view_file") {
        if let Some(cap) = RE_SHOWING_LINES.captures(trimmed) {
            if let (Ok(a), Ok(b)) = (
                cap.get(1)
                    .map(|m| m.as_str())
                    .unwrap_or("0")
                    .parse::<usize>(),
                cap.get(2)
                    .map(|m| m.as_str())
                    .unwrap_or("0")
                    .parse::<usize>(),
            ) {
                if b >= a {
                    return format!("读取 {} 行", b - a + 1);
                }
            }
        }
        let lines = trimmed.lines().count();
        return format!("读取 {lines} 行");
    }
    if matches!(lower_name.as_str(), "grep" | "grep_search") {
        if trimmed.contains("No matches") || trimmed.contains("0 matches") {
            return "无匹配".into();
        }
        let lines = trimmed.lines().filter(|l| !l.trim().is_empty()).count();
        return format!("命中 {lines} 条");
    }
    if category == Category::Edit {
        return "已更新".into();
    }

    // Fallback: pick first meaningful output line (skip command header boilerplate)
    let line = first_meaningful_output_line(trimmed);
    if line.is_empty() {
        "完成".into()
    } else {
        truncate_chars(&line, 60)
    }
}

fn first_error_line(text: &str) -> String {
    let mut fallback = String::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("Command exited with code")
            || trimmed.eq_ignore_ascii_case("Command output:")
            || trimmed.starts_with("---")
        {
            continue;
        }
        if fallback.is_empty() {
            fallback = trimmed.to_owned();
        }
        let low = trimmed.to_ascii_lowercase();
        if low.contains("error")
            || low.contains("failed")
            || low.contains("panic")
            || low.contains("exception")
            || low.contains("assertion")
            || low.contains("fatal")
            || low.contains("cannot ")
            || low.contains("not found")
        {
            return trimmed.to_owned();
        }
    }
    fallback
}

fn first_meaningful_output_line(text: &str) -> String {
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("Command exited with code")
            || trimmed.eq_ignore_ascii_case("Command output:")
            || trimmed.starts_with("```")
        {
            continue;
        }
        return trimmed.to_owned();
    }
    String::new()
}

fn last_meaningful_line(text: &str) -> String {
    for line in text.lines().rev() {
        let trimmed = line.trim();
        if !trimmed.is_empty() && !trimmed.chars().all(|c| c == '-' || c == '=' || c == '.') {
            return trimmed.to_owned();
        }
    }
    String::new()
}

fn extract_result_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| item.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        Some(other) if !other.is_null() => other.to_string(),
        _ => String::new(),
    }
}

fn extract_thought_summary(raw: &str) -> String {
    let mut cleaned_lines: Vec<String> = Vec::new();
    let mut in_fence = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence || trimmed.is_empty() {
            continue;
        }
        let stripped = trimmed
            .trim_start_matches(['#', '-', '*', '>', ' '])
            .replace("**", "")
            .replace('`', "");
        let stripped = stripped.trim();
        if stripped.chars().count() < 4 {
            continue;
        }
        cleaned_lines.push(stripped.to_owned());
    }
    if cleaned_lines.is_empty() {
        return String::new();
    }
    // Prefer the most recent 1–2 concise lines so the user sees what the model
    // is thinking *right now* rather than stale opening thoughts.
    let tail_start = cleaned_lines.len().saturating_sub(2);
    let joined = cleaned_lines[tail_start..].join(" ");
    truncate_chars(&joined, 160)
}

fn build_grouped_entries(tools: &[&ToolRecord]) -> Vec<Value> {
    let mut entries: Vec<Value> = Vec::new();
    let mut i = 0;
    let mut group_seq = 0usize;

    while i < tools.len() {
        let tool = tools[i];
        // Collapse consecutive completed Explore calls into one readable group
        // so reading 8 files doesn't drown out edits and verifications.
        if tool.category == Category::Explore && tool.status == ToolStatus::Done {
            let start = i;
            let mut targets: Vec<&str> = Vec::new();
            let mut total_ms: f64 = 0.0;
            let mut has_duration = false;
            while i < tools.len()
                && tools[i].category == Category::Explore
                && tools[i].status == ToolStatus::Done
            {
                let t = tools[i];
                if !t.target_hint.is_empty() && !targets.contains(&t.target_hint.as_str()) {
                    targets.push(&t.target_hint);
                }
                if let Some(ended) = t.ended_at {
                    if ended >= t.started_at {
                        total_ms += ended - t.started_at;
                        has_duration = true;
                    }
                }
                i += 1;
            }
            let count = i - start;
            if count >= 2 {
                group_seq += 1;
                let detail = if targets.is_empty() {
                    String::new()
                } else {
                    let preview = targets
                        .iter()
                        .take(3)
                        .copied()
                        .collect::<Vec<_>>()
                        .join("、");
                    if targets.len() > 3 {
                        format!("{preview} 等")
                    } else {
                        preview
                    }
                };
                let mut item = json!({
                    "id": format!("g:{group_seq}"),
                    "kind": "group",
                    "category": "explore",
                    "title": format!("查阅与检索 ({count} 步)"),
                    "detail": detail,
                    "outcome": "",
                    "status": "done",
                    "count": count,
                });
                if has_duration {
                    item["durationMs"] = json!(total_ms.round() as u64);
                }
                entries.push(item);
                continue;
            }
            // Single explore step falls through and renders individually.
            i = start;
        }

        let mut item = json!({
            "id": tool.id,
            "kind": "tool",
            "category": tool.category.as_str(),
            "toolName": tool.tool_name,
            "title": tool.title,
            "detail": "",
            "outcome": tool.outcome,
            "status": tool.status.as_str(),
            "count": 1,
        });
        if tool.status == ToolStatus::Running {
            item["startedAt"] = json!(tool.started_at.round() as u64);
        } else if let Some(ended) = tool.ended_at {
            if ended >= tool.started_at {
                item["durationMs"] = json!((ended - tool.started_at).round() as u64);
            }
        }
        entries.push(item);
        i += 1;
    }

    if entries.len() > MAX_ENTRIES {
        entries.split_off(entries.len() - MAX_ENTRIES)
    } else {
        entries
    }
}

fn first_str<'a>(map: &'a serde_json::Map<String, Value>, keys: &[&str]) -> Option<&'a str> {
    for key in keys {
        if let Some(s) = map.get(*key).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed);
            }
        }
    }
    None
}

fn short_path(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches('"').trim_matches('\'');
    if trimmed.is_empty() {
        return String::new();
    }
    let parts: Vec<&str> = trimmed
        .split(['/', '\\'])
        .filter(|p| !p.is_empty())
        .collect();
    if parts.is_empty() {
        return truncate_chars(trimmed, 40);
    }
    if parts.len() >= 2 {
        truncate_chars(
            &format!("{}/{}", parts[parts.len() - 2], parts[parts.len() - 1]),
            44,
        )
    } else {
        truncate_chars(parts[0], 44)
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let collected: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{collected}…")
    } else {
        collected
    }
}

fn truncate_tail_bytes(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    let mut start = s.len() - max_bytes;
    while !s.is_char_boundary(start) {
        start += 1;
    }
    s[start..].to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_inline_python_api_probe_and_extracts_json_outcome() {
        let mut trace = LiveTrace::new("turn_1");
        let start = trace
            .observe(
                &json!({
                    "type": "assistant",
                    "message": {
                        "content": [{
                            "type": "tool_use",
                            "id": "t1",
                            "name": "run_command",
                            "input": {
                                "CommandLine": "python3 - <<'PY'\nimport json, os, urllib.request\nbase = os.environ.get('MULTICC_BASE_URL') or 'http://127.0.0.1:3456'\nreq = urllib.request.urlopen(base + '/api/sessions')\nprint(req.read().decode())\nPY"
                            }
                        }]
                    }
                }),
                1000.0,
            )
            .expect("progress emitted on tool start");

        assert_eq!(start["phase"], "verify");
        assert_eq!(start["stageLabel"], "正在执行验证");
        assert_eq!(start["entries"][0]["title"], "探测接口 /api/sessions");
        assert_eq!(start["entries"][0]["status"], "running");

        let done = trace
            .observe(
                &json!({
                    "type": "user",
                    "message": {
                        "content": [{
                            "type": "tool_result",
                            "tool_use_id": "t1",
                            "content": "{\"ok\": true, \"sessions\": []}",
                            "is_error": false
                        }]
                    }
                }),
                1420.0,
            )
            .expect("progress emitted on tool settle");

        assert_eq!(done["phase"], "waiting");
        assert_eq!(done["stageLabel"], "正在分析结果，准备下一步");
        assert_eq!(done["entries"][0]["status"], "done");
        assert_eq!(done["entries"][0]["outcome"], "返回 ok");
        assert_eq!(done["entries"][0]["durationMs"], 420);
    }

    #[test]
    fn groups_consecutive_explore_steps_and_keeps_verify_and_errors_individual() {
        let mut trace = LiveTrace::new("turn_2");
        for (idx, path) in ["/repo/a/foo.rs", "/repo/b/bar.rs", "/repo/c/baz.rs"]
            .iter()
            .enumerate()
        {
            let id = format!("r{idx}");
            trace.observe(
                &json!({
                    "type": "assistant",
                    "message": {"content": [{"type": "tool_use", "id": id, "name": "read_file", "input": {"Path": path}}]}
                }),
                (idx as f64) * 100.0,
            );
            trace.observe(
                &json!({
                    "type": "user",
                    "message": {"content": [{"type": "tool_result", "tool_use_id": id, "content": "Showing lines 1-40 of 40", "is_error": false}]}
                }),
                (idx as f64) * 100.0 + 50.0,
            );
        }

        trace.observe(
            &json!({
                "type": "assistant",
                "message": {"content": [{"type": "tool_use", "id": "t_cargo", "name": "Bash", "input": {"command": "cargo test -p multicc-core live_trace"}}]}
            }),
            500.0,
        );
        let snap = trace
            .observe(
                &json!({
                    "type": "user",
                    "message": {"content": [{"type": "tool_result", "tool_use_id": "t_cargo", "content": "test result: ok. 14 passed; 0 failed; 0 ignored", "is_error": false}]}
                }),
                2100.0,
            )
            .expect("snapshot");

        let entries = snap["entries"].as_array().expect("entries array");
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0]["kind"], "group");
        assert_eq!(entries[0]["count"], 3);
        assert_eq!(entries[0]["title"], "查阅与检索 (3 步)");
        assert_eq!(entries[0]["detail"], "a/foo.rs、b/bar.rs、c/baz.rs");

        assert_eq!(entries[1]["kind"], "tool");
        assert_eq!(
            entries[1]["title"],
            "运行 Rust 测试 (multicc-core::live_trace)"
        );
        assert_eq!(entries[1]["outcome"], "14 passed");
        assert_eq!(entries[1]["durationMs"], 1600);
    }

    #[test]
    fn captures_reasoning_and_live_command_output_with_throttling() {
        let mut trace = LiveTrace::new("turn_3");
        let first = trace
            .observe(
                &json!({
                    "type": "reasoning",
                    "id": "agy_think_1",
                    "text": "**Checking release branch**\n先确认当前分支和远端是否一致。",
                    "snapshot": true
                }),
                1000.0,
            )
            .expect("first thought emits immediately");
        assert_eq!(first["phase"], "thinking");
        assert!(first["thought"]
            .as_str()
            .unwrap()
            .contains("先确认当前分支和远端是否一致"));

        // Second delta inside throttle window is suppressed.
        let throttled = trace.observe(
            &json!({
                "type": "reasoning",
                "id": "agy_think_1",
                "text": "**Checking release branch**\n先确认当前分支和远端是否一致，准备 push。",
                "snapshot": true
            }),
            1100.0,
        );
        assert!(throttled.is_none());

        // Past throttle window it emits.
        let updated = trace
            .observe(
                &json!({
                    "type": "reasoning",
                    "id": "agy_think_1",
                    "text": "**Checking release branch**\n先确认当前分支和远端是否一致，准备 push。",
                    "snapshot": true
                }),
                1500.0,
            )
            .expect("emits past throttle window");
        assert!(updated["thought"].as_str().unwrap().contains("准备 push"));
    }

    #[test]
    fn ignores_subagent_child_frames() {
        let mut trace = LiveTrace::new("turn_4");
        let res = trace.observe(
            &json!({
                "type": "assistant",
                "parent_tool_use_id": "sub_1",
                "message": {"content": [{"type": "tool_use", "id": "child_t", "name": "Read", "input": {"path": "x.rs"}}]}
            }),
            1000.0,
        );
        assert!(res.is_none());
        assert!(trace.snapshot(1000.0).is_none());
    }

    #[test]
    fn surfaces_nonzero_exit_error_line() {
        let mut trace = LiveTrace::new("turn_5");
        trace.observe(
            &json!({
                "type": "assistant",
                "message": {"content": [{"type": "tool_use", "id": "t_err", "name": "Bash", "input": {"command": "node --test tests/test-chat-history-view.js"}}]}
            }),
            1000.0,
        );
        let snap = trace
            .observe(
                &json!({
                    "type": "user",
                    "message": {"content": [{"type": "tool_result", "tool_use_id": "t_err", "content": "Command exited with code 1\nCommand output:\nAssertionError: expected 2 to equal 3", "is_error": true}]}
                }),
                1800.0,
            )
            .expect("failed tool snapshot");
        assert_eq!(snap["failedTools"], 1);
        assert_eq!(snap["entries"][0]["status"], "failed");
        assert_eq!(
            snap["entries"][0]["outcome"],
            "exit 1 · AssertionError: expected 2 to equal 3"
        );
    }

    #[test]
    fn settled_snapshot_closes_running_tools_and_history_builder_replays_persisted_tools() {
        let mut trace = LiveTrace::new("turn_6");
        trace.observe(
            &json!({
                "type": "assistant",
                "message": {"content": [{"type": "tool_use", "id": "t_open", "name": "Read", "input": {"file_path": "src/main.rs"}}]}
            }),
            1000.0,
        );
        let settled = trace
            .settled_snapshot(1500.0, false)
            .expect("settled snapshot");
        assert_eq!(settled["runningTools"], 0);
        assert_eq!(settled["completedTools"], 1);
        assert_eq!(settled["entries"][0]["status"], "done");

        let from_history = turn_progress_from_history_tools(
            &[
                json!({
                    "id": "th1",
                    "name": "Thinking",
                    "input": {"text": "先确认历史工具重建摘要"}
                }),
                json!({
                    "id": "t_hist",
                    "name": "Bash",
                    "input": {"command": "cargo test -p multicc-core"},
                    "result": "test result: ok. 5 passed",
                    "is_error": false,
                    "startedAt": 100.0,
                    "endedAt": 600.0
                }),
            ],
            "已完成验证。",
            "turn_hist",
        )
        .expect("history turnProgress");
        assert_eq!(from_history["phase"], "output");
        assert_eq!(from_history["totalTools"], 1);
        assert_eq!(from_history["completedTools"], 1);
        assert_eq!(from_history["runningTools"], 0);
        assert!(from_history["thought"]
            .as_str()
            .unwrap()
            .contains("历史工具重建摘要"));
    }
}

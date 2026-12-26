//! Core data structures for `multicc-aux-agent`.
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;

pub const DEFAULT_MAX_TURNS: usize = 12;
pub const MAX_ALLOWED_TURNS: usize = 64;
pub const DEFAULT_MAX_TOKENS_PER_TURN: u64 = 4096;
pub const DEFAULT_MAX_TOTAL_TOKENS: u64 = 48_000;
pub const DEFAULT_TURN_TIMEOUT_MS: u64 = 90_000;
pub const DEFAULT_COMMAND_TIMEOUT_MS: u64 = 30_000;
pub const DEFAULT_COMPACT_AFTER_TURNS: usize = 2;
pub const DEFAULT_COMPACT_THRESHOLD_CHARS: usize = 600;

/// Tool capability profile for an Aux agent run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentProfile {
    /// Zero tools: pure text turn with zero tool-schema token overhead.
    None,
    /// Read-only file/dir inspection (`read` only).
    ReadOnly,
    /// MultiCC & host read-only diagnostics (`read` + `diagnose`).
    Diagnose,
    /// MultiCC diagnostics with scoped safe repair (`read` + `diagnose` + `autofix`).
    DiagnoseFix,
    /// Full minimal `pi` toolset (`read`, `write`, `edit`, `bash`) on host directories.
    Coding,
}

impl AgentProfile {
    pub fn try_parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "coding" | "code" | "full" => Ok(Self::Coding),
            "none" | "text" | "off" => Ok(Self::None),
            "readonly" | "read_only" | "read-only" | "ro" => Ok(Self::ReadOnly),
            "diagnose" | "diag" | "doctor" => Ok(Self::Diagnose),
            "diagnose_fix" | "diagnose-fix" | "doctor_fix" | "doctor-fix" | "autofix" => {
                Ok(Self::DiagnoseFix)
            }
            other => Err(format!(
                "unknown agent profile `{other}` (expected coding|readonly|diagnose|diagnose-fix|none)"
            )),
        }
    }

    /// Fail-closed parser: unknown non-empty strings fall back to `ReadOnly` rather than `Coding`.
    pub fn parse(raw: &str) -> Self {
        Self::try_parse(raw).unwrap_or(Self::ReadOnly)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::ReadOnly => "readonly",
            Self::Diagnose => "diagnose",
            Self::DiagnoseFix => "diagnose_fix",
            Self::Coding => "coding",
        }
    }

    pub fn is_diagnostic(self) -> bool {
        matches!(self, Self::Diagnose | Self::DiagnoseFix)
    }
}

/// Static schema metadata for a registered tool.
#[derive(Clone, Debug)]
pub struct ToolSpec {
    pub name: &'static str,
    pub description: &'static str,
    pub parameters: Value,
}

/// A tool invocation emitted by the model.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parse_error: Option<String>,
}

/// The result returned to the model after executing one tool call.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ToolResult {
    pub tool_call_id: String,
    pub name: String,
    pub content: String,
    pub is_error: bool,
    /// Compact 1-line summary substituted when this result ages past `compact_after_turns`.
    pub summary: String,
}

/// Recorded repair action executed under `AgentProfile::DiagnoseFix`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct DiagnosticAction {
    pub kind: String,
    pub detail: String,
    pub at: i64,
}

impl DiagnosticAction {
    pub fn to_json(&self) -> Value {
        json!({
            "kind": self.kind,
            "detail": self.detail,
            "at": self.at,
        })
    }
}

/// Canonical multi-turn message representation independent of wire protocol.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub enum Message {
    User {
        text: String,
    },
    Assistant {
        text: String,
        tool_calls: Vec<ToolCall>,
        /// Preserved upstream thinking/reasoning blocks required for multi-turn tool continuity.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        reasoning: Vec<Value>,
    },
    ToolResults {
        turn: usize,
        results: Vec<ToolResult>,
    },
}

/// Normalized stop reason from any supported Aux wire API.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    EndTurn,
    ToolUse,
    MaxTokens,
    Other(String),
}

impl StopReason {
    pub fn as_str(&self) -> &str {
        match self {
            Self::EndTurn => "end_turn",
            Self::ToolUse => "tool_use",
            Self::MaxTokens => "max_tokens",
            Self::Other(s) => s.as_str(),
        }
    }
}

/// Token accounting across turns (real upstream numbers when reported, or conservative estimate).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
    pub estimated: bool,
}

impl Usage {
    pub fn total(&self) -> u64 {
        self.input_tokens.saturating_add(self.output_tokens)
    }

    /// Effective token count checked against `max_total_tokens`, including full-cost
    /// Anthropic `cache_creation_tokens` and 20%-weighted `cache_read_tokens`.
    pub fn budget_tokens(&self) -> u64 {
        self.input_tokens
            .saturating_add(self.output_tokens)
            .saturating_add(self.cache_creation_tokens)
            .saturating_add(self.cache_read_tokens / 5)
    }

    pub fn add(&mut self, other: &Usage) {
        self.input_tokens = self.input_tokens.saturating_add(other.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(other.output_tokens);
        self.cache_read_tokens = self
            .cache_read_tokens
            .saturating_add(other.cache_read_tokens);
        self.cache_creation_tokens = self
            .cache_creation_tokens
            .saturating_add(other.cache_creation_tokens);
        self.estimated |= other.estimated;
    }

    pub fn to_json(&self) -> Value {
        json!({
            "inputTokens": self.input_tokens,
            "outputTokens": self.output_tokens,
            "cacheReadTokens": self.cache_read_tokens,
            "cacheCreationTokens": self.cache_creation_tokens,
            "totalTokens": self.total(),
            "estimated": self.estimated,
        })
    }
}

/// Parsed single-turn response from any Aux wire API.
#[derive(Clone, Debug)]
pub struct TurnResponse {
    pub text: String,
    pub tool_calls: Vec<ToolCall>,
    pub reasoning: Vec<Value>,
    pub stop_reason: StopReason,
    pub usage: Usage,
}

/// Runtime options for one `run_agent` invocation.
#[derive(Clone, Debug)]
pub struct AgentConfig {
    pub cwd: PathBuf,
    pub profile: AgentProfile,
    pub system_prompt: Option<String>,
    pub max_turns: usize,
    pub max_tokens_per_turn: u64,
    /// Hard total token ceiling. `None` disables the cap.
    pub max_total_tokens: Option<u64>,
    pub turn_timeout_ms: u64,
    pub command_timeout_ms: u64,
    pub disable_thinking: bool,
    pub temperature: Option<f64>,
    /// Tool results older than this many recent turns are folded to their 1-line summary.
    pub compact_after_turns: usize,
    pub compact_threshold_chars: usize,
    /// Optional JSONL trace output path for inspecting multi-turn runs.
    pub trace_path: Option<PathBuf>,
    /// Optional MultiCC data directory (`~/.multicc` or `--data-root`) for diagnostic tools.
    pub data_root: Option<PathBuf>,
    /// Optional user home directory for diagnostic tools.
    pub home_dir: Option<PathBuf>,
    /// Optional MultiCC main checkout/package root for scoped autofix edits.
    pub package_root: Option<PathBuf>,
    /// Optional target MultiCC session ID for session diagnostics.
    pub session_id: Option<String>,
    /// Allowed directory roots for `DiagnoseFix` file edits & git recovery actions.
    pub allowed_edit_roots: Vec<PathBuf>,
    /// Exact secret strings to redact from diagnostic/tool outputs.
    pub redactions: Vec<String>,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            cwd: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            profile: AgentProfile::Coding,
            system_prompt: None,
            max_turns: DEFAULT_MAX_TURNS,
            max_tokens_per_turn: DEFAULT_MAX_TOKENS_PER_TURN,
            max_total_tokens: Some(DEFAULT_MAX_TOTAL_TOKENS),
            turn_timeout_ms: DEFAULT_TURN_TIMEOUT_MS,
            command_timeout_ms: DEFAULT_COMMAND_TIMEOUT_MS,
            disable_thinking: false,
            temperature: None,
            compact_after_turns: DEFAULT_COMPACT_AFTER_TURNS,
            compact_threshold_chars: DEFAULT_COMPACT_THRESHOLD_CHARS,
            trace_path: None,
            data_root: None,
            home_dir: None,
            package_root: None,
            session_id: None,
            allowed_edit_roots: Vec::new(),
            redactions: Vec::new(),
        }
    }
}

/// Live lifecycle events emitted during an Aux agent run.
#[derive(Clone, Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AgentEvent {
    TurnStart {
        turn: usize,
    },
    ToolStart {
        turn: usize,
        id: String,
        name: String,
        summary: String,
        arguments: Value,
    },
    ToolEnd {
        turn: usize,
        id: String,
        name: String,
        is_error: bool,
        chars: usize,
        duration_ms: u64,
        preview: String,
    },
    TurnEnd {
        turn: usize,
        usage: Usage,
        cumulative: Usage,
    },
    Finished {
        turns: usize,
        tool_calls: usize,
        stop_reason: String,
        usage: Usage,
    },
}

/// Terminal outcome of an agent run.
#[derive(Clone, Debug, Serialize)]
pub struct AgentOutput {
    pub text: String,
    pub turns: usize,
    pub tool_calls: usize,
    pub stop_reason: String,
    pub usage: Usage,
    pub messages: Vec<Message>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<DiagnosticAction>,
}

/// Conservative token estimator (~4 UTF-8 bytes/chars per token, CJK ~1.5 chars/token).
pub fn estimate_tokens(text: &str) -> u64 {
    if text.is_empty() {
        return 0;
    }
    let mut units = 0u64;
    for ch in text.chars() {
        units += if ch.is_ascii() { 1 } else { 3 };
    }
    units.div_ceil(4).max(1)
}

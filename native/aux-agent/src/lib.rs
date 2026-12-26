//! `multicc-aux-agent` — Minimal Rust `pi`-style coding & diagnostic agent built
//! directly on MultiCC's `aux_transport` (Anthropic Messages, OpenAI Chat Completions,
//! and OpenAI/Codex Responses) with strict token budgeting and full host directory tools.
pub mod cli;
pub mod diagnose;
pub mod loop_core;
pub mod prompt;
pub mod session;
pub mod tools;
pub mod types;
pub mod wire;

pub use loop_core::{
    config_from_aux_job, is_agent_job, run_agent, run_aux_job, AuxSessionBackend, BoxFuture,
    LlmBackend,
};
pub use types::{
    AgentConfig, AgentEvent, AgentOutput, AgentProfile, DiagnosticAction, Message, StopReason,
    ToolCall, ToolResult, ToolSpec, TurnResponse, Usage,
};

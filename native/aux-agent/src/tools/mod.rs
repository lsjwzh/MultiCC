//! Minimal `pi`-style four-tool registry (`read`, `write`, `edit`, `bash`)
//! with full host-directory path resolution and strict output truncation.
pub mod bash;
pub mod edit;
pub mod read;
pub mod write;

use crate::types::{AgentProfile, ToolSpec};
use serde_json::Value;
use std::path::{Path, PathBuf};

pub const DEFAULT_MAX_READ_BYTES: usize = 12 * 1024;
pub const DEFAULT_MAX_READ_LINES: usize = 200;
pub const DEFAULT_MAX_BASH_BYTES: usize = 8 * 1024;

#[derive(Clone, Debug)]
pub struct ToolContext {
    pub cwd: PathBuf,
    pub command_timeout_ms: u64,
    pub max_read_bytes: usize,
    pub max_read_lines: usize,
    pub max_bash_bytes: usize,
}

impl ToolContext {
    pub fn new(cwd: PathBuf, command_timeout_ms: u64) -> Self {
        Self {
            cwd,
            command_timeout_ms,
            max_read_bytes: DEFAULT_MAX_READ_BYTES,
            max_read_lines: DEFAULT_MAX_READ_LINES,
            max_bash_bytes: DEFAULT_MAX_BASH_BYTES,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ToolOutput {
    pub content: String,
    pub is_error: bool,
    pub summary: String,
}

impl ToolOutput {
    pub fn ok(content: String, summary: String) -> Self {
        Self {
            content,
            is_error: false,
            summary,
        }
    }

    pub fn err(message: impl Into<String>, summary: impl Into<String>) -> Self {
        Self {
            content: message.into(),
            is_error: true,
            summary: summary.into(),
        }
    }
}

/// Resolves a host path without artificial workspace confinement:
/// - `~` and `~/...` expand against `HOME` / `USERPROFILE`
/// - Absolute paths are used directly
/// - Relative paths resolve against `cwd`
pub fn resolve_host_path(cwd: &Path, raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed == "~" || trimmed.starts_with("~/") || trimmed.starts_with("~\\") {
        if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
            let mut base = PathBuf::from(home);
            if trimmed.len() > 2 {
                base.push(&trimmed[2..]);
            }
            return base;
        }
    }
    let p = PathBuf::from(trimmed);
    if p.is_absolute() {
        p
    } else {
        cwd.join(p)
    }
}

/// Returns strictly the enabled tool schemas for `profile` so disabled tools cost 0 tokens.
pub fn specs_for_profile(profile: AgentProfile) -> Vec<ToolSpec> {
    match profile {
        AgentProfile::None => Vec::new(),
        AgentProfile::ReadOnly => vec![read::spec()],
        AgentProfile::Coding => vec![read::spec(), write::spec(), edit::spec(), bash::spec()],
    }
}

pub fn summarize_call(name: &str, args: &Value) -> String {
    match name {
        "read" => format!("read {}", args["path"].as_str().unwrap_or("")),
        "write" => format!("write {}", args["path"].as_str().unwrap_or("")),
        "edit" => format!("edit {}", args["path"].as_str().unwrap_or("")),
        "bash" => {
            let cmd = args["command"].as_str().unwrap_or("").trim();
            let short: String = cmd.chars().take(80).collect();
            if cmd.chars().count() > 80 {
                format!("bash `{short}...`")
            } else {
                format!("bash `{short}`")
            }
        }
        other => other.to_string(),
    }
}

pub async fn execute_tool(
    profile: AgentProfile,
    ctx: &ToolContext,
    name: &str,
    args: &Value,
) -> ToolOutput {
    let allowed = specs_for_profile(profile).iter().any(|s| s.name == name);
    if !allowed {
        return ToolOutput::err(
            format!(
                "Tool `{name}` is not enabled in profile `{}`",
                profile.as_str()
            ),
            format!("denied {name}"),
        );
    }
    match name {
        "read" => read::run(ctx, args).await,
        "write" => write::run(ctx, args).await,
        "edit" => edit::run(ctx, args).await,
        "bash" => bash::run(ctx, args).await,
        _ => ToolOutput::err(format!("Unknown tool `{name}`"), format!("unknown {name}")),
    }
}

/// UTF-8 safe head+tail truncation so large outputs never blow up context tokens.
pub fn truncate_head_tail(text: &str, max_bytes: usize) -> (String, bool) {
    if text.len() <= max_bytes {
        return (text.to_string(), false);
    }
    let head_budget = max_bytes / 4;
    let tail_budget = max_bytes.saturating_sub(head_budget);
    let mut head_end = head_budget.min(text.len());
    while head_end > 0 && !text.is_char_boundary(head_end) {
        head_end -= 1;
    }
    let mut tail_start = text.len().saturating_sub(tail_budget);
    while tail_start < text.len() && !text.is_char_boundary(tail_start) {
        tail_start += 1;
    }
    let omitted = tail_start.saturating_sub(head_end);
    let out = format!(
        "{}\n... [{} bytes omitted] ...\n{}",
        &text[..head_end],
        omitted,
        &text[tail_start..]
    );
    (out, true)
}

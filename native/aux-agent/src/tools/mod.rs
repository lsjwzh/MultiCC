//! Minimal `pi`-style tool registry (`read`, `write`, `edit`, `bash`) plus
//! MultiCC diagnostic tools (`diagnose`, `autofix`) with host path resolution,
//! secret redaction, and strict output truncation.
pub mod bash;
pub mod diagnose;
pub mod edit;
pub mod read;
pub mod write;

use crate::types::{AgentConfig, AgentProfile, DiagnosticAction, ToolSpec};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

pub const DEFAULT_MAX_READ_BYTES: usize = 12 * 1024;
pub const DEFAULT_MAX_READ_LINES: usize = 200;
pub const DEFAULT_MAX_BASH_BYTES: usize = 8 * 1024;
const PROVIDER_ENV: [&str; 5] = [
    "OPENCODE_API_KEY",
    "MULTICC_OPENCODE_ACCOUNT_KEY",
    "COMMAND_CODE_API_KEY",
    "CMD_API_KEY",
    "AUX_AGENT_API_KEY",
];

fn remove_provider_env(command: &mut std::process::Command) {
    for key in PROVIDER_ENV {
        command.env_remove(key);
    }
}

#[derive(Clone, Debug)]
pub struct ToolContext {
    pub cwd: PathBuf,
    pub command_timeout_ms: u64,
    pub max_read_bytes: usize,
    pub max_read_lines: usize,
    pub max_bash_bytes: usize,
    pub redact_outputs: bool,
    pub data_root: Option<PathBuf>,
    pub home_dir: Option<PathBuf>,
    pub package_root: Option<PathBuf>,
    pub session_id: Option<String>,
    pub allowed_edit_roots: Vec<PathBuf>,
    pub redactions: Vec<String>,
    pub actions: Arc<Mutex<Vec<DiagnosticAction>>>,
}

impl ToolContext {
    pub fn new(cwd: PathBuf, command_timeout_ms: u64) -> Self {
        Self {
            cwd,
            command_timeout_ms,
            max_read_bytes: DEFAULT_MAX_READ_BYTES,
            max_read_lines: DEFAULT_MAX_READ_LINES,
            max_bash_bytes: DEFAULT_MAX_BASH_BYTES,
            redact_outputs: false,
            data_root: None,
            home_dir: None,
            package_root: None,
            session_id: None,
            allowed_edit_roots: Vec::new(),
            redactions: Vec::new(),
            actions: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn from_config(cfg: &AgentConfig) -> Self {
        let mut redactions = cfg.redactions.clone();
        for key in PROVIDER_ENV {
            if let Ok(secret) = std::env::var(key) {
                if !secret.trim().is_empty() && !redactions.contains(&secret) {
                    redactions.push(secret);
                }
            }
        }
        Self {
            cwd: cfg.cwd.clone(),
            command_timeout_ms: cfg.command_timeout_ms,
            max_read_bytes: DEFAULT_MAX_READ_BYTES,
            max_read_lines: DEFAULT_MAX_READ_LINES,
            max_bash_bytes: DEFAULT_MAX_BASH_BYTES,
            redact_outputs: cfg.profile.is_diagnostic() || !redactions.is_empty(),
            data_root: cfg.data_root.clone(),
            home_dir: cfg.home_dir.clone(),
            package_root: cfg.package_root.clone(),
            session_id: cfg.session_id.clone(),
            allowed_edit_roots: cfg.allowed_edit_roots.clone(),
            redactions,
            actions: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn record_action(&self, kind: impl Into<String>, detail: impl Into<String>) {
        if let Ok(mut guard) = self.actions.lock() {
            guard.push(DiagnosticAction {
                kind: kind.into(),
                detail: detail.into(),
                at: chrono::Utc::now().timestamp_millis(),
            });
        }
    }

    pub fn take_actions(&self) -> Vec<DiagnosticAction> {
        self.actions.lock().map(|g| g.clone()).unwrap_or_default()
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
        AgentProfile::Diagnose => vec![read::spec(), diagnose::spec()],
        AgentProfile::DiagnoseFix => {
            vec![read::spec(), diagnose::spec(), diagnose::autofix_spec()]
        }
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
        "diagnose" => {
            let act = args["action"].as_str().unwrap_or("host_env");
            let tgt = args["target"].as_str().unwrap_or("");
            if tgt.is_empty() {
                format!("diagnose:{act}")
            } else {
                let short: String = tgt.chars().take(50).collect();
                format!("diagnose:{act} {short}")
            }
        }
        "autofix" => {
            let act = args["action"].as_str().unwrap_or("unknown");
            let tgt = args["path"]
                .as_str()
                .or_else(|| args["target"].as_str())
                .unwrap_or("");
            if tgt.is_empty() {
                format!("autofix:{act}")
            } else {
                format!("autofix:{act} {tgt}")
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
    let mut result = match name {
        "read" => read::run(ctx, args).await,
        "write" => write::run(ctx, args).await,
        "edit" => edit::run(ctx, args).await,
        "bash" => bash::run(ctx, args).await,
        "diagnose" => diagnose::run(ctx, args).await,
        "autofix" => diagnose::run_autofix(ctx, args).await,
        _ => ToolOutput::err(format!("Unknown tool `{name}`"), format!("unknown {name}")),
    };
    if ctx.redact_outputs {
        result.content = redact_secrets(&result.content, &ctx.redactions);
        result.summary = redact_secrets(&result.summary, &ctx.redactions);
    }
    result
}

/// UTF-8 safe head+tail truncation so large outputs never blow up context tokens.
pub fn truncate_head_tail(text: &str, max_bytes: usize) -> (String, bool) {
    if text.len() <= max_bytes {
        return (text.to_string(), false);
    }
    if max_bytes == 0 {
        return (String::new(), true);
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
    if tail_start <= head_end {
        let mut cut = max_bytes.min(text.len());
        while cut > 0 && !text.is_char_boundary(cut) {
            cut -= 1;
        }
        return (
            format!(
                "{}... [{} bytes omitted]",
                &text[..cut],
                text.len().saturating_sub(cut)
            ),
            true,
        );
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

/// Redacts explicit secrets plus common API key / bearer token patterns from diagnostic text.
pub fn redact_secrets(text: &str, extra_secrets: &[String]) -> String {
    let mut out = text.to_string();
    for secret in extra_secrets {
        let s = secret.trim();
        if s.len() >= 6 {
            out = out.replace(s, "[REDACTED]");
        }
    }
    // Redact `Bearer <token>` where token is >= 12 non-whitespace token chars.
    for prefix in ["Bearer ", "bearer ", "sk-ant-", "sk-proj-", "sk-"] {
        let mut search_from = 0usize;
        while let Some(rel) = out[search_from..].find(prefix) {
            let start = search_from + rel;
            let val_start = start + prefix.len();
            let val_len = out[val_start..]
                .bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || matches!(*b, b'-' | b'_' | b'.'))
                .count();
            if val_len >= 12 {
                let replace_end = val_start + val_len;
                let replacement = if prefix.eq_ignore_ascii_case("bearer ") {
                    "Bearer [REDACTED]"
                } else {
                    "[REDACTED]"
                };
                out.replace_range(start..replace_end, replacement);
                search_from = start + replacement.len();
            } else {
                search_from = val_start;
            }
        }
    }
    // Redact sensitive key=value or "KEY": "value" lines.
    for key in PROVIDER_ENV.into_iter().chain([
        "ANTHROPIC_API_KEY",
        "ANTHROPIC_AUTH_TOKEN",
        "OPENAI_API_KEY",
        "DEEPSEEK_API_KEY",
        "accessToken",
        "refreshToken",
        "id_token",
        "apiKey",
    ]) {
        let mut search_from = 0usize;
        while let Some(rel) = out[search_from..].find(key) {
            let key_end = search_from + rel + key.len();
            let rest = &out[key_end..];
            if let Some(eq_idx) = rest.find([':', '=']) {
                if eq_idx <= 4 {
                    let after_sep = key_end + eq_idx + 1;
                    let trimmed_ws = out[after_sep..]
                        .bytes()
                        .take_while(|b| *b == b' ' || *b == b'\t')
                        .count();
                    let val_pos = after_sep + trimmed_ws;
                    if out[val_pos..].starts_with('"') {
                        let inner = val_pos + 1;
                        if let Some(close_q) = out[inner..].find('"') {
                            if close_q >= 6 && &out[inner..inner + close_q] != "[REDACTED]" {
                                out.replace_range(inner..inner + close_q, "[REDACTED]");
                                search_from = inner + "[REDACTED]".len() + 1;
                                continue;
                            }
                        }
                    } else {
                        let end_tok = out[val_pos..]
                            .find(['\n', '\r', ' ', '\t', ',', ';'])
                            .unwrap_or(out.len() - val_pos);
                        if end_tok >= 6 && &out[val_pos..val_pos + end_tok] != "[REDACTED]" {
                            out.replace_range(val_pos..val_pos + end_tok, "[REDACTED]");
                            search_from = val_pos + "[REDACTED]".len();
                            continue;
                        }
                    }
                }
            }
            search_from = key_end;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_secrets_are_removed_from_commands_and_tool_text() {
        let mut command = std::process::Command::new("unused");
        for key in PROVIDER_ENV {
            command.env(key, "provider-secret");
        }
        remove_provider_env(&mut command);
        for key in PROVIDER_ENV {
            assert!(command
                .get_envs()
                .any(|(name, value)| name == key && value.is_none()));
            let output = redact_secrets(&format!("{key}=provider-secret"), &[]);
            assert!(!output.contains("provider-secret"));
        }
        assert!(!redact_secrets(r#"{"apiKey":"provider-secret"}"#, &[]).contains("provider-secret"));
    }
}

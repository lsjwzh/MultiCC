//! Native chat runner for all non-Claude/Codex CLIs:
//! `agy`, `opencode`, `grok`, `zcode`, `qoder`, `codebuddy`,
//! `kimi`, `dsh`, `commandcode`, and `pi`.
//!
//! Each CLI is driven directly from `multicc-gateway` (either via its native
//! Rust bridge subcommand such as `agy-stream-bridge`, `acp-bridge`,
//! `zcode-bridge`, or by spawning the CLI executable in structured JSON stream
//! mode), with full writer-group fencing, cancellation, account isolation, and
//! vendor provider routing.
mod decode;
pub mod env;
pub mod opencode_log;

use self::{
    decode::{Decoder, Protocol},
    env::{
        claude_like_mcp_config, configure_agy_router_mcp, ensure_dsh_profile,
        ensure_pi_router_extension, prepare_cli_account, PreparedAccount,
    },
};
use super::codex::Event;
use crate::cli_relay_client::LocalRouterConfig;
use multicc_core::{
    acp_bridge::BRIDGE_COMMAND,
    agy_stream::{self, InvocationInput},
    chat_turn_host::{Outcome, RunResult},
    cli_capability,
};
use serde_json::{json, Value};
use std::{
    ffi::OsString,
    io,
    ops::ControlFlow,
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant, SystemTime},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, Command},
    sync::oneshot,
    time::timeout,
};

const IDLE_TIMEOUT: Duration = Duration::from_secs(600);
const AGY_IDLE_WINDOW: Duration = Duration::from_secs(1800);
const AGY_MAX_SILENT: Duration = Duration::from_secs(4 * 3600);
const EXIT_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_FRAME: u64 = 4 * 1024 * 1024;
const TAIL_BYTES: usize = 8192;

fn resolve_agy_home(account: &PreparedAccount, launch_home: &Path) -> PathBuf {
    if let Some(home) = account.agy_local_home.as_deref() {
        return home.to_path_buf();
    }
    if let Some((_, home)) = account
        .set
        .iter()
        .rev()
        .find(|(key, value)| key == "HOME" && !value.trim().is_empty())
    {
        return PathBuf::from(home);
    }
    launch_home.to_path_buf()
}

const MAX_BRAIN_LINE_BYTES: u64 = 16 * 1024;
const MAX_BRAIN_ANCESTOR_DEPTH: usize = 6;

fn is_safe_brain_id(id: &str) -> bool {
    !id.is_empty()
        && id != "."
        && id != ".."
        && !id.contains('/')
        && !id.contains('\\')
        && !id.contains('\0')
}

fn brain_dir_modified_after(conv_dir: &Path, since: SystemTime) -> bool {
    let logs = conv_dir.join(".system_generated/logs");
    for name in ["transcript.jsonl", "transcript_full.jsonl"] {
        let Ok(meta) = std::fs::metadata(logs.join(name)) else {
            continue;
        };
        if meta.modified().is_ok_and(|mtime| mtime > since) {
            return true;
        }
    }
    false
}

/// Extracts the parent conversation id from a subagent brain directory's first
/// transcript entry (`[Message] ... sender=<parent_conv_id> ...`).
fn brain_parent_conversation_id(conv_dir: &Path) -> Option<String> {
    use std::io::{BufRead, BufReader, Read};

    let logs = conv_dir.join(".system_generated/logs");
    let file = std::fs::File::open(logs.join("transcript.jsonl"))
        .or_else(|_| std::fs::File::open(logs.join("transcript_full.jsonl")))
        .ok()?;
    let mut first_line = String::new();
    let mut reader = BufReader::new(file.take(MAX_BRAIN_LINE_BYTES));
    if reader.read_line(&mut first_line).ok()? == 0 {
        return None;
    }
    let parsed: Option<Value> = serde_json::from_str(first_line.trim()).ok();
    let haystack = parsed
        .as_ref()
        .and_then(|v| {
            let kind = v["type"].as_str().unwrap_or("");
            if kind == "SYSTEM_MESSAGE" || kind.is_empty() {
                v["content"].as_str()
            } else {
                None
            }
        })
        .unwrap_or(first_line.as_str());
    let rest = haystack.split_once("sender=")?.1;
    let token: String = rest
        .chars()
        .take_while(|ch| {
            !ch.is_whitespace() && !matches!(ch, '/' | '\\' | '"' | '\'' | '<' | '>' | ',' | ';')
        })
        .collect();
    is_safe_brain_id(&token).then_some(token)
}

fn is_descendant_brain_conversation(brain_root: &Path, candidate: &str, root_id: &str) -> bool {
    let mut current = candidate.to_owned();
    let mut visited = std::collections::HashSet::new();
    for _ in 0..MAX_BRAIN_ANCESTOR_DEPTH {
        if !visited.insert(current.clone()) {
            return false;
        }
        let Some(parent) = brain_parent_conversation_id(&brain_root.join(&current)) else {
            return false;
        };
        if parent == root_id {
            return true;
        }
        current = parent;
    }
    false
}

/// Checks whether the active AGY conversation (`conversation_id`) or any of its
/// descendant subagents under `<agy_home>/.gemini/antigravity-cli/brain/`
/// updated its transcript log after `since`. While an AGY parent turn waits on
/// parallel subagents, its own stdout is silent, so scoped subagent transcript
/// writes serve as liveness proof without letting unrelated AGY sessions extend
/// a hung turn's deadline.
fn agy_has_recent_brain_activity(
    agy_home: &Path,
    conversation_id: Option<&str>,
    since: SystemTime,
) -> bool {
    let Some(conv_id) = conversation_id
        .map(str::trim)
        .filter(|id| is_safe_brain_id(id))
    else {
        return false;
    };
    let brain_root = agy_home.join(".gemini/antigravity-cli/brain");
    if brain_dir_modified_after(&brain_root.join(conv_id), since) {
        return true;
    }
    let Ok(entries) = std::fs::read_dir(&brain_root) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(cand_id) = name
            .to_str()
            .filter(|id| *id != conv_id && is_safe_brain_id(id))
        else {
            continue;
        };
        if !brain_dir_modified_after(&entry.path(), since) {
            continue;
        }
        if is_descendant_brain_conversation(&brain_root, cand_id, conv_id) {
            return true;
        }
    }
    false
}

#[derive(Clone)]
pub struct Launch {
    pub cli: String,
    pub cwd: PathBuf,
    pub home: PathBuf,
    pub data_root: PathBuf,
    pub native_id: Option<String>,
    pub is_first_turn: bool,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub agent: Option<String>,
    pub role_prompt: Option<String>,
    pub cli_account_id: Option<String>,
    pub vendor_env: Vec<(String, String)>,
    pub redactions: Vec<String>,
    pub artifact_env: Vec<(&'static str, OsString)>,
}

/// Whether a non-Claude `cli_runner` CLI accepts `--append-system-prompt`
/// natively rather than prepending `[Role prompt]` to the first-turn user message.
pub fn uses_append_system_prompt_cli(cli: &str) -> bool {
    matches!(cli, "qoder" | "codebuddy" | "pi" | "builtin")
}

/// Build a `Command` for a `ShellGuardOnly` CLI, optionally wrapping with
/// macOS Seatbelt (`sandbox-exec`) when `MULTICC_SESSION_SANDBOX=1` is opted in.
fn shell_only_cli_command(cli: &str, bin: impl AsRef<std::ffi::OsStr>) -> Command {
    if cli_capability::hook_strategy(cli) == cli_capability::HookStrategy::ShellGuardOnly
        && multicc_core::session_policy::macos_cli_sandbox_opt_in()
    {
        let mut cmd = Command::new("/usr/bin/sandbox-exec");
        cmd.arg("-p")
            .arg(multicc_core::session_policy::SEATBELT_PROFILE)
            .arg(bin);
        return cmd;
    }
    Command::new(bin)
}

impl Launch {
    fn build_command(
        &self,
        protocol: Protocol,
        prompt: &str,
        account: &PreparedAccount,
        router: Option<&LocalRouterConfig>,
        writer: Option<&multicc_core::writer_group::ChatWriter>,
    ) -> Result<(Command, Option<String>), String> {
        let mut stdin_payload: Option<String> = None;
        let mut command = match protocol {
            Protocol::Agy => {
                if let Some(target_home) = account.agy_local_home.as_deref() {
                    configure_agy_router_mcp(target_home);
                }
                let agy_bin = crate::cli_bin::resolve_agy_bin_string();
                let account_key = account
                    .agy_account_key
                    .clone()
                    .unwrap_or_else(|| multicc_core::agy_models::account_key(None));
                let built = agy_stream::build_for_account(
                    &InvocationInput {
                        cmd: agy_bin.clone(),
                        model: self.model.clone(),
                        effective_model: self.model.clone(),
                        effort: self.effort.clone(),
                        conversation_id: self.native_id.clone(),
                        is_first_turn: self.is_first_turn,
                        role_prompt: None,
                        prompt: prompt.to_owned(),
                    },
                    &account_key,
                );
                let mut bridge_args = built.args;
                if bridge_args.last().map(String::as_str) == Some("-p") {
                    bridge_args.pop();
                }
                if cli_capability::hook_strategy(&self.cli)
                    == cli_capability::HookStrategy::AgySettingsPreToolUse
                {
                    if let Some(settings_json) =
                        multicc_core::desktop_guard::agy_hook_settings_json(&self.data_root)
                    {
                        bridge_args.push("--settings".to_owned());
                        bridge_args.push(settings_json);
                    }
                }
                let exe = std::env::current_exe().map_err(|err| err.to_string())?;
                let mut cmd = Command::new(exe);
                cmd.arg("agy-stream-bridge")
                    .arg(&agy_bin)
                    .args(&bridge_args);
                stdin_payload = Some(json!({"text": prompt}).to_string() + "\n");
                cmd
            }
            Protocol::Acp => {
                let exe = std::env::current_exe().map_err(|err| err.to_string())?;
                let agent_bin = crate::cli_bin::resolve_cli_bin(&self.cli)?;
                let label = super::store::display_name(&self.cli);
                let mut cmd = Command::new(exe);
                cmd.arg(BRIDGE_COMMAND)
                    .arg("--label")
                    .arg(label)
                    .arg("--agent-bin")
                    .arg(&agent_bin);
                match self.cli.as_str() {
                    "opencode" => {
                        cmd.args(["--native-usage", "opencode", "--agent-arg", "acp"]);
                    }
                    "grok" => {
                        cmd.args([
                            "--agent-arg",
                            "agent",
                            "--agent-arg",
                            "--no-leader",
                            "--agent-arg",
                            "--always-approve",
                        ]);
                        if let Some(model) = self.model.as_deref().filter(|s| !s.is_empty()) {
                            cmd.args(["--agent-arg", "-m", "--agent-arg", model]);
                        }
                        if let Some(effort) = self.effort.as_deref().filter(|s| !s.is_empty()) {
                            cmd.args(["--agent-arg", "--reasoning-effort", "--agent-arg", effort]);
                        }
                        cmd.args(["--agent-arg", "stdio"]);
                    }
                    _ => {}
                }
                if !self.is_first_turn {
                    if let Some(sid) = self.native_id.as_deref().filter(|s| !s.is_empty()) {
                        cmd.args(["--session-id", sid]);
                    }
                }
                if self.cli == "opencode" {
                    if let Some(model) = self.model.as_deref().filter(|s| !s.is_empty()) {
                        cmd.args(["--model", model]);
                    }
                    if let Some(effort) = self.effort.as_deref().filter(|s| !s.is_empty()) {
                        if cli_capability::supports_effort(
                            "opencode",
                            self.model.as_deref().unwrap_or(""),
                            effort,
                        ) {
                            cmd.args(["--effort", effort]);
                        }
                    }
                    if let Some(agent) = self.agent.as_deref().filter(|s| !s.is_empty()) {
                        cmd.args(["--mode", agent]);
                    }
                }
                if router.is_some() {
                    if let Ok(gw) = std::env::current_exe() {
                        cmd.arg("--router-mcp")
                            .arg(gw)
                            .arg(crate::router_mcp::COMMAND);
                    }
                }
                cmd.arg("--").arg(prompt);
                cmd
            }
            Protocol::Zcode => {
                let exe = std::env::current_exe().map_err(|err| err.to_string())?;
                let mut cmd = Command::new(exe);
                cmd.arg("zcode-bridge");
                if !self.is_first_turn {
                    if let Some(sid) = self.native_id.as_deref().filter(|s| !s.is_empty()) {
                        cmd.args(["--session", sid]);
                    }
                }
                if let Some(model) = self.model.as_deref().filter(|s| !s.is_empty()) {
                    cmd.args(["--model", model]);
                }
                cmd.arg(prompt);
                if std::env::var_os("ZCODE_ENGINE").is_none_or(|v| v.is_empty()) {
                    if let Ok(resolved) = crate::cli_bin::resolve_cli_bin("zcode") {
                        if resolved != "zcode" {
                            cmd.env("ZCODE_ENGINE", resolved);
                        }
                    }
                }
                cmd
            }
            Protocol::Qoder | Protocol::Codebuddy => {
                let bin = crate::cli_bin::resolve_cli_bin(&self.cli)?;
                let mut cmd = shell_only_cli_command(&self.cli, &bin);
                cmd.arg("-p");
                if router.is_some() {
                    if let Some(mcp_json) = claude_like_mcp_config() {
                        cmd.args(["--mcp-config", &mcp_json]);
                    }
                }
                cmd.args([
                    "--output-format",
                    "stream-json",
                    "--dangerously-skip-permissions",
                ]);
                if cli_capability::hook_strategy(&self.cli)
                    == cli_capability::HookStrategy::ClaudeSettingsPreToolUse
                {
                    if let Some(settings_json) =
                        multicc_core::desktop_guard::claude_hook_settings_json(&self.data_root)
                    {
                        cmd.args(["--settings", &settings_json]);
                    }
                }
                if let Some(role) = self.role_prompt.as_deref().filter(|s| !s.is_empty()) {
                    cmd.args(["--append-system-prompt", role]);
                }
                if let Some(model) = self.model.as_deref().filter(|s| !s.is_empty()) {
                    cmd.args(["--model", model]);
                }
                if let Some(effort) = self
                    .effort
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let lower = effort.to_ascii_lowercase();
                    if cli_capability::supports_effort(
                        &self.cli,
                        self.model.as_deref().unwrap_or(""),
                        &lower,
                    ) {
                        let flag = if protocol == Protocol::Qoder {
                            "--reasoning-effort"
                        } else {
                            "--effort"
                        };
                        cmd.args([flag, &lower]);
                    }
                }
                if let Some(agent) = self.agent.as_deref().filter(|s| !s.is_empty()) {
                    cmd.args(["--agent", agent]);
                }
                if !self.is_first_turn {
                    if let Some(sid) = self.native_id.as_deref().filter(|s| !s.is_empty()) {
                        cmd.args(["--resume", sid]);
                    }
                }
                cmd.arg(prompt);
                cmd
            }
            Protocol::Kimi => {
                let bin = crate::cli_bin::resolve_cli_bin("kimi")?;
                let mut cmd = shell_only_cli_command(&self.cli, &bin);
                cmd.args(["--output-format", "stream-json"]);
                if router.is_some() {
                    if let Some(mcp_json) = claude_like_mcp_config() {
                        cmd.args(["--mcp-config", &mcp_json]);
                    }
                }
                if let Some(model) = self.model.as_deref().filter(|s| !s.is_empty()) {
                    cmd.args(["--model", model]);
                }
                if !self.is_first_turn {
                    if let Some(sid) = self.native_id.as_deref().filter(|s| !s.is_empty()) {
                        cmd.args(["--session", sid]);
                    }
                }
                cmd.arg("-p").arg(prompt);
                cmd
            }
            Protocol::Dsh => {
                ensure_dsh_profile(&self.home, &self.data_root)?;
                let bin = crate::cli_bin::resolve_cli_bin("dsh")?;
                let mut cmd = shell_only_cli_command(&self.cli, &bin);
                cmd.args(["--profile", "multicc"]);
                if let Some(model) = self.model.as_deref().filter(|s| !s.is_empty()) {
                    cmd.args(["--multicc-model", model]);
                }
                if !self.is_first_turn {
                    if let Some(sid) = self.native_id.as_deref().filter(|s| !s.is_empty()) {
                        cmd.args(["--multicc-resume", sid]);
                    }
                }
                cmd.arg(prompt);
                cmd
            }
            Protocol::CommandCode => {
                let bin = crate::cli_bin::resolve_cli_bin("commandcode")?;
                // Never invent a model name. The CLI's own catalog has moved on
                // before (e.g. `deepseek/deepseek-flash` stopped resolving to the
                // built-in provider and started matching a user BYOK entry); when
                // no model is selected the CLI's configured default is the only
                // honest choice. `DEEPSEEK_FLASH_MODEL` stays as an explicit
                // opt-in override.
                let model = self
                    .model
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| {
                        std::env::var("DEEPSEEK_FLASH_MODEL")
                            .ok()
                            .map(|s| s.trim().to_owned())
                            .filter(|s| !s.is_empty())
                            .map(|s| format!("deepseek/{s}"))
                    });
                let mut cmd = shell_only_cli_command(&self.cli, &bin);
                cmd.args([
                    "--output-format",
                    "json",
                    "--skip-onboarding",
                    "--no-auto-update",
                    "--yolo",
                ]);
                if let Some(model) = model.as_deref() {
                    cmd.args(["--model", model]);
                }
                if !self.is_first_turn {
                    if let Some(sid) = self.native_id.as_deref().filter(|s| !s.is_empty()) {
                        cmd.args(["--resume", sid]);
                    }
                }
                cmd.arg("-p").arg(prompt);
                cmd
            }
            Protocol::Pi => {
                let bin = crate::cli_bin::resolve_cli_bin("pi")?;
                let mut cmd = Command::new(bin);
                cmd.args(["--mode", "json", "--print"]);
                if let Some(model) = self.model.as_deref().filter(|s| !s.is_empty()) {
                    cmd.args(["--model", model]);
                }
                if let Some(effort) = self
                    .effort
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let lower = effort.to_ascii_lowercase();
                    if cli_capability::supports_effort(
                        "pi",
                        self.model.as_deref().unwrap_or(""),
                        &lower,
                    ) {
                        cmd.args(["--thinking", &lower]);
                    }
                }
                if !self.is_first_turn {
                    if let Some(sid) = self.native_id.as_deref().filter(|s| !s.is_empty()) {
                        cmd.args(["--session", sid]);
                    }
                }
                if let Some(role) = self.role_prompt.as_deref().filter(|s| !s.is_empty()) {
                    cmd.args(["--append-system-prompt", role]);
                }
                if cli_capability::hook_strategy(&self.cli)
                    == cli_capability::HookStrategy::PiExtension
                    && multicc_core::desktop_guard::hook_wrapper_path(&self.data_root).is_some()
                {
                    let guard_ext = multicc_core::desktop_guard::pi_extension_path(&self.data_root);
                    if guard_ext.is_file() {
                        cmd.arg("--extension").arg(guard_ext);
                    }
                }
                if router.is_some() {
                    if let (Ok(ext_path), Ok(gw)) = (
                        ensure_pi_router_extension(&self.home),
                        std::env::current_exe(),
                    ) {
                        cmd.arg("--extension")
                            .arg(ext_path)
                            .arg("--multicc-router-node")
                            .arg(gw)
                            .arg("--multicc-router-script")
                            .arg(crate::router_mcp::COMMAND);
                    }
                }
                let payload = if prompt.starts_with('-') || prompt.starts_with('@') {
                    format!("\n{prompt}")
                } else {
                    prompt.to_owned()
                };
                cmd.arg(payload);
                cmd
            }
            Protocol::Builtin => {
                let exe = std::env::current_exe().map_err(|err| err.to_string())?;
                let mut cmd = Command::new(exe);
                cmd.arg("builtin")
                    .arg("--output-format")
                    .arg("stream-json")
                    .arg("--cwd")
                    .arg(&self.cwd)
                    .arg("--data-root")
                    .arg(&self.data_root);
                if let Some(model) = self.model.as_deref().filter(|s| !s.is_empty()) {
                    cmd.args(["--model", model]);
                }
                if let Some(role) = self.role_prompt.as_deref().filter(|s| !s.is_empty()) {
                    cmd.args(["--append-system-prompt", role]);
                }
                if !self.is_first_turn {
                    if let Some(sid) = self.native_id.as_deref().filter(|s| !s.is_empty()) {
                        cmd.args(["--session", sid]);
                    }
                }
                cmd.arg("-p").arg(prompt);
                cmd
            }
        };

        command
            .current_dir(&self.cwd)
            .envs(self.artifact_env.iter().map(|(k, v)| (*k, v)));

        if let Some(router) = router {
            if router.is_valid() {
                command.envs(router.process_env());
                for key in ["NO_PROXY", "no_proxy"] {
                    let inherited = std::env::var(key).unwrap_or_default();
                    command.env(key, format!("localhost,127.0.0.1,::1,{inherited}"));
                }
            }
        }
        for (k, v) in &self.vendor_env {
            command.env(k, v);
        }
        for key in &account.unset {
            command.env_remove(key);
        }
        for (k, v) in &account.set {
            command.env(k, v);
        }
        // Security context comes from the gateway, never provider/account env.
        for (key, value) in &self.artifact_env {
            if matches!(
                *key,
                "MULTICC_DATA_ROOT" | "MULTICC_HOST_EXEC_IDENTITY" | "MULTICC_SESSION_ID"
            ) {
                command.env(key, value);
            }
        }
        if let Some(vars) = multicc_core::desktop_guard::session_env(&self.data_root) {
            for (key, value) in vars {
                command.env(key, value);
            }
        }
        command.env(multicc_core::session_policy::CLI_NAME_ENV, &self.cli);
        if cli_capability::hook_strategy(&self.cli) == cli_capability::HookStrategy::OpenCodePlugin
        {
            let existing_oc = account
                .set
                .iter()
                .rev()
                .find(|(k, _)| k == "OPENCODE_CONFIG_CONTENT")
                .map(|(_, v)| v.as_str())
                .or_else(|| {
                    self.vendor_env
                        .iter()
                        .rev()
                        .find(|(k, _)| k == "OPENCODE_CONFIG_CONTENT")
                        .map(|(_, v)| v.as_str())
                });
            let inherited_oc = if existing_oc.is_none() {
                std::env::var("OPENCODE_CONFIG_CONTENT").ok()
            } else {
                None
            };
            if let Some(merged) = multicc_core::desktop_guard::merge_opencode_config_plugin(
                &self.data_root,
                existing_oc.or(inherited_oc.as_deref()),
            ) {
                command.env("OPENCODE_CONFIG_CONTENT", merged);
            }
        }

        #[cfg(unix)]
        {
            if protocol == Protocol::Agy {
                // `agy-stream-bridge` expects to be a session leader (`getsid(0) == getpid()`)
                // for its guard process; `setsid()` also puts it in its own process group
                // (`pgid == pid`) so `writer_group::stop_owned(pid)` remains intact.
                unsafe {
                    command.pre_exec(|| {
                        if libc::setsid() == -1 {
                            return Err(io::Error::last_os_error());
                        }
                        Ok(())
                    });
                }
            } else {
                command.process_group(0);
            }
        }
        if let Some(writer) = writer {
            writer.inherit(&mut command);
        }
        command
            .stdin(if stdin_payload.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        Ok((command, stdin_payload))
    }
}

fn append_unique_stderr(error: &mut String, stderr_text: &str) {
    let trimmed_stderr = stderr_text.trim();
    if trimmed_stderr.is_empty() {
        return;
    }
    let trimmed_error = error.trim();
    if trimmed_error.is_empty() {
        *error = trimmed_stderr.to_owned();
        return;
    }
    if trimmed_error.contains(trimmed_stderr) {
        return;
    }
    // `agy-stream-bridge` mirrors child stderr while also packaging the
    // rejection line into a JSON `result` error frame (e.g. `error: conversation
    // "<id>" not found`). Avoid duplicating a single-line stderr echo that
    // merely wraps the stdout error message.
    if !trimmed_stderr.contains('\n') && trimmed_stderr.contains(trimmed_error) {
        return;
    }
    error.push('\n');
    error.push_str(trimmed_stderr);
}

async fn stderr_tail(mut stderr: tokio::process::ChildStderr) -> Vec<u8> {
    let mut tail = Vec::new();
    let mut chunk = [0; 4096];
    while let Ok(count @ 1..) = stderr.read(&mut chunk).await {
        let discard = (tail.len() + count).saturating_sub(TAIL_BYTES);
        tail.drain(..discard);
        tail.extend_from_slice(&chunk[..count]);
    }
    tail
}

async fn stop(child: &mut Child) -> bool {
    let pid = child.id().unwrap_or_default();
    let stopped = match timeout(EXIT_TIMEOUT, child.wait()).await {
        Ok(result) => result.is_ok(),
        Err(_) => {
            let _ = child.start_kill();
            timeout(EXIT_TIMEOUT, child.wait())
                .await
                .is_ok_and(|result| result.is_ok())
        }
    };
    stopped && multicc_core::writer_group::stop_owned(pid).await
}

pub async fn run_owned<F, Fut, Started, StartFuture>(
    launch: Launch,
    prompt: &str,
    mut cancel: oneshot::Receiver<()>,
    router: Option<&LocalRouterConfig>,
    writer: Option<&multicc_core::writer_group::ChatWriter>,
    mut emit: F,
    started: Started,
) -> RunResult
where
    F: FnMut(Event) -> Fut,
    Fut: std::future::Future<Output = Result<ControlFlow<()>, String>>,
    Started: FnOnce(i32) -> StartFuture,
    StartFuture: std::future::Future<Output = Result<(), String>>,
{
    if !matches!(cancel.try_recv(), Err(oneshot::error::TryRecvError::Empty)) {
        return RunResult {
            outcome: Outcome::Cancelled,
            writer_stopped: true,
        };
    }
    let Some(protocol) = Protocol::of(&launch.cli) else {
        return RunResult {
            outcome: Outcome::Failed(format!("Unsupported CLI: {}", launch.cli)),
            writer_stopped: true,
        };
    };
    let account = match prepare_cli_account(
        &launch.home,
        &launch.cli,
        launch.cli_account_id.as_deref(),
        &launch.vendor_env,
    )
    .await
    {
        Ok(account) => account,
        Err(error) => {
            return RunResult {
                outcome: Outcome::Failed(error),
                writer_stopped: true,
            }
        }
    };
    let (mut command, stdin_payload) =
        match launch.build_command(protocol, prompt, &account, router, writer) {
            Ok(built) => built,
            Err(error) => {
                return RunResult {
                    outcome: Outcome::Failed(error),
                    writer_stopped: true,
                }
            }
        };
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            return RunResult {
                outcome: Outcome::Failed(format!("{} spawn failed: {error}", launch.cli)),
                writer_stopped: true,
            }
        }
    };
    let pid = child
        .id()
        .and_then(|pid| i32::try_from(pid).ok())
        .unwrap_or_default();
    if let Err(error) = started(pid).await {
        return RunResult {
            outcome: Outcome::Failed(error),
            writer_stopped: stop(&mut child).await,
        };
    }

    let mut resident_stdin = child.stdin.take();
    if let (Some(payload), Some(stdin)) = (stdin_payload, resident_stdin.as_mut()) {
        if let Err(error) = stdin.write_all(payload.as_bytes()).await {
            if error.kind() != io::ErrorKind::BrokenPipe {
                drop(resident_stdin);
                return RunResult {
                    outcome: Outcome::Failed(format!("{} stdin failed: {error}", launch.cli)),
                    writer_stopped: stop(&mut child).await,
                };
            }
        }
        let _ = stdin.flush().await;
    }

    let mut output = BufReader::new(child.stdout.take().expect("piped stdout"));
    let mut stderr = tokio::spawn(stderr_tail(child.stderr.take().expect("piped stderr")));
    let mut decoder = Decoder::new(&launch.cli, protocol);
    let mut line = Vec::new();
    let mut plain_diagnostic = String::new();
    let mut reached_eof = false;
    let wait_limit = if protocol == Protocol::Agy {
        AGY_IDLE_WINDOW
    } else {
        IDLE_TIMEOUT
    };
    let is_opencode = launch.cli == "opencode";
    let opencode_log_path = is_opencode
        .then(|| opencode_log::resolve_log_path(&account, &launch.vendor_env, &launch.home));
    let opencode_min_silence = opencode_log::min_silence();
    let opencode_poll = opencode_log::poll_interval();
    let attempt_start_ms = multicc_core::auth_runtime::now_ms();
    let agy_home = (protocol == Protocol::Agy).then(|| resolve_agy_home(&account, &launch.home));
    let mut silent_since = Instant::now();
    let mut last_activity_wall = SystemTime::now();

    let mut outcome = loop {
        let remaining_frame = (MAX_FRAME + 1).saturating_sub(line.len() as u64);
        let mut frame = (&mut output).take(remaining_frame);
        let tick_wait = if is_opencode {
            let elapsed = silent_since.elapsed();
            let remaining_idle = IDLE_TIMEOUT.saturating_sub(elapsed);
            let next_check = if elapsed < opencode_min_silence {
                opencode_min_silence - elapsed
            } else {
                opencode_poll
            };
            remaining_idle
                .min(next_check)
                .max(Duration::from_millis(10))
        } else {
            wait_limit
        };
        let next = tokio::select! {
            biased;
            _ = &mut cancel => break Outcome::Cancelled,
            result = timeout(tick_wait, frame.read_until(b'\n', &mut line)) => result,
        };
        match next {
            Ok(Ok(0)) => {
                reached_eof = true;
                break Outcome::Failed(String::new());
            }
            Ok(Ok(_)) if line.len() as u64 <= MAX_FRAME => {
                silent_since = Instant::now();
                last_activity_wall = SystemTime::now();
            }
            Ok(Ok(_)) => {
                break Outcome::Failed(format!(
                    "{} output line exceeded the chat output limit",
                    launch.cli
                ))
            }
            Ok(Err(error)) => {
                break Outcome::Failed(format!("{} stdout failed: {error}", launch.cli))
            }
            Err(_) => {
                if is_opencode {
                    if silent_since.elapsed() >= opencode_min_silence
                        && matches!(child.try_wait(), Ok(None))
                    {
                        if let Some(log_path) = opencode_log_path.clone() {
                            let native_id = decoder
                                .seen_session_id()
                                .or(launch.native_id.as_deref())
                                .map(ToOwned::to_owned);
                            let cwd = launch.cwd.clone();
                            let at_ms = multicc_core::auth_runtime::now_ms();
                            let hit = tokio::task::spawn_blocking(move || {
                                opencode_log::check_correlated_error(
                                    &log_path,
                                    native_id.as_deref(),
                                    &cwd,
                                    attempt_start_ms,
                                    at_ms,
                                )
                            })
                            .await
                            .ok()
                            .flatten();
                            if let Some(hit) = hit {
                                let sanitized = opencode_log::sanitize_with_urls(&hit.text);
                                if !sanitized.is_empty() {
                                    eprintln!(
                                        "[multicc-gateway] opencode_log_watchdog surfaced correlated error (session={:?} run={}): {}",
                                        hit.session_id, hit.run, sanitized
                                    );
                                    break Outcome::Failed(sanitized);
                                }
                            }
                        }
                    }
                    if silent_since.elapsed() < IDLE_TIMEOUT {
                        continue;
                    }
                }
                if protocol == Protocol::Agy
                    && silent_since.elapsed() < AGY_MAX_SILENT
                    && matches!(child.try_wait(), Ok(None))
                {
                    if let Some(home) = agy_home.clone() {
                        let since = last_activity_wall;
                        let conv_id = decoder
                            .seen_session_id()
                            .or(launch.native_id.as_deref())
                            .map(ToOwned::to_owned);
                        let active = tokio::task::spawn_blocking(move || {
                            agy_has_recent_brain_activity(&home, conv_id.as_deref(), since)
                        })
                        .await
                        .unwrap_or(false);
                        if active {
                            last_activity_wall = SystemTime::now();
                            continue;
                        }
                    }
                }
                break Outcome::Failed(format!(
                    "{} produced no events before the idle deadline",
                    launch.cli
                ));
            }
        }
        let raw_line = String::from_utf8_lossy(&line);
        let trimmed = raw_line.trim();
        let parsed = if trimmed.starts_with('{') {
            multicc_core::json_lenient::from_str::<Value>(trimmed).ok()
        } else {
            None
        };
        if parsed.is_none() && !trimmed.is_empty() {
            plain_diagnostic = trimmed.chars().take(1024).collect();
        }
        line.clear();
        let Some(frame) = parsed else {
            continue;
        };
        match decoder.decode_frame(frame) {
            Ok(events) => {
                let mut waiting = false;
                let mut emit_error = None;
                for event in events {
                    match emit(event).await {
                        Ok(ControlFlow::Continue(())) => {}
                        Ok(ControlFlow::Break(())) => {
                            waiting = true;
                            break;
                        }
                        Err(error) => {
                            emit_error = Some(error);
                            break;
                        }
                    }
                }
                if let Some(error) = emit_error {
                    break Outcome::Failed(error);
                }
                if waiting {
                    break Outcome::WaitingForUser;
                }
            }
            Err(outcome) => break outcome,
        }
    };

    drop(resident_stdin);
    drop(output);
    let exit_code = if reached_eof {
        match timeout(EXIT_TIMEOUT, child.wait()).await {
            Ok(Ok(status)) => status.code(),
            _ => None,
        }
    } else {
        None
    };
    let writer_stopped = stop(&mut child).await;
    let stderr_text = match timeout(Duration::from_secs(1), &mut stderr).await {
        Ok(Ok(tail)) => String::from_utf8_lossy(&tail).trim().to_owned(),
        Err(_) => {
            stderr.abort();
            String::new()
        }
        _ => String::new(),
    };
    if reached_eof {
        let diag = if !stderr_text.is_empty() {
            stderr_text.as_str()
        } else {
            plain_diagnostic.as_str()
        };
        let had_stdout_error = decoder.has_last_error();
        outcome = decoder.finish_on_eof(exit_code, diag);
        if is_opencode
            && !had_stdout_error
            && diag.trim().is_empty()
            && matches!(outcome, Outcome::Failed(_))
        {
            if let Some(log_path) = opencode_log_path {
                let native_id = decoder
                    .seen_session_id()
                    .or(launch.native_id.as_deref())
                    .map(ToOwned::to_owned);
                let cwd = launch.cwd.clone();
                let at_ms = multicc_core::auth_runtime::now_ms();
                if let Ok(Some(hit)) = tokio::task::spawn_blocking(move || {
                    opencode_log::check_correlated_error(
                        &log_path,
                        native_id.as_deref(),
                        &cwd,
                        attempt_start_ms,
                        at_ms,
                    )
                })
                .await
                {
                    let sanitized = opencode_log::sanitize_with_urls(&hit.text);
                    if !sanitized.is_empty() {
                        outcome = Outcome::Failed(sanitized);
                    }
                }
            }
        }
    } else if let Outcome::Failed(error) = &mut outcome {
        append_unique_stderr(error, &stderr_text);
    }
    if !writer_stopped && matches!(outcome, Outcome::Result(_)) {
        outcome = Outcome::Failed(format!(
            "{} process did not exit cleanly after completing the turn",
            launch.cli
        ));
    }
    let failure_message = match &mut outcome {
        Outcome::Failed(error) => Some(error),
        Outcome::Result(event)
            if event["subtype"] == multicc_core::mutagen_runtime::AGY_WORKSPACE_SYNC_ERROR =>
        {
            event
                .get_mut("errors")
                .and_then(|errors| errors.get_mut(0))
                .and_then(|message| match message {
                    Value::String(error) => Some(error),
                    _ => None,
                })
        }
        _ => None,
    };
    if let Some(error) = failure_message {
        for secret in launch
            .redactions
            .iter()
            .chain(account.redactions.iter())
            .filter(|s| !s.is_empty())
        {
            *error = error.replace(secret.as_str(), "[redacted]");
        }
        if let Some(router) = router {
            if !router.capability.is_empty() {
                *error = error.replace(&router.capability, "[redacted]");
            }
        }
    }
    RunResult {
        outcome,
        writer_stopped,
    }
}

#[cfg(test)]
mod tests {
    use super::super::codex::Event;
    use super::decode::{Decoder, Protocol};
    use multicc_core::chat_turn_host::Outcome;
    use serde_json::json;

    fn ok_events(res: Result<Vec<Event>, Outcome>) -> Vec<Event> {
        res.ok().expect("expected non-terminal events")
    }

    fn terminal(res: Result<Vec<Event>, Outcome>) -> Outcome {
        res.err().expect("expected terminal outcome")
    }

    #[test]
    fn agy_decoder_emits_session_text_tool_and_result() {
        let mut d = Decoder::new("agy", Protocol::Agy);
        let init = ok_events(d.decode_frame(
            json!({"event":"init","conversation_id":"conv-123","init":{"model":"gemini-4-neon"}}),
        ));
        assert!(matches!(init.first(), Some(Event::Thread(id)) if id == "conv-123"));

        let delta = ok_events(d.decode_frame(json!({
            "event":"step_update",
            "conversation_id":"conv-123",
            "step_update":{
                "step_index":1,
                "step_type":"agent_response",
                "state":"ACTIVE",
                "text_delta":"hello "
            }
        })));
        assert_eq!(delta.len(), 1);

        let tool = ok_events(d.decode_frame(json!({
            "event":"step_update",
            "conversation_id":"conv-123",
            "step_update":{
                "step_index":2,
                "step_type":"tool",
                "state":"DONE",
                "tool_name":"read_file",
                "tool_info":{"parameters":{"path":"a.rs"},"output":"ok"}
            }
        })));
        assert_eq!(tool.len(), 2);

        let done = terminal(d.decode_frame(json!({
            "event":"result",
            "conversation_id":"conv-123",
            "result":{"status":"SUCCESS","usage":{"input_tokens":10,"output_tokens":5}}
        })));
        assert!(matches!(done, Outcome::Result(v) if v["subtype"] == "success"));
    }

    #[test]
    fn agy_decoder_preserves_workspace_sync_failure_code() {
        use multicc_core::mutagen_runtime::AGY_WORKSPACE_SYNC_ERROR;

        let mut decoder = Decoder::new("agy", Protocol::Agy);
        let error = terminal(decoder.decode_frame(json!({
            "event": "result",
            "result": {
                "status": "ERROR",
                "error": "Mutagen 同步根目录不存在",
                "finished_reason": AGY_WORKSPACE_SYNC_ERROR
            }
        })));
        assert!(matches!(error, Outcome::Result(event)
            if event["is_error"] == true
                && event["subtype"] == AGY_WORKSPACE_SYNC_ERROR
                && event["errors"][0] == "Mutagen 同步根目录不存在"));
    }

    #[test]
    fn acp_decoder_emits_session_text_thinking_and_turn_end() {
        let mut d = Decoder::new("opencode", Protocol::Acp);
        let sess = ok_events(
            d.decode_frame(json!({"method":"multicc/session","params":{"sessionId":"oc-1"}})),
        );
        assert!(matches!(sess.first(), Some(Event::Thread(id)) if id == "oc-1"));

        let text = ok_events(d.decode_frame(json!({
            "method":"session/update",
            "params":{"sessionId":"oc-1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"hi"}}}
        })));
        assert_eq!(text.len(), 1);

        let done = terminal(d.decode_frame(json!({
            "method":"multicc/turn_end",
            "params":{"stopReason":"end_turn","usage":{"inputTokens":3,"outputTokens":4}}
        })));
        assert!(matches!(done, Outcome::Result(v) if v["usage"]["total_tokens"] == 7));
    }

    #[test]
    fn zcode_qoder_kimi_dsh_commandcode_pi_decoders_complete() {
        // zcode
        let mut z = Decoder::new("zcode", Protocol::Zcode);
        let evs = ok_events(z.decode_frame(
            json!({"type":"text","sessionID":"sess_1234567890","part":{"text":"ok"}}),
        ));
        assert!(evs
            .iter()
            .any(|e| matches!(e, Event::Thread(id) if id == "sess_1234567890")));
        assert!(matches!(
            z.decode_frame(json!({"type":"step_finish","part":{"reason":"stop"}})),
            Err(Outcome::Result(_))
        ));

        // qoder
        let mut q = Decoder::new("qoder", Protocol::Qoder);
        let init =
            ok_events(q.decode_frame(json!({"type":"system","subtype":"init","session_id":"q-1"})));
        assert!(matches!(init.first(), Some(Event::Thread(id)) if id == "q-1"));
        assert!(matches!(
            q.decode_frame(json!({"type":"result","subtype":"success","is_error":false,"result":"done"})),
            Err(Outcome::Result(v)) if v["result"] == "done"
        ));

        // kimi
        let mut k = Decoder::new("kimi", Protocol::Kimi);
        let meta = ok_events(
            k.decode_frame(json!({"role":"meta","type":"session.resume_hint","session_id":"k-1"})),
        );
        assert!(matches!(meta.first(), Some(Event::Thread(id)) if id == "k-1"));
        let msg = ok_events(k.decode_frame(json!({"role":"assistant","content":"answer"})));
        assert_eq!(msg.len(), 1);
        assert!(matches!(k.finish_on_eof(Some(0), ""), Outcome::Result(_)));

        // dsh
        let mut dsh = Decoder::new("dsh", Protocol::Dsh);
        let st = ok_events(dsh.decode_frame(json!({"type":"session_started","sessionId":"d-1"})));
        assert!(matches!(st.first(), Some(Event::Thread(id)) if id == "d-1"));
        assert!(matches!(
            dsh.decode_frame(json!({"type":"complete"})),
            Err(Outcome::Result(_))
        ));

        // commandcode
        let mut cc = Decoder::new("commandcode", Protocol::CommandCode);
        let rs =
            ok_events(cc.decode_frame(json!({"event":{"type":"run_start","sessionId":"cc-1"}})));
        assert!(matches!(rs.first(), Some(Event::Thread(id)) if id == "cc-1"));
        assert!(matches!(
            cc.decode_frame(json!({"type":"result","subtype":"success","stopReason":"end_turn","usage":{"inputTokens":2,"outputTokens":3}})),
            Err(Outcome::Result(v)) if v["usage"]["total_tokens"] == 5
        ));

        // pi
        let mut pi = Decoder::new("pi", Protocol::Pi);
        let ps = ok_events(pi.decode_frame(json!({"type":"session","id":"pi-1"})));
        assert!(matches!(ps.first(), Some(Event::Thread(id)) if id == "pi-1"));
        assert!(matches!(
            pi.decode_frame(json!({"type":"agent_end","willRetry":false,"messages":[{"role":"assistant","stopReason":"end_turn","usage":{"input":1,"output":2}}]})),
            Err(Outcome::Result(v)) if v["usage"]["total_tokens"] == 3
        ));
    }

    #[test]
    fn supported_cli_table_covers_all_registered_chat_clis() {
        for cli in [
            "claude",
            "claude-exp",
            "codex",
            "codex-exp",
            "agy",
            "opencode",
            "grok",
            "zcode",
            "qoder",
            "codebuddy",
            "kimi",
            "dsh",
            "commandcode",
            "pi",
        ] {
            assert!(
                super::super::store::supported_cli_name(cli),
                "CLI {cli} should be supported"
            );
        }
        assert!(!super::super::store::supported_cli_name("unsupported-cli"));
    }

    #[test]
    fn resolve_agy_home_prefers_local_home_then_env_then_launch() {
        use super::{resolve_agy_home, PreparedAccount};
        use std::path::PathBuf;

        let launch_home = PathBuf::from("/tmp/launch-home");
        let mut account = PreparedAccount::default();
        assert_eq!(resolve_agy_home(&account, &launch_home), launch_home);

        account
            .set
            .push(("HOME".into(), "/tmp/account-env-home".into()));
        assert_eq!(
            resolve_agy_home(&account, &launch_home),
            PathBuf::from("/tmp/account-env-home")
        );

        account.agy_local_home = Some(PathBuf::from("/tmp/agy-local-home"));
        assert_eq!(
            resolve_agy_home(&account, &launch_home),
            PathBuf::from("/tmp/agy-local-home")
        );
    }

    #[test]
    fn agy_brain_activity_detects_recent_subagent_transcript() {
        use super::agy_has_recent_brain_activity;
        use std::time::{Duration, SystemTime};

        let nonce = multicc_core::random_id::random_uuid_v4().expect("nonce");
        let root = std::env::temp_dir().join(format!("multicc-agy-brain-{nonce}"));
        let brain = root.join(".gemini/antigravity-cli/brain");
        std::fs::create_dir_all(&brain).expect("create brain root");
        let since_before = SystemTime::now() - Duration::from_secs(60);
        let parent_id = "parent-conv-1";

        assert!(!agy_has_recent_brain_activity(
            &root,
            Some(parent_id),
            since_before
        ));
        assert!(!agy_has_recent_brain_activity(&root, None, since_before));

        // An unrelated AGY conversation must NOT keep `parent_id` alive.
        let unrelated_logs = brain.join("unrelated-conv-9/.system_generated/logs");
        std::fs::create_dir_all(&unrelated_logs).expect("create unrelated logs");
        std::fs::write(
            unrelated_logs.join("transcript.jsonl"),
            "{\"step_index\":0,\"type\":\"USER_INPUT\",\"content\":\"hello\"}\n",
        )
        .expect("write unrelated transcript");
        assert!(!agy_has_recent_brain_activity(
            &root,
            Some(parent_id),
            since_before
        ));
        assert!(!agy_has_recent_brain_activity(&root, None, since_before));

        // A subagent spawned by a different parent must NOT keep `parent_id` alive.
        let other_sub_logs = brain.join("other-sub-1/.system_generated/logs");
        std::fs::create_dir_all(&other_sub_logs).expect("create other sub logs");
        std::fs::write(
            other_sub_logs.join("transcript.jsonl"),
            "{\"step_index\":0,\"type\":\"SYSTEM_MESSAGE\",\"content\":\"[Message] sender=other-parent-2 priority=HIGH\"}\n",
        )
        .expect("write other sub transcript");
        assert!(!agy_has_recent_brain_activity(
            &root,
            Some(parent_id),
            since_before
        ));

        // Direct subagent of `parent_id` MUST keep `parent_id` alive.
        let sub_logs = brain.join("subagent-conv-1/.system_generated/logs");
        std::fs::create_dir_all(&sub_logs).expect("create sub logs");
        std::fs::write(
            sub_logs.join("transcript.jsonl"),
            format!(
                "{{\"step_index\":0,\"type\":\"SYSTEM_MESSAGE\",\"content\":\"[Message] timestamp=2026-12-08T06:55:30Z sender={parent_id} priority=MESSAGE_PRIORITY_HIGH\"}}\n"
            ),
        )
        .expect("write sub transcript");
        assert!(agy_has_recent_brain_activity(
            &root,
            Some(parent_id),
            since_before
        ));

        let future = SystemTime::now() + Duration::from_secs(60);
        assert!(!agy_has_recent_brain_activity(
            &root,
            Some(parent_id),
            future
        ));

        // Nested subagent (`subagent-conv-2` -> `subagent-conv-1` -> `parent_id`) MUST also count.
        let nested_logs = brain.join("subagent-conv-2/.system_generated/logs");
        std::fs::create_dir_all(&nested_logs).expect("create nested logs");
        std::fs::write(
            nested_logs.join("transcript.jsonl"),
            "{\"step_index\":0,\"type\":\"SYSTEM_MESSAGE\",\"content\":\"[Message] sender=subagent-conv-1 priority=HIGH\"}\n",
        )
        .expect("write nested transcript");
        assert!(agy_has_recent_brain_activity(
            &root,
            Some(parent_id),
            since_before
        ));

        // Activity directly in `parent_id`'s own `transcript_full.jsonl` MUST count.
        let parent_logs = brain.join(format!("{parent_id}/.system_generated/logs"));
        std::fs::create_dir_all(&parent_logs).expect("create parent logs");
        std::fs::write(
            parent_logs.join("transcript_full.jsonl"),
            "{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\"}\n",
        )
        .expect("write parent full transcript");
        assert!(agy_has_recent_brain_activity(
            &root,
            Some(parent_id),
            since_before
        ));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn append_unique_stderr_suppresses_echoed_single_line_duplicates() {
        let mut exact = r#"conversation "abc" not found"#.to_owned();
        super::append_unique_stderr(&mut exact, r#"error: conversation "abc" not found"#);
        assert_eq!(exact, r#"conversation "abc" not found"#);

        let mut same = r#"error: conversation "abc" not found"#.to_owned();
        super::append_unique_stderr(&mut same, r#"conversation "abc" not found"#);
        assert_eq!(same, r#"error: conversation "abc" not found"#);

        let mut distinct = "agy exited".to_owned();
        super::append_unique_stderr(&mut distinct, "permission denied");
        assert_eq!(distinct, "agy exited\npermission denied");
    }
}

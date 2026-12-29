//! Unified Session Governance & Host Boundary Policy Engine.
//!
//! Centralizes:
//! 1. Extensible rule evaluation ([`evaluate_command`], [`PolicyDecision`])
//!    producing structured `Allow | Rewrite | Deny` outcomes with stable rule IDs.
//! 2. Bounded, private JSONL audit trail (`<data_root>/logs/session-policy-audit.jsonl`)
//!    and summary aggregation for `GET /api/session-policy/audit`.
//! 3. macOS deny-only Seatbelt profile (`desktop-guard/session-boundary.sb`)
//!    for leaf shell executors (`aux-agent`, `host_exec`) and opt-in
//!    `ShellGuardOnly` CLIs.
//!
//! See `docs/session-governance.md` for the full 4-layer architecture contract.

use crate::desktop_guard::{self, CaptureTarget, CommandAction};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Relative path under `<data_root>` for the structured policy audit log.
pub const AUDIT_LOG_REL: &str = "logs/session-policy-audit.jsonl";

/// Relative path under `<data_root>` for the macOS Seatbelt boundary profile.
pub const SEATBELT_PROFILE_REL: &str = "desktop-guard/session-boundary.sb";

/// Env var exported to session children so audit records identify the active CLI.
pub const CLI_NAME_ENV: &str = "MULTICC_CLI_NAME";

/// Env var controlling the macOS Seatbelt hard boundary.
/// - For leaf shell executors (`aux-agent`, `host_exec`): enabled on macOS by
///   default unless `MULTICC_SESSION_SANDBOX=0` / `false`.
/// - For external `ShellGuardOnly` CLIs: opt-in when `MULTICC_SESSION_SANDBOX=1`
///   / `true` (never applied to CLIs that may nest their own Seatbelt sandbox).
pub const SANDBOX_ENV: &str = "MULTICC_SESSION_SANDBOX";

/// Rotate the audit log once it exceeds 5 MiB so disk usage stays bounded.
const MAX_AUDIT_BYTES: u64 = 5 * 1024 * 1024;
const MAX_PREVIEW_CHARS: usize = 200;

/// macOS deny-only Seatbelt profile: allows normal development tooling
/// (including `~/.multicc/agent/agent.sock`, `git`, `node`, `python3`, `cargo`,
/// and `mcu.sh`) while blocking kernel `execve` of system binaries that trigger
/// macOS TCC prompts attributed to `multicc-gateway`.
pub const SEATBELT_PROFILE: &str = "\
(version 1)
(allow default)
(deny process-exec
  (literal \"/usr/sbin/screencapture\")
  (literal \"/usr/bin/osascript\")
  (literal \"/opt/homebrew/bin/cliclick\")
  (literal \"/usr/local/bin/cliclick\"))
";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyRuleId {
    DesktopTcc,
}

impl PolicyRuleId {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DesktopTcc => "desktop_tcc",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyDecision {
    Allow,
    Rewrite {
        rule_id: PolicyRuleId,
        command: String,
        reason: String,
    },
    Deny {
        rule_id: PolicyRuleId,
        reason: String,
    },
}

/// Evaluate all registered session-boundary rules against a shell command.
pub fn evaluate_command(command: &str) -> PolicyDecision {
    evaluate_command_with_target(command, CaptureTarget::detect().as_ref())
}

/// Deterministic rule evaluation for unit tests and in-process callers.
pub fn evaluate_command_with_target(
    command: &str,
    target: Option<&CaptureTarget>,
) -> PolicyDecision {
    if std::env::var_os(desktop_guard::BYPASS_ENV).is_some_and(|v| !v.is_empty()) {
        return PolicyDecision::Allow;
    }
    match desktop_guard::inspect_command_with_target(command, target) {
        CommandAction::Allow => PolicyDecision::Allow,
        CommandAction::Rewrite { command, reason } => PolicyDecision::Rewrite {
            rule_id: PolicyRuleId::DesktopTcc,
            command,
            reason,
        },
        CommandAction::Deny { reason } => PolicyDecision::Deny {
            rule_id: PolicyRuleId::DesktopTcc,
            reason,
        },
    }
}

/// Structured audit record emitted for every `Rewrite` or `Deny` decision.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PolicyAuditEvent {
    pub ts: u64,
    pub rule_id: String,
    pub action: String,
    pub channel: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cli: Option<String>,
    pub command_preview: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rewritten_preview: Option<String>,
    pub reason: String,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn preview(text: &str) -> String {
    let single: String = text
        .chars()
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .take(MAX_PREVIEW_CHARS)
        .collect();
    if text.chars().count() > MAX_PREVIEW_CHARS {
        format!("{single}…")
    } else {
        single
    }
}

pub fn audit_log_path(data_root: &Path) -> PathBuf {
    data_root.join(AUDIT_LOG_REL)
}

pub fn seatbelt_profile_path(data_root: &Path) -> PathBuf {
    data_root.join(SEATBELT_PROFILE_REL)
}

/// Write `<data_root>/desktop-guard/session-boundary.sb` idempotently.
pub fn install_seatbelt_profile(data_root: &Path) -> io::Result<PathBuf> {
    let path = seatbelt_profile_path(data_root);
    let current = fs::read_to_string(&path).ok();
    if current.as_deref() != Some(SEATBELT_PROFILE) {
        crate::state_file::write_bytes_atomic(
            &path,
            SEATBELT_PROFILE.as_bytes(),
            0o644,
            crate::state_file::DIR_MODE,
        )?;
    }
    Ok(path)
}

/// Record a policy audit event into `<data_root>/logs/session-policy-audit.jsonl`.
/// Best-effort: logging errors never fail the calling tool or hook.
pub fn record_audit(data_root: &Path, event: &PolicyAuditEvent) {
    let path = audit_log_path(data_root);
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(meta) = fs::metadata(&path) {
        if meta.len() >= MAX_AUDIT_BYTES {
            let rotated = data_root.join("logs/session-policy-audit.prev.jsonl");
            let _ = fs::rename(&path, rotated);
        }
    }
    let Ok(line) = serde_json::to_string(event) else {
        return;
    };
    #[cfg(unix)]
    let open_res = {
        use std::os::unix::fs::OpenOptionsExt;
        OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&path)
    };
    #[cfg(not(unix))]
    let open_res = OpenOptions::new().create(true).append(true).open(&path);

    if let Ok(mut file) = open_res {
        let _ = writeln!(file, "{line}");
    }
}

/// Convenience helper for hooks & in-process guards that read `MULTICC_DATA_ROOT`,
/// `MULTICC_SESSION_ID`, and `MULTICC_CLI_NAME` from the current environment.
pub fn record_decision_from_env(
    channel: &str,
    original_command: &str,
    decision: &PolicyDecision,
    explicit_data_root: Option<&Path>,
    explicit_session_id: Option<&str>,
    explicit_cli: Option<&str>,
) {
    let (rule_id, action, rewritten_preview, reason) = match decision {
        PolicyDecision::Allow => return,
        PolicyDecision::Rewrite {
            rule_id,
            command,
            reason,
        } => (
            rule_id.as_str(),
            "rewrite",
            Some(preview(command)),
            reason.clone(),
        ),
        PolicyDecision::Deny { rule_id, reason } => (rule_id.as_str(), "deny", None, reason.clone()),
    };

    let root_buf;
    let data_root = match explicit_data_root {
        Some(p) => p,
        None => {
            let Some(raw) = std::env::var_os("MULTICC_DATA_ROOT").filter(|v| !v.is_empty()) else {
                return;
            };
            root_buf = PathBuf::from(raw);
            &root_buf
        }
    };
    let session_id = explicit_session_id
        .map(str::to_owned)
        .or_else(|| std::env::var("MULTICC_SESSION_ID").ok())
        .filter(|s| !s.trim().is_empty());
    let cli = explicit_cli
        .map(str::to_owned)
        .or_else(|| std::env::var(CLI_NAME_ENV).ok())
        .filter(|s| !s.trim().is_empty());

    record_audit(
        data_root,
        &PolicyAuditEvent {
            ts: now_ms(),
            rule_id: rule_id.to_string(),
            action: action.to_string(),
            channel: channel.to_string(),
            session_id,
            cli,
            command_preview: preview(original_command),
            rewritten_preview,
            reason,
        },
    );
}

/// Read `<data_root>/logs/session-policy-audit.jsonl` and return a bounded
/// summary + most recent events (newest first) for `/api/session-policy/audit`.
pub fn read_audit_summary(data_root: &Path, limit: usize) -> Value {
    let path = audit_log_path(data_root);
    let capped = limit.clamp(1, 500);
    let raw = match fs::read_to_string(&path) {
        Ok(s) => s,
        Err(_) => {
            return json!({
                "ok": true,
                "total": 0,
                "rewrites": 0,
                "denies": 0,
                "byRule": {},
                "bySession": {},
                "byCli": {},
                "recent": [],
            });
        }
    };

    let mut total: u64 = 0;
    let mut rewrites: u64 = 0;
    let mut denies: u64 = 0;
    let mut by_rule: BTreeMap<String, u64> = BTreeMap::new();
    let mut by_session: BTreeMap<String, u64> = BTreeMap::new();
    let mut by_cli: BTreeMap<String, u64> = BTreeMap::new();
    let mut all_events: Vec<PolicyAuditEvent> = Vec::new();

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(ev) = serde_json::from_str::<PolicyAuditEvent>(trimmed) else {
            continue;
        };
        total += 1;
        match ev.action.as_str() {
            "rewrite" => rewrites += 1,
            "deny" => denies += 1,
            _ => {}
        }
        *by_rule.entry(ev.rule_id.clone()).or_default() += 1;
        if let Some(ref sid) = ev.session_id {
            *by_session.entry(sid.clone()).or_default() += 1;
        }
        if let Some(ref cli) = ev.cli {
            *by_cli.entry(cli.clone()).or_default() += 1;
        }
        all_events.push(ev);
    }

    let recent: Vec<PolicyAuditEvent> = all_events.into_iter().rev().take(capped).collect();
    json!({
        "ok": true,
        "total": total,
        "rewrites": rewrites,
        "denies": denies,
        "byRule": by_rule,
        "bySession": by_session,
        "byCli": by_cli,
        "recent": recent,
    })
}

/// Whether a macOS leaf shell executor (`aux-agent` `bash`, remote `host_exec`)
/// should wrap its `/bin/sh` or `/bin/bash` invocation in `/usr/bin/sandbox-exec`
/// with [`SEATBELT_PROFILE`].
///
/// Enabled on macOS by default when `/usr/bin/sandbox-exec` is present, unless
/// explicitly disabled via `MULTICC_SESSION_SANDBOX=0|false` or
/// `MULTICC_DESKTOP_GUARD_BYPASS=1`.
pub fn macos_leaf_sandbox_available() -> bool {
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
    #[cfg(target_os = "macos")]
    {
        if std::env::var_os(desktop_guard::BYPASS_ENV).is_some_and(|v| !v.is_empty()) {
            return false;
        }
        if let Ok(val) = std::env::var(SANDBOX_ENV) {
            let v = val.trim().to_ascii_lowercase();
            if matches!(v.as_str(), "0" | "false" | "off" | "no") {
                return false;
            }
        }
        Path::new("/usr/bin/sandbox-exec").is_file()
    }
}

/// Whether a single leaf shell command should be wrapped with macOS Seatbelt.
/// Respects both process-level and inline `MULTICC_DESKTOP_GUARD_BYPASS=...`.
pub fn should_sandbox_leaf_command(command: &str) -> bool {
    macos_leaf_sandbox_available() && !command.contains(&format!("{}=", desktop_guard::BYPASS_ENV))
}

/// Whether a `ShellGuardOnly` CLI process should opt into macOS Seatbelt
/// wrapping (`MULTICC_SESSION_SANDBOX=1|true`). Never applied to CLIs that may
/// spawn their own nested Seatbelt sandbox (macOS rejects nested `sandbox_apply`).
pub fn macos_cli_sandbox_opt_in() -> bool {
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
    #[cfg(target_os = "macos")]
    {
        if std::env::var_os(desktop_guard::BYPASS_ENV).is_some_and(|v| !v.is_empty()) {
            return false;
        }
        let Ok(val) = std::env::var(SANDBOX_ENV) else {
            return false;
        };
        let v = val.trim().to_ascii_lowercase();
        matches!(v.as_str(), "1" | "true" | "on" | "yes")
            && Path::new("/usr/bin/sandbox-exec").is_file()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "multicc-session-policy-{tag}-{}-{}",
            std::process::id(),
            crate::random_id::random_uuid_v4().unwrap()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn evaluates_rules_and_persists_structured_audit_summary() {
        let root = temp_root("audit");
        let target = CaptureTarget::McuScript(PathBuf::from("/tmp/mcu.sh"));

        let d1 = evaluate_command_with_target("screencapture -x /tmp/a.png", Some(&target));
        assert!(matches!(
            d1,
            PolicyDecision::Rewrite {
                rule_id: PolicyRuleId::DesktopTcc,
                ..
            }
        ));
        record_decision_from_env(
            "pre_tool_use",
            "screencapture -x /tmp/a.png",
            &d1,
            Some(&root),
            Some("task-1"),
            Some("codex"),
        );

        let d2 = evaluate_command_with_target("osascript -e 'return 1'", Some(&target));
        assert!(matches!(
            d2,
            PolicyDecision::Deny {
                rule_id: PolicyRuleId::DesktopTcc,
                ..
            }
        ));
        record_decision_from_env(
            "host_exec",
            "osascript -e 'return 1'",
            &d2,
            Some(&root),
            Some("task-2"),
            Some("agy"),
        );

        let summary = read_audit_summary(&root, 10);
        assert_eq!(summary["total"], 2);
        assert_eq!(summary["rewrites"], 1);
        assert_eq!(summary["denies"], 1);
        assert_eq!(summary["byRule"]["desktop_tcc"], 2);
        assert_eq!(summary["bySession"]["task-1"], 1);
        assert_eq!(summary["byCli"]["codex"], 1);
        let recent = summary["recent"].as_array().unwrap();
        assert_eq!(recent.len(), 2);
        assert_eq!(recent[0]["action"], "deny");
        assert_eq!(recent[1]["action"], "rewrite");

        let sb = install_seatbelt_profile(&root).unwrap();
        assert!(sb.is_file());
        let text = fs::read_to_string(&sb).unwrap();
        assert!(text.contains("/usr/sbin/screencapture"));
        assert!(text.contains("/usr/bin/osascript"));

        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_seatbelt_blocks_screencapture_and_osascript_at_kernel_level() {
        if !Path::new("/usr/bin/sandbox-exec").is_file() {
            return;
        }
        let out = std::process::Command::new("/usr/bin/sandbox-exec")
            .args([
                "-p",
                SEATBELT_PROFILE,
                "/bin/sh",
                "-c",
                "/usr/sbin/screencapture -x /tmp/multicc-sb-nope.png",
            ])
            .output()
            .unwrap();
        assert!(!out.status.success(), "Seatbelt must deny /usr/sbin/screencapture");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("Operation not permitted") || out.status.code() == Some(126),
            "unexpected stderr: {stderr}"
        );
    }
}

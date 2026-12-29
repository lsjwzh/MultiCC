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
use std::collections::{BTreeMap, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
#[cfg(target_os = "macos")]
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

/// Relative path under `<data_root>` for the structured policy audit log.
pub const AUDIT_LOG_REL: &str = "logs/session-policy-audit.jsonl";

/// Sidecar lock file used to serialize multi-process audit appends & rotations.
#[cfg(unix)]
const AUDIT_LOCK_REL: &str = "logs/.session-policy-audit.lock";

/// Relative path under `<data_root>` for the macOS Seatbelt boundary profile.
pub const SEATBELT_PROFILE_REL: &str = "desktop-guard/session-boundary.sb";

/// Env var exported to session children so audit records identify the active CLI.
pub const CLI_NAME_ENV: &str = "MULTICC_CLI_NAME";

/// Env var controlling the macOS Seatbelt hard boundary.
///
/// Defaults to **OFF** (opt-in via `MULTICC_SESSION_SANDBOX=1|true|on|yes`) on
/// all executors because macOS Seatbelt unconditionally blocks setuid binaries
/// (`/bin/ps`, `sudo`, `ping`, `crontab`) even under `(allow default)` and
/// forbids nested `sandbox_apply` (breaking SwiftPM and sandboxed tests).
pub const SANDBOX_ENV: &str = "MULTICC_SESSION_SANDBOX";

/// Rotate the audit log once it exceeds 5 MiB so disk usage stays bounded.
const MAX_AUDIT_BYTES: u64 = 5 * 1024 * 1024;
const MAX_PREVIEW_CHARS: usize = 200;

static AUDIT_WRITE_LOCK: Mutex<()> = Mutex::new(());

/// Canonical truthy parser shared across policy, hook, and sandbox layers.
/// Only explicit truthy tokens (`1`, `true`, `on`, `yes`, case-insensitive) enable a flag.
pub fn is_truthy_env_value(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "on" | "yes"
    )
}

/// Whether the trusted host process environment explicitly enabled the desktop
/// guard emergency bypass. Model-supplied shell command text is NEVER consulted.
pub fn host_bypass_enabled() -> bool {
    std::env::var(desktop_guard::BYPASS_ENV)
        .ok()
        .is_some_and(|v| is_truthy_env_value(&v))
}

/// macOS deny-only Seatbelt profile: blocks kernel `execve` of known system
/// desktop binaries that trigger macOS TCC prompts attributed to
/// `multicc-gateway`. Note: macOS Seatbelt also denies setuid binaries and
/// nested `sandbox-exec`, so this profile is strictly opt-in (`SANDBOX_ENV=1`).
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
/// On non-macOS hosts, macOS TCC rules do not apply (returns `Allow`).
pub fn evaluate_command(command: &str) -> PolicyDecision {
    #[cfg(not(target_os = "macos"))]
    {
        let _ = command;
        PolicyDecision::Allow
    }
    #[cfg(target_os = "macos")]
    {
        evaluate_command_with_target(command, CaptureTarget::detect().as_ref())
    }
}

/// Deterministic rule evaluation for unit tests and in-process callers.
pub fn evaluate_command_with_target(
    command: &str,
    target: Option<&CaptureTarget>,
) -> PolicyDecision {
    if host_bypass_enabled() {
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

fn looks_like_secret_key(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    [
        "TOKEN",
        "SECRET",
        "PASSWORD",
        "PASSWD",
        "API_KEY",
        "APIKEY",
        "AUTH",
        "COOKIE",
        "CREDENTIAL",
        "PRIVATE_KEY",
    ]
    .iter()
    .any(|needle| upper.contains(needle))
}

fn redact_token_value(tok: &str) -> String {
    // Redact query parameters on URLs (`https://host/path?token=xyz` -> `https://host/path?[REDACTED]`).
    if let Some((prefix, _query)) = tok.split_once('?') {
        if prefix.contains("://") {
            return format!("{prefix}?[REDACTED]");
        }
    }
    // Redact known secret-like env/flag assignments (`FOO_TOKEN=abc`, `--api-key=xyz`).
    if let Some((lhs, rhs)) = tok.split_once('=') {
        if !rhs.is_empty() && looks_like_secret_key(lhs) {
            return format!("{lhs}=[REDACTED]");
        }
    }
    // Redact well-known bearer/API token prefixes.
    let trimmed = tok.trim_matches(|c| matches!(c, '\'' | '"' | ',' | ';'));
    if trimmed.starts_with("sk-")
        || trimmed.starts_with("ghp_")
        || trimmed.starts_with("gho_")
        || trimmed.starts_with("github_pat_")
        || trimmed.starts_with("xoxb-")
        || trimmed.starts_with("xoxp-")
        || trimmed.starts_with("AIza")
    {
        return "[REDACTED]".to_string();
    }
    tok.to_string()
}

/// Redact likely secrets, bearer tokens, and URL query strings before persisting
/// a bounded single-line command preview into the policy audit log.
pub fn sanitize_command_preview(text: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut redact_next = false;
    for tok in text.split_whitespace() {
        if redact_next {
            parts.push("[REDACTED]".to_string());
            redact_next = false;
            continue;
        }
        let lower = tok.to_ascii_lowercase();
        if lower == "bearer" || lower == "basic" || lower == "-u" || lower == "--password" {
            parts.push(tok.to_string());
            redact_next = true;
            continue;
        }
        parts.push(redact_token_value(tok));
    }
    let sanitized = parts.join(" ");
    let single: String = sanitized.chars().take(MAX_PREVIEW_CHARS).collect();
    if sanitized.chars().count() > MAX_PREVIEW_CHARS {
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

#[cfg(unix)]
struct FileLockGuard {
    _file: File,
}

#[cfg(unix)]
fn acquire_audit_file_lock(data_root: &Path) -> Option<FileLockGuard> {
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::AsRawFd;
    let lock_path = data_root.join(AUDIT_LOCK_REL);
    if let Some(parent) = lock_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(&lock_path)
        .ok()?;
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
    if rc == 0 {
        Some(FileLockGuard { _file: file })
    } else {
        None
    }
}

/// Record a policy audit event into `<data_root>/logs/session-policy-audit.jsonl`.
/// Serializes multi-thread and multi-process writes/rotations; best-effort so
/// logging errors never fail the calling tool or hook.
pub fn record_audit(data_root: &Path, event: &PolicyAuditEvent) {
    let Ok(line) = serde_json::to_string(event) else {
        return;
    };
    let path = audit_log_path(data_root);
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }

    let _in_proc = AUDIT_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    #[cfg(unix)]
    let _cross_proc = acquire_audit_file_lock(data_root);

    if let Ok(meta) = fs::metadata(&path) {
        if meta.len() >= MAX_AUDIT_BYTES {
            let rotated = data_root.join("logs/session-policy-audit.prev.jsonl");
            let _ = fs::rename(&path, rotated);
        }
    }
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
            Some(sanitize_command_preview(command)),
            reason.clone(),
        ),
        PolicyDecision::Deny { rule_id, reason } => {
            (rule_id.as_str(), "deny", None, reason.clone())
        }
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
            command_preview: sanitize_command_preview(original_command),
            rewritten_preview,
            reason,
        },
    );
}

/// Stream-read `<data_root>/logs/session-policy-audit.jsonl` and return a bounded
/// summary + most recent events (newest first) for `/api/session-policy/audit`.
pub fn read_audit_summary(data_root: &Path, limit: usize) -> Value {
    let path = audit_log_path(data_root);
    let capped = limit.clamp(1, 500);
    let file = match File::open(&path) {
        Ok(f) => f,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return json!({
                "ok": true,
                "available": true,
                "total": 0,
                "rewrites": 0,
                "denies": 0,
                "byRule": {},
                "byChannel": {},
                "bySession": {},
                "byCli": {},
                "recent": [],
            });
        }
        Err(err) => {
            return json!({
                "ok": false,
                "available": false,
                "error": format!("failed to open policy audit log: {err}"),
                "total": 0,
                "rewrites": 0,
                "denies": 0,
                "byRule": {},
                "byChannel": {},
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
    let mut by_channel: BTreeMap<String, u64> = BTreeMap::new();
    let mut by_session: BTreeMap<String, u64> = BTreeMap::new();
    let mut by_cli: BTreeMap<String, u64> = BTreeMap::new();
    let mut recent_ring: VecDeque<PolicyAuditEvent> = VecDeque::with_capacity(capped);

    for line_res in BufReader::new(file).lines() {
        let Ok(line) = line_res else {
            return json!({
                "ok": false,
                "available": false,
                "error": "failed to read policy audit log",
                "total": total,
                "rewrites": rewrites,
                "denies": denies,
                "byRule": by_rule,
                "byChannel": by_channel,
                "bySession": by_session,
                "byCli": by_cli,
                "recent": [],
            });
        };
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
        *by_channel.entry(ev.channel.clone()).or_default() += 1;
        if let Some(ref sid) = ev.session_id {
            *by_session.entry(sid.clone()).or_default() += 1;
        }
        if let Some(ref cli) = ev.cli {
            *by_cli.entry(cli.clone()).or_default() += 1;
        }
        if recent_ring.len() == capped {
            recent_ring.pop_front();
        }
        recent_ring.push_back(ev);
    }

    let recent: Vec<PolicyAuditEvent> = recent_ring.into_iter().rev().collect();
    json!({
        "ok": true,
        "available": true,
        "total": total,
        "rewrites": rewrites,
        "denies": denies,
        "byRule": by_rule,
        "byChannel": by_channel,
        "bySession": by_session,
        "byCli": by_cli,
        "recent": recent,
    })
}

/// Probe once whether `/usr/bin/sandbox-exec` can actually apply a Seatbelt
/// profile in the current process context (macOS rejects nested `sandbox_apply`
/// with exit 71 if this process is already running inside a sandbox).
pub fn macos_sandbox_applicable() -> bool {
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
    #[cfg(target_os = "macos")]
    {
        static PROBE: OnceLock<bool> = OnceLock::new();
        *PROBE.get_or_init(|| {
            if !Path::new("/usr/bin/sandbox-exec").is_file() {
                return false;
            }
            std::process::Command::new("/usr/bin/sandbox-exec")
                .args(["-p", "(version 1)(allow default)", "/usr/bin/true"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        })
    }
}

/// Whether a macOS leaf shell executor (`aux-agent` `bash`, remote `host_exec`)
/// should wrap its `/bin/sh` or `/bin/bash` invocation in `/usr/bin/sandbox-exec`
/// with [`SEATBELT_PROFILE`].
///
/// Strictly **opt-in** (`MULTICC_SESSION_SANDBOX=1|true|on|yes`) because macOS
/// Seatbelt blocks setuid binaries (`/bin/ps`, `sudo`, `ping`) even under
/// `(allow default)` and forbids nested `sandbox-exec`.
pub fn macos_leaf_sandbox_available() -> bool {
    macos_cli_sandbox_opt_in()
}

/// Whether a single leaf shell command should be wrapped with macOS Seatbelt.
/// Controlled strictly by host-level opt-in (`SANDBOX_ENV=1`); model-supplied
/// command text can NEVER disable Seatbelt.
pub fn should_sandbox_leaf_command(_command: &str) -> bool {
    macos_leaf_sandbox_available()
}

/// Whether a `ShellGuardOnly` CLI process or leaf shell should opt into macOS
/// Seatbelt wrapping (`MULTICC_SESSION_SANDBOX=1|true|on|yes`). Never applied
/// when host bypass is active or when the current process is already sandboxed.
pub fn macos_cli_sandbox_opt_in() -> bool {
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
    #[cfg(target_os = "macos")]
    {
        if host_bypass_enabled() {
            return false;
        }
        let Ok(val) = std::env::var(SANDBOX_ENV) else {
            return false;
        };
        is_truthy_env_value(&val) && macos_sandbox_applicable()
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

        let d2 = evaluate_command_with_target(
            "API_TOKEN=supersecret123 osascript -e 'return 1' https://example.com/x?key=secret",
            Some(&target),
        );
        assert!(matches!(
            d2,
            PolicyDecision::Deny {
                rule_id: PolicyRuleId::DesktopTcc,
                ..
            }
        ));
        record_decision_from_env(
            "host_exec",
            "API_TOKEN=supersecret123 osascript -e 'return 1' https://example.com/x?key=secret",
            &d2,
            Some(&root),
            Some("task-2"),
            Some("agy"),
        );

        let summary = read_audit_summary(&root, 10);
        assert_eq!(summary["ok"], true);
        assert_eq!(summary["available"], true);
        assert_eq!(summary["total"], 2);
        assert_eq!(summary["rewrites"], 1);
        assert_eq!(summary["denies"], 1);
        assert_eq!(summary["byRule"]["desktop_tcc"], 2);
        assert_eq!(summary["byChannel"]["host_exec"], 1);
        assert_eq!(summary["bySession"]["task-1"], 1);
        assert_eq!(summary["byCli"]["codex"], 1);
        let recent = summary["recent"].as_array().unwrap();
        assert_eq!(recent.len(), 2);
        assert_eq!(recent[0]["action"], "deny");
        let preview = recent[0]["commandPreview"].as_str().unwrap();
        assert!(
            !preview.contains("supersecret123"),
            "secret leaked: {preview}"
        );
        assert!(
            !preview.contains("key=secret"),
            "query secret leaked: {preview}"
        );
        assert!(
            preview.contains("[REDACTED]"),
            "missing redaction marker: {preview}"
        );
        assert_eq!(recent[1]["action"], "rewrite");

        let sb = install_seatbelt_profile(&root).unwrap();
        assert!(sb.is_file());
        let text = fs::read_to_string(&sb).unwrap();
        assert!(text.contains("/usr/sbin/screencapture"));
        assert!(text.contains("/usr/bin/osascript"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn truthy_env_parsing_is_strict_and_consistent() {
        for truthy in ["1", "true", "TRUE", "yes", "on", " 1 "] {
            assert!(is_truthy_env_value(truthy), "expected true for {truthy:?}");
        }
        for falsy in ["", "0", "false", "FALSE", "off", "no", "maybe"] {
            assert!(!is_truthy_env_value(falsy), "expected false for {falsy:?}");
        }
    }

    #[test]
    fn audit_summary_distinguishes_missing_from_io_error() {
        let root = temp_root("audit-err");
        // Missing log -> ok: true, available: true, total: 0
        let empty = read_audit_summary(&root, 10);
        assert_eq!(empty["ok"], true);
        assert_eq!(empty["available"], true);
        assert_eq!(empty["total"], 0);

        // Directory at log path -> non-NotFound error -> ok: false, available: false
        let log_path = audit_log_path(&root);
        fs::create_dir_all(&log_path).unwrap();
        let err = read_audit_summary(&root, 10);
        assert_eq!(err["ok"], false);
        assert_eq!(err["available"], false);
        assert!(err["error"].as_str().is_some());

        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_seatbelt_blocks_screencapture_and_osascript_at_kernel_level() {
        if !macos_sandbox_applicable() {
            // Current test runner is already inside a Seatbelt sandbox (macOS
            // forbids nested sandbox_apply); skip rather than false-failing.
            return;
        }
        let ok_cmd = std::process::Command::new("/usr/bin/sandbox-exec")
            .args(["-p", SEATBELT_PROFILE, "/bin/sh", "-c", "echo ok"])
            .output()
            .unwrap();
        assert!(
            ok_cmd.status.success(),
            "Seatbelt must allow benign commands"
        );

        for cmd in [
            "/usr/sbin/screencapture -x /tmp/multicc-sb-nope.png",
            "/usr/bin/osascript -e 'return 1'",
        ] {
            let out = std::process::Command::new("/usr/bin/sandbox-exec")
                .args(["-p", SEATBELT_PROFILE, "/bin/sh", "-c", cmd])
                .output()
                .unwrap();
            assert!(!out.status.success(), "Seatbelt must deny `{cmd}`");
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                stderr.contains("Operation not permitted") || out.status.code() == Some(126),
                "unexpected stderr for `{cmd}`: {stderr}"
            );
        }
    }
}

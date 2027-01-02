//! PreToolUse desktop-guard hook evaluator and auto-rewriter.
//!
//! Invoked by Claude Code and Codex `PreToolUse` hooks via
//! `multicc-gateway desktop-guard-hook`. Inspects shell commands before the
//! shell even starts so direct invocations of `screencapture` (including
//! `/usr/sbin/screencapture`), `osascript`, `cliclick`, or inline
//! CoreGraphics/ScreenCaptureKit capture snippets cannot trigger macOS TCC
//! prompts attributed to `multicc-gateway`.
//!
//! Behaviour:
//! - Clean, single-target PNG `screencapture` calls (when no forbidden tool
//!   appears in the same command and an agent capture target is available) are
//!   automatically rewritten via `hookSpecificOutput.updatedInput` to route
//!   through `mcu.sh snap` / `multicc-agent snap`.
//! - `osascript`, `cliclick`, inline CoreGraphics/ScreenCaptureKit capture, and
//!   complex/unsupported `screencapture` calls (e.g. `-i`, `-l`, `-c`, `-v`,
//!   multi-display loops) are denied with an actionable `mcu.sh` / `mbrowser`
//!   correction hint.
//! - Non-shell tools, read-only mentions (`grep screencapture`, `git log`,
//!   `cat`), and commands carrying `MULTICC_DESKTOP_GUARD_BYPASS=1` pass
//!   through untouched (`None`).

use crate::cli_tools_runtime::shell_quote;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// Subcommand name handled by `multicc-gateway` for `PreToolUse` evaluation.
pub const HOOK_COMMAND: &str = "desktop-guard-hook";

const REWRITE_REASON: &str = "multicc desktop guard: auto-rewrote direct screencapture to MultiCC Agent (mcu.sh) so macOS TCC does not prompt Screen Recording for multicc-gateway.";

/// Direct in-process decision returned by [`inspect_command`] for built-in
/// shell executors (`aux-agent`, `host_exec`, `acp_transport`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandAction {
    Allow,
    Rewrite { command: String, reason: String },
    Deny { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureTarget {
    /// Route through `bash '<mcu.sh>' snap ...` (handles relative & absolute paths).
    McuScript(PathBuf),
    /// Route directly through `'<multicc-agent>' snap ...` (absolute `.png` paths only).
    AgentBin(PathBuf),
}

impl CaptureTarget {
    /// Discover the preferred MultiCC Agent capture target on this host.
    pub fn detect() -> Option<Self> {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        if let Some(ref home) = home {
            let mcu = home.join(".agents/skills/multicc-computer-use/scripts/mcu.sh");
            if mcu.is_file() {
                return Some(Self::McuScript(mcu));
            }
        }
        let agent = std::env::var_os("MULTICC_AGENT_BIN")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| home.map(|h| h.join(".multicc/bin/multicc-agent")));
        if let Some(path) = agent {
            if path.is_file() {
                return Some(Self::AgentBin(path));
            }
        }
        None
    }

    fn format_snap(&self, out_path: &str, crop: Option<(u32, u32, u32, u32)>) -> Option<String> {
        match self {
            Self::McuScript(mcu) => {
                let mcu_q = shell_quote(&mcu.to_string_lossy());
                let out_q = shell_quote(out_path);
                match crop {
                    Some((x, y, w, h)) => Some(format!(
                        "bash {mcu_q} --agent-only snap-hires {out_q} {w} {h} {x} {y}"
                    )),
                    None => Some(format!("bash {mcu_q} --agent-only snap {out_q}")),
                }
            }
            Self::AgentBin(bin) => {
                // `multicc-agent snap` requires an absolute `.png` path.
                if !out_path.starts_with('/') {
                    return None;
                }
                let bin_q = shell_quote(&bin.to_string_lossy());
                let out_q = shell_quote(out_path);
                match crop {
                    Some((x, y, w, h)) => Some(format!("{bin_q} snap {out_q} {x} {y} {w} {h}")),
                    None => Some(format!("{bin_q} snap {out_q}")),
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TokenKind {
    Word,
    Separator,
    Redirect,
}

#[derive(Debug, Clone)]
struct Token {
    start: usize,
    end: usize,
    text: String,
    kind: TokenKind,
    had_quotes: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Violation {
    Osascript,
    Cliclick,
    ScreencaptureUnsupported,
    InlineCaptureApi,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RewriteSpan {
    start: usize,
    end: usize,
    replacement: String,
}

#[derive(Debug, Default)]
struct Analysis {
    violations: Vec<Violation>,
    rewrites: Vec<RewriteSpan>,
}

/// Inspect a raw shell command string directly in-process (used by built-in
/// shell executors such as `multicc-aux-agent`, `host_exec`, and ACP
/// permission handlers that do not go through an external CLI hook).
pub fn inspect_command(command: &str) -> CommandAction {
    if crate::session_policy::host_bypass_enabled() {
        return CommandAction::Allow;
    }
    inspect_command_with_target(command, CaptureTarget::detect().as_ref())
}

/// Deterministic in-process command inspection for unit tests and host runners.
pub fn inspect_command_with_target(command: &str, target: Option<&CaptureTarget>) -> CommandAction {
    if command.trim().is_empty() {
        return CommandAction::Allow;
    }
    let analysis = analyze_command(command, target, 0);
    if !analysis.violations.is_empty() {
        return CommandAction::Deny {
            reason: format_deny_reason(&analysis.violations),
        };
    }
    if !analysis.rewrites.is_empty() {
        if let Some(rewritten) = apply_rewrites(command, &analysis.rewrites) {
            if rewritten != command {
                return CommandAction::Rewrite {
                    command: rewritten,
                    reason: REWRITE_REASON.to_string(),
                };
            }
        }
    }
    CommandAction::Allow
}

/// Evaluate a Claude Code / Codex / Agy / CodeBuddy / Pi / OpenCode
/// `PreToolUse` hook payload read from stdin.
///
/// Returns `Some(json_line)` when the hook wants to auto-rewrite or deny the
/// tool call, or `None` to pass through silently. Emits a structured audit
/// record directly from the policy decision (no JSON round-trip parsing).
pub fn evaluate_pre_tool_use(stdin_json: &str) -> Option<String> {
    if crate::session_policy::host_bypass_enabled() {
        return None;
    }
    let (orig_cmd, decision, out) =
        evaluate_pre_tool_use_structured(stdin_json, CaptureTarget::detect().as_ref())?;
    crate::session_policy::record_decision_from_env(
        "pre_tool_use",
        &orig_cmd,
        &decision,
        None,
        None,
        None,
    );
    out
}

/// Pure, deterministic entrypoint for unit tests and host evaluation.
pub fn evaluate_pre_tool_use_with_target(
    stdin_json: &str,
    target: Option<&CaptureTarget>,
) -> Option<String> {
    evaluate_pre_tool_use_structured(stdin_json, target).and_then(|(_, _, out)| out)
}

/// Evaluate an Antigravity (`agy`) `hooks.json` `PreToolUse` payload.
///
/// Agy posts camelCase protojson (`toolCall.name` / `toolCall.args.CommandLine`)
/// and expects `{decision, reason, overwrite}` output. Always emits a JSON
/// object: `{}` passes through unchanged, `{"decision":"deny",...}` blocks,
/// and `{"decision":"allow","overwrite":{"CommandLine":...}}` rewrites.
pub fn evaluate_agy_pre_tool_use(stdin_json: &str) -> String {
    if crate::session_policy::host_bypass_enabled() {
        return "{}".to_owned();
    }
    let target = CaptureTarget::detect();
    let (command, decision, out) =
        evaluate_agy_pre_tool_use_structured(stdin_json, target.as_ref());
    if let Some(command) = command {
        crate::session_policy::record_decision_from_env(
            "pre_tool_use",
            &command,
            &decision,
            None,
            None,
            None,
        );
    }
    out
}

/// Pure, deterministic Antigravity hook entrypoint for unit tests.
pub fn evaluate_agy_pre_tool_use_with_target(
    stdin_json: &str,
    target: Option<&CaptureTarget>,
) -> String {
    evaluate_agy_pre_tool_use_structured(stdin_json, target).2
}

fn evaluate_agy_pre_tool_use_structured(
    stdin_json: &str,
    target: Option<&CaptureTarget>,
) -> (
    Option<String>,
    crate::session_policy::PolicyDecision,
    String,
) {
    let allow = (
        None,
        crate::session_policy::PolicyDecision::Allow,
        "{}".to_owned(),
    );
    let Ok(payload) = serde_json::from_str::<Value>(stdin_json) else {
        return allow;
    };
    let Some(tool_call) = payload
        .get("toolCall")
        .or_else(|| payload.get("tool_call"))
        .and_then(Value::as_object)
    else {
        return allow;
    };
    let Some(name) = tool_call
        .get("name")
        .or_else(|| tool_call.get("toolName"))
        .and_then(Value::as_str)
    else {
        return allow;
    };
    if !is_shell_tool(name) {
        return allow;
    }
    let Some(args) = tool_call
        .get("args")
        .or_else(|| tool_call.get("arguments"))
        .and_then(Value::as_object)
    else {
        return allow;
    };
    let (cmd_key, command) = if let Some(cmd) = args.get("CommandLine").and_then(Value::as_str) {
        ("CommandLine", cmd)
    } else if let Some(cmd) = args.get("command").and_then(Value::as_str) {
        ("command", cmd)
    } else if let Some(cmd) = args.get("cmd").and_then(Value::as_str) {
        ("cmd", cmd)
    } else {
        return allow;
    };
    let decision = crate::session_policy::evaluate_command_with_target(command, target);
    let out = match &decision {
        crate::session_policy::PolicyDecision::Allow => "{}".to_owned(),
        crate::session_policy::PolicyDecision::Deny { reason, .. } => {
            json!({"decision": "deny", "reason": reason}).to_string()
        }
        crate::session_policy::PolicyDecision::Rewrite {
            command: rewritten,
            reason,
            ..
        } => {
            let mut overwrite = serde_json::Map::new();
            overwrite.insert(cmd_key.to_owned(), Value::String(rewritten.clone()));
            json!({
                "decision": "allow",
                "reason": reason,
                "overwrite": Value::Object(overwrite),
            })
            .to_string()
        }
    };
    (Some(command.to_owned()), decision, out)
}

fn evaluate_pre_tool_use_structured(
    stdin_json: &str,
    target: Option<&CaptureTarget>,
) -> Option<(
    String,
    crate::session_policy::PolicyDecision,
    Option<String>,
)> {
    let payload: Value = serde_json::from_str(stdin_json).ok()?;
    let tool_name = payload
        .get("tool_name")
        .or_else(|| payload.get("toolName"))
        .and_then(Value::as_str);
    if let Some(name) = tool_name {
        if !is_shell_tool(name) {
            return None;
        }
    }
    let tool_input = payload
        .get("tool_input")
        .or_else(|| payload.get("toolInput"))?;
    let input_obj = tool_input.as_object()?;
    let (cmd_key, command) = if let Some(cmd) = input_obj.get("command").and_then(Value::as_str) {
        ("command", cmd)
    } else if let Some(cmd) = input_obj.get("CommandLine").and_then(Value::as_str) {
        ("CommandLine", cmd)
    } else {
        let cmd = input_obj.get("cmd").and_then(Value::as_str)?;
        ("cmd", cmd)
    };

    let decision = crate::session_policy::evaluate_command_with_target(command, target);
    let out = match &decision {
        crate::session_policy::PolicyDecision::Allow => None,
        crate::session_policy::PolicyDecision::Deny { reason, .. } => Some(
            json!({
                "hookSpecificOutput": {
                    "hookEventName": "PreToolUse",
                    "permissionDecision": "deny",
                    "permissionDecisionReason": reason,
                }
            })
            .to_string(),
        ),
        crate::session_policy::PolicyDecision::Rewrite {
            command: rewritten,
            reason,
            ..
        } => {
            // Deliberately omit `"permissionDecision": "allow"` so native CLI
            // permission checks still run on the rewritten command instead of
            // auto-approving it.
            let mut updated = input_obj.clone();
            updated.insert(cmd_key.to_string(), Value::String(rewritten.clone()));
            Some(
                json!({
                    "hookSpecificOutput": {
                        "hookEventName": "PreToolUse",
                        "updatedInput": Value::Object(updated),
                        "additionalContext": reason,
                    }
                })
                .to_string(),
            )
        }
    };
    Some((command.to_string(), decision, out))
}

fn is_shell_tool(name: &str) -> bool {
    matches!(
        name.trim().to_ascii_lowercase().as_str(),
        "bash"
            | "shell"
            | "shell_command"
            | "exec_command"
            | "local_shell"
            | "run_command"
            | "terminal"
    )
}

fn format_deny_reason(violations: &[Violation]) -> String {
    let has_osa = violations.contains(&Violation::Osascript);
    let has_cli = violations.contains(&Violation::Cliclick);
    let has_sc = violations.contains(&Violation::ScreencaptureUnsupported);
    let has_inline = violations.contains(&Violation::InlineCaptureApi);

    let mut blocked = Vec::new();
    if has_sc {
        blocked.push("screencapture");
    }
    if has_osa {
        blocked.push("osascript");
    }
    if has_cli {
        blocked.push("cliclick");
    }
    if has_inline {
        blocked.push("direct CoreGraphics/ScreenCaptureKit capture");
    }

    let mut advice = Vec::new();
    if has_sc || has_inline {
        advice.push(
            "screenshots: use the `desktop_snap` router tool or `bash \"$HOME/.agents/skills/multicc-computer-use/scripts/mcu.sh\" --agent-only snap /abs/path.png`",
        );
    }
    if has_osa {
        advice.push(
            "desktop/app inspection & control: `desktop_inspect` or `mcu.sh see|click-el|press|snap`, or for Chrome use `multicc-browser` (mbrowser)",
        );
    }
    if has_cli {
        advice.push("pointer/keyboard input: `mcu.sh click|dclick|rclick|type|press`");
    }

    format!(
        "multicc desktop guard: blocked {} (macOS TCC attributes direct desktop capture/UI-automation calls to multicc-gateway and re-prompts Screen Recording/Accessibility). Route through MultiCC Agent instead — {}.",
        blocked.join(", "),
        advice.join("; "),
    )
}

fn apply_rewrites(src: &str, spans: &[RewriteSpan]) -> Option<String> {
    let mut ordered = spans.to_vec();
    ordered.sort_by_key(|s| s.start);
    // Reject overlapping spans rather than corrupting the command string.
    for pair in ordered.windows(2) {
        if pair[0].end > pair[1].start {
            return None;
        }
    }
    let mut out = src.to_string();
    for span in ordered.into_iter().rev() {
        if span.end > out.len()
            || !out.is_char_boundary(span.start)
            || !out.is_char_boundary(span.end)
        {
            return None;
        }
        out.replace_range(span.start..span.end, &span.replacement);
    }
    Some(out)
}

fn analyze_command(cmd: &str, target: Option<&CaptureTarget>, depth: usize) -> Analysis {
    let mut out = Analysis::default();
    if depth > 4 {
        return out;
    }

    let tokens = lex_shell(cmd);

    // Split into simple command segments delimited by Separator tokens.
    let mut seg_start = 0usize;
    let mut non_empty_segments = 0usize;
    while seg_start < tokens.len() {
        let mut seg_end = seg_start;
        while seg_end < tokens.len() && tokens[seg_end].kind != TokenKind::Separator {
            seg_end += 1;
        }
        let seg = &tokens[seg_start..seg_end];
        if !seg.is_empty() {
            non_empty_segments += 1;
        }
        analyze_segment(cmd, seg, target, depth, &mut out);
        seg_start = seg_end + 1;
    }

    // Never auto-rewrite inside compound chains (`&&`, `||`, `;`, `|`, `\n`):
    // rewriting a sub-segment in place risks dropping redirections or altering
    // approval boundaries for unrelated commands. Deny instead so the caller
    // invokes `desktop_snap` or `mcu.sh --agent-only snap` cleanly on its own.
    if non_empty_segments > 1 && !out.rewrites.is_empty() {
        out.rewrites.clear();
        out.violations.push(Violation::ScreencaptureUnsupported);
    }

    // Also inspect command substitutions `$(...)` and `` `...` `` anywhere in
    // non-single-quoted portions of `cmd`. Violations inside command
    // substitutions always deny (never attempt unsafe nested span rewrites).
    for sub in extract_command_substitutions(cmd) {
        let sub_analysis = analyze_command(&sub, target, depth + 1);
        out.violations.extend(sub_analysis.violations);
        if !sub_analysis.rewrites.is_empty() {
            out.violations.push(Violation::ScreencaptureUnsupported);
        }
    }

    out
}

fn analyze_segment(
    full_cmd: &str,
    seg: &[Token],
    target: Option<&CaptureTarget>,
    depth: usize,
    out: &mut Analysis,
) {
    if seg.is_empty() {
        return;
    }

    // Strip redirects (and their immediately following target word) to obtain
    // the logical argv tokens of this simple command.
    let mut words: Vec<&Token> = Vec::with_capacity(seg.len());
    let mut has_redirects = false;
    let mut i = 0usize;
    while i < seg.len() {
        match seg[i].kind {
            TokenKind::Redirect => {
                has_redirects = true;
                // Standalone redirection operators like `>`, `>>`, `2>`, `<`
                // consume the next word as their target unless it's `2>&1` /
                // `>&-` / embedded.
                let r = seg[i].text.as_str();
                let consumes_next = !r.contains(">&")
                    && !r.contains("<&")
                    && (r.ends_with('>') || r.ends_with('<') || r == "<<-");
                i += if consumes_next { 2 } else { 1 };
            }
            TokenKind::Word => {
                words.push(&seg[i]);
                i += 1;
            }
            TokenKind::Separator => {
                i += 1;
            }
        }
    }

    if words.is_empty() {
        return;
    }

    // Skip leading shell keywords and inline env assignments.
    // Note: inline `MULTICC_DESKTOP_GUARD_BYPASS=...` in model-generated command
    // text is intentionally NOT honored — bypass is host-process-only.
    let mut idx = 0usize;
    while idx < words.len() {
        let w = words[idx].text.as_str();
        if is_env_assignment(w) {
            idx += 1;
            continue;
        }
        if matches!(
            w,
            "if" | "then"
                | "else"
                | "elif"
                | "fi"
                | "do"
                | "done"
                | "while"
                | "until"
                | "!"
                | "time"
                | "nohup"
                | "command"
                | "builtin"
                | "exec"
                | "{"
                | "}"
        ) {
            idx += 1;
            continue;
        }
        if w == "sudo" {
            idx += 1;
            while idx < words.len() && words[idx].text.starts_with('-') {
                let flag = words[idx].text.as_str();
                idx += if matches!(flag, "-u" | "-g" | "-C" | "-h" | "-p") {
                    2
                } else {
                    1
                };
            }
            continue;
        }
        if w == "env" || basename(w) == "env" {
            idx += 1;
            while idx < words.len() {
                let arg = words[idx].text.as_str();
                if arg == "--" {
                    idx += 1;
                    break;
                }
                if is_env_assignment(arg) {
                    idx += 1;
                } else if arg == "-u" || arg == "-C" || arg == "-S" {
                    idx += 2;
                } else if arg.starts_with('-') {
                    idx += 1;
                } else {
                    break;
                }
            }
            continue;
        }
        break;
    }

    if idx >= words.len() {
        return;
    }

    let exec_tok = words[idx];
    let exe = basename(&exec_tok.text);
    let args = &words[idx + 1..];

    // Unwrap nested shells like `/bin/zsh -lc '...'`, `bash -c "..."`, `sh -c '...'`.
    if matches!(exe, "sh" | "bash" | "zsh" | "dash" | "ksh") {
        if let Some(script_tok) = find_shell_c_arg(args) {
            let inner = analyze_command(&script_tok.text, target, depth + 1);
            out.violations.extend(inner.violations);
            if !inner.rewrites.is_empty() {
                if !has_redirects {
                    if let Some(rewritten_inner) = apply_rewrites(&script_tok.text, &inner.rewrites)
                    {
                        out.rewrites.push(RewriteSpan {
                            start: script_tok.start,
                            end: script_tok.end,
                            replacement: shell_quote(&rewritten_inner),
                        });
                        return;
                    }
                }
                out.violations.push(Violation::ScreencaptureUnsupported);
            }
            return;
        }
    }

    match exe {
        "screencapture" => {
            if !has_redirects {
                if let Some((out_path, crop)) = parse_simple_screencapture(args) {
                    if let Some(replacement) = target.and_then(|t| t.format_snap(&out_path, crop)) {
                        let span_end = args.last().map_or(exec_tok.end, |t| t.end);
                        if span_end <= full_cmd.len() {
                            out.rewrites.push(RewriteSpan {
                                start: exec_tok.start,
                                end: span_end,
                                replacement,
                            });
                            return;
                        }
                    }
                }
            }
            out.violations.push(Violation::ScreencaptureUnsupported);
        }
        "osascript" => {
            out.violations.push(Violation::Osascript);
        }
        "cliclick" => {
            out.violations.push(Violation::Cliclick);
        }
        "python" | "python3" | "swift" | "swiftc" | "osacompile" => {
            let is_inline =
                exe == "osacompile" || args.iter().any(|t| matches!(t.text.as_str(), "-c" | "-e"));
            if is_inline && args.iter().any(|t| contains_capture_api(&t.text)) {
                out.violations.push(Violation::InlineCaptureApi);
            }
        }
        _ => {}
    }
}

fn find_shell_c_arg<'a>(args: &[&'a Token]) -> Option<&'a Token> {
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].text.as_str();
        if a == "--" {
            return None;
        }
        if a.starts_with('-') && !a.starts_with("--") && a.chars().skip(1).any(|c| c == 'c') {
            return args.get(i + 1).copied();
        }
        if !a.starts_with('-') {
            return None;
        }
        i += 1;
    }
    None
}

/// Parse simple, unambiguous `screencapture` invocations that map cleanly to
/// `mcu.sh snap` / `mcu.sh snap-hires`. Any interactive, window, clipboard,
/// video, multi-display (`-D2`, `-D$d`), or variable-path call returns `None`
/// so the hook denies it instead of producing a broken rewrite.
type CropRect = (u32, u32, u32, u32);

fn parse_simple_screencapture(args: &[&Token]) -> Option<(String, Option<CropRect>)> {
    let mut crop: Option<CropRect> = None;
    let mut output: Option<String> = None;
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].text.as_str();
        if a == "--" {
            i += 1;
            continue;
        }
        if a.starts_with('-') && a.len() > 1 {
            // Combined simple flags like -xm or -mx.
            if a.chars().skip(1).all(|c| matches!(c, 'x' | 'm')) {
                i += 1;
                continue;
            }
            if a == "-t" {
                let fmt = args.get(i + 1)?.text.as_str();
                if !fmt.eq_ignore_ascii_case("png") {
                    return None;
                }
                i += 2;
                continue;
            }
            if let Some(rest) = a.strip_prefix("-t") {
                if !rest.eq_ignore_ascii_case("png") {
                    return None;
                }
                i += 1;
                continue;
            }
            if a == "-T" {
                let secs = args.get(i + 1)?.text.as_str();
                if secs != "0" {
                    return None;
                }
                i += 2;
                continue;
            }
            if let Some(rest) = a.strip_prefix("-T") {
                if rest != "0" {
                    return None;
                }
                i += 1;
                continue;
            }
            if a == "-D" {
                let disp = args.get(i + 1)?.text.as_str();
                if disp != "1" {
                    return None;
                }
                i += 2;
                continue;
            }
            if let Some(rest) = a.strip_prefix("-D") {
                if rest != "1" {
                    return None;
                }
                i += 1;
                continue;
            }
            if a == "-R" {
                let rect = args.get(i + 1)?.text.as_str();
                crop = Some(parse_rect(rect)?);
                i += 2;
                continue;
            }
            if let Some(rest) = a.strip_prefix("-R") {
                crop = Some(parse_rect(rest)?);
                i += 1;
                continue;
            }
            // Any other flag (-i, -c, -l, -v, -o, -p, etc.) is unsupported for
            // automatic rewrite -> deny with mcu.sh guidance.
            return None;
        }

        if output.is_some() {
            // Multiple output paths -> unsupported.
            return None;
        }
        // Reject unexpanded shell variables/globs in the output filename.
        if !args[i].had_quotes && a.contains(['$', '*', '?', '`', '[', ']']) {
            return None;
        }
        if a.contains(['$', '`']) {
            return None;
        }
        if !a.to_ascii_lowercase().ends_with(".png") {
            return None;
        }
        output = Some(a.to_string());
        i += 1;
    }

    output.map(|path| (path, crop))
}

fn parse_rect(raw: &str) -> Option<(u32, u32, u32, u32)> {
    let mut parts = raw.split(',');
    let x: u32 = parts.next()?.parse().ok()?;
    let y: u32 = parts.next()?.parse().ok()?;
    let w: u32 = parts.next()?.parse().ok()?;
    let h: u32 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || w == 0 || h == 0 {
        return None;
    }
    Some((x, y, w, h))
}

fn contains_capture_api(text: &str) -> bool {
    const APIS: &[&str] = &[
        "CGWindowListCreateImage",
        "CGDisplayCreateImage",
        "SCShareableContent",
        "CGRequestScreenCaptureAccess",
        "ScreenCaptureKit",
    ];
    APIS.iter().any(|api| text.contains(api))
}

fn basename(path: &str) -> &str {
    Path::new(path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(path)
}

fn is_env_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    !name.is_empty()
        && name
            .bytes()
            .enumerate()
            .all(|(i, b)| b == b'_' || b.is_ascii_alphabetic() || (i > 0 && b.is_ascii_digit()))
}

fn lex_shell(input: &str) -> Vec<Token> {
    let bytes = input.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    let mut pending_heredocs: Vec<(String, bool)> = Vec::new();
    let mut expect_heredoc_delim: Option<bool> = None;

    while i < bytes.len() {
        // Skip horizontal whitespace.
        if matches!(bytes[i], b' ' | b'\t' | b'\r') {
            i += 1;
            continue;
        }
        // Comments run to newline.
        if bytes[i] == b'#' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Separators.
        if matches!(bytes[i], b'\n' | b';' | b'(' | b')') {
            let start = i;
            let is_newline = bytes[i] == b'\n';
            i += 1;
            out.push(Token {
                start,
                end: i,
                text: input[start..i].to_string(),
                kind: TokenKind::Separator,
                had_quotes: false,
            });
            // Skip queued heredoc bodies immediately after the newline so literal
            // document data inside `cat <<'EOF' ... EOF` is never parsed as commands.
            if is_newline && !pending_heredocs.is_empty() {
                for (delim, strip_tabs) in pending_heredocs.drain(..) {
                    while i < bytes.len() {
                        let line_start = i;
                        while i < bytes.len() && bytes[i] != b'\n' {
                            i += 1;
                        }
                        let raw_line = &input[line_start..i];
                        let line_no_cr = raw_line.strip_suffix('\r').unwrap_or(raw_line);
                        let candidate = if strip_tabs {
                            line_no_cr.trim_start_matches('\t')
                        } else {
                            line_no_cr
                        };
                        if i < bytes.len() && bytes[i] == b'\n' {
                            i += 1;
                        }
                        if candidate == delim {
                            break;
                        }
                    }
                }
            }
            continue;
        }
        if bytes[i] == b'&' {
            let start = i;
            if i + 1 < bytes.len() && bytes[i + 1] == b'&' {
                i += 2;
                out.push(Token {
                    start,
                    end: i,
                    text: "&&".to_string(),
                    kind: TokenKind::Separator,
                    had_quotes: false,
                });
            } else if i + 1 < bytes.len() && bytes[i + 1] == b'>' {
                i += 2;
                if i < bytes.len() && bytes[i] == b'>' {
                    i += 1;
                }
                out.push(Token {
                    start,
                    end: i,
                    text: input[start..i].to_string(),
                    kind: TokenKind::Redirect,
                    had_quotes: false,
                });
            } else {
                i += 1;
                out.push(Token {
                    start,
                    end: i,
                    text: "&".to_string(),
                    kind: TokenKind::Separator,
                    had_quotes: false,
                });
            }
            continue;
        }
        if bytes[i] == b'|' {
            let start = i;
            if i + 1 < bytes.len() && matches!(bytes[i + 1], b'|' | b'&') {
                i += 2;
            } else {
                i += 1;
            }
            out.push(Token {
                start,
                end: i,
                text: input[start..i].to_string(),
                kind: TokenKind::Separator,
                had_quotes: false,
            });
            continue;
        }
        // Redirections starting with `<`, `>`, or `<fd><` / `<fd>>`.
        if matches!(bytes[i], b'<' | b'>')
            || (bytes[i].is_ascii_digit()
                && i + 1 < bytes.len()
                && matches!(bytes[i + 1], b'<' | b'>'))
        {
            let start = i;
            if bytes[i].is_ascii_digit() {
                i += 1;
            }
            let op = bytes[i];
            i += 1;
            if i < bytes.len() && (bytes[i] == op || bytes[i] == b'&') {
                let second = bytes[i];
                i += 1;
                if second == b'&' {
                    while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'-') {
                        i += 1;
                    }
                } else if op == b'<' && i < bytes.len() && bytes[i] == b'<' {
                    // Here-string `<<<` (not a heredoc).
                    i += 1;
                } else if op == b'<' && second == b'<' {
                    // Heredoc `<<` or `<<-`.
                    let strip_tabs = if i < bytes.len() && bytes[i] == b'-' {
                        i += 1;
                        true
                    } else {
                        false
                    };
                    expect_heredoc_delim = Some(strip_tabs);
                }
            }
            out.push(Token {
                start,
                end: i,
                text: input[start..i].to_string(),
                kind: TokenKind::Redirect,
                had_quotes: false,
            });
            continue;
        }

        // Word token (with single/double quotes and backslash escapes).
        let start = i;
        let mut text = String::new();
        let mut had_quotes = false;
        while i < bytes.len() {
            let b = bytes[i];
            if matches!(
                b,
                b' ' | b'\t' | b'\r' | b'\n' | b';' | b'|' | b'&' | b'(' | b')' | b'<' | b'>'
            ) {
                break;
            }
            if b == b'\'' {
                had_quotes = true;
                i += 1;
                let q_start = i;
                while i < bytes.len() && bytes[i] != b'\'' {
                    i += 1;
                }
                text.push_str(&input[q_start..i]);
                if i < bytes.len() {
                    i += 1;
                }
            } else if b == b'"' {
                had_quotes = true;
                i += 1;
                while i < bytes.len() && bytes[i] != b'"' {
                    if bytes[i] == b'\\' && i + 1 < bytes.len() {
                        let next = bytes[i + 1];
                        if matches!(next, b'"' | b'\\' | b'$' | b'`' | b'\n') {
                            text.push(next as char);
                            i += 2;
                            continue;
                        }
                    }
                    let ch = input[i..].chars().next().unwrap();
                    text.push(ch);
                    i += ch.len_utf8();
                }
                if i < bytes.len() {
                    i += 1;
                }
            } else if b == b'\\' && i + 1 < bytes.len() {
                i += 1;
                let ch = input[i..].chars().next().unwrap();
                text.push(ch);
                i += ch.len_utf8();
            } else {
                let ch = input[i..].chars().next().unwrap();
                text.push(ch);
                i += ch.len_utf8();
            }
        }
        if let Some(strip_tabs) = expect_heredoc_delim.take() {
            if !text.is_empty() {
                pending_heredocs.push((text.clone(), strip_tabs));
            }
        }
        out.push(Token {
            start,
            end: i,
            text,
            kind: TokenKind::Word,
            had_quotes,
        });
    }

    out
}

fn extract_command_substitutions(input: &str) -> Vec<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    let mut in_single = false;
    let mut in_double = false;

    while i < bytes.len() {
        let b = bytes[i];
        if !in_single && b == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if !in_double && b == b'\'' {
            in_single = !in_single;
            i += 1;
            continue;
        }
        if !in_single && b == b'"' {
            in_double = !in_double;
            i += 1;
            continue;
        }
        if !in_single && b == b'$' && i + 1 < bytes.len() && bytes[i + 1] == b'(' {
            i += 2;
            let start = i;
            let mut depth = 1usize;
            while i < bytes.len() && depth > 0 {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'(' {
                    depth += 1;
                } else if bytes[i] == b')' {
                    depth -= 1;
                    if depth == 0 {
                        out.push(input[start..i].to_string());
                        i += 1;
                        break;
                    }
                }
                i += 1;
            }
            continue;
        }
        if !in_single && b == b'`' {
            i += 1;
            let start = i;
            while i < bytes.len() && bytes[i] != b'`' {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                i += 1;
            }
            if i < bytes.len() {
                out.push(input[start..i].to_string());
                i += 1;
            }
            continue;
        }
        i += 1;
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mcu_target() -> CaptureTarget {
        CaptureTarget::McuScript(PathBuf::from(
            "/home/u/.agents/skills/multicc-computer-use/scripts/mcu.sh",
        ))
    }

    fn hook_input(tool: &str, command: &str) -> String {
        json!({
            "hook_event_name": "PreToolUse",
            "tool_name": tool,
            "tool_input": {
                "command": command,
                "description": "test cmd"
            }
        })
        .to_string()
    }

    #[test]
    fn auto_rewrites_single_screencapture_without_auto_allow_and_denies_compound_chains() {
        // Single simple screencapture wrapped in `zsh -lc` rewrites to `--agent-only`
        // and deliberately omits `permissionDecision: "allow"` so native approval persists.
        let single = "/bin/zsh -lc 'screencapture -x /tmp/eronmind/a.png'";
        let out =
            evaluate_pre_tool_use_with_target(&hook_input("Bash", single), Some(&mcu_target()))
                .expect("should auto-rewrite");
        let parsed: Value = serde_json::from_str(&out).unwrap();
        let h = &parsed["hookSpecificOutput"];
        assert_eq!(h["hookEventName"], "PreToolUse");
        assert!(
            h.get("permissionDecision").is_none(),
            "rewrite must not auto-allow: {h}"
        );
        let updated_cmd = h["updatedInput"]["command"].as_str().unwrap();
        assert!(updated_cmd.contains("mcu.sh"), "got: {updated_cmd}");
        assert!(updated_cmd.contains("--agent-only"), "got: {updated_cmd}");
        assert!(updated_cmd.contains("snap"), "got: {updated_cmd}");
        assert!(
            updated_cmd.contains("/tmp/eronmind/a.png"),
            "got: {updated_cmd}"
        );
        assert!(!updated_cmd.contains("screencapture"), "got: {updated_cmd}");
        assert_eq!(h["updatedInput"]["description"], "test cmd");

        // Compound command chains containing screencapture are denied (never auto-allowed).
        let compound = "/bin/zsh -lc 'mkdir -p /tmp/eronmind && screencapture -x /tmp/eronmind/a.png && ls -la /tmp/eronmind/a.png'";
        let out =
            evaluate_pre_tool_use_with_target(&hook_input("Bash", compound), Some(&mcu_target()))
                .expect("compound chain should deny");
        let parsed: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed["hookSpecificOutput"]["permissionDecision"], "deny");
    }

    #[test]
    fn auto_rewrites_absolute_screencapture_with_region() {
        let cmd = "/usr/sbin/screencapture -x -R 10,20,300,400 /tmp/crop.png";
        let out = evaluate_pre_tool_use_with_target(&hook_input("Bash", cmd), Some(&mcu_target()))
            .expect("should auto-rewrite");
        let parsed: Value = serde_json::from_str(&out).unwrap();
        let h = &parsed["hookSpecificOutput"];
        assert!(h.get("permissionDecision").is_none());
        let updated = h["updatedInput"]["command"].as_str().unwrap();
        assert!(updated.contains("--agent-only"), "got: {updated}");
        assert!(updated.contains("snap-hires"), "got: {updated}");
        assert!(updated.contains("300 400 10 20"), "got: {updated}");
        assert!(updated.contains("/tmp/crop.png"), "got: {updated}");
    }

    #[test]
    fn denies_multi_display_loop_screencapture() {
        let cmd = "/bin/zsh -lc 'for d in 1 2 3; do screencapture -x -D$d /tmp/screen-d$d.png 2>/dev/null; done'";
        let out = evaluate_pre_tool_use_with_target(&hook_input("Bash", cmd), Some(&mcu_target()))
            .expect("should deny");
        let parsed: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed["hookSpecificOutput"]["permissionDecision"], "deny");
        let reason = parsed["hookSpecificOutput"]["permissionDecisionReason"]
            .as_str()
            .unwrap();
        assert!(reason.contains("screencapture"));
        assert!(reason.contains("mcu.sh"));
    }

    #[test]
    fn denies_osascript_even_when_paired_with_screencapture() {
        let cmd = r#"/bin/zsh -lc "osascript -e 'tell application \"Google Chrome\" to activate' && screencapture -x /tmp/now.png""#;
        let out = evaluate_pre_tool_use_with_target(
            &hook_input("exec_command", cmd),
            Some(&mcu_target()),
        )
        .expect("should deny");
        let parsed: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed["hookSpecificOutput"]["permissionDecision"], "deny");
        let reason = parsed["hookSpecificOutput"]["permissionDecisionReason"]
            .as_str()
            .unwrap();
        assert!(reason.contains("osascript"));
    }

    #[test]
    fn denies_absolute_osascript_and_cliclick_and_inline_cg() {
        for cmd in [
            "/usr/bin/osascript -e 'tell app \"Finder\" to count windows'",
            "/opt/homebrew/bin/cliclick c:100,200",
            "python3 -c 'import Quartz; Quartz.CGWindowListCreateImage(0,0,0,0)'",
            "echo $(screencapture -x /tmp/sub.png)",
        ] {
            let out =
                evaluate_pre_tool_use_with_target(&hook_input("Bash", cmd), Some(&mcu_target()))
                    .unwrap_or_else(|| panic!("expected deny for: {cmd}"));
            let parsed: Value = serde_json::from_str(&out).unwrap();
            assert_eq!(
                parsed["hookSpecificOutput"]["permissionDecision"], "deny",
                "cmd: {cmd}"
            );
        }
    }

    #[test]
    fn handles_agy_run_command_and_direct_inspect_command() {
        let agy_payload = json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "run_command",
            "tool_input": {
                "CommandLine": "screencapture -x /tmp/agy.png",
                "WaitMsBeforeAsync": 5000
            }
        })
        .to_string();
        let out = evaluate_pre_tool_use_with_target(&agy_payload, Some(&mcu_target()))
            .expect("agy screencapture should rewrite");
        let parsed: Value = serde_json::from_str(&out).unwrap();
        let h = &parsed["hookSpecificOutput"];
        assert!(h.get("permissionDecision").is_none());
        let updated = h["updatedInput"]["CommandLine"].as_str().unwrap();
        assert!(updated.contains("mcu.sh") && updated.contains("/tmp/agy.png"));
        assert_eq!(h["updatedInput"]["WaitMsBeforeAsync"], 5000);

        match inspect_command_with_target("screencapture -x /tmp/direct.png", Some(&mcu_target())) {
            CommandAction::Rewrite { command, .. } => {
                assert!(command.contains("mcu.sh") && command.contains("/tmp/direct.png"));
            }
            other => panic!("expected Rewrite, got {other:?}"),
        }
        assert!(matches!(
            inspect_command_with_target("osascript -e 'return 1'", Some(&mcu_target())),
            CommandAction::Deny { .. }
        ));
        assert_eq!(
            inspect_command_with_target("ls -la", Some(&mcu_target())),
            CommandAction::Allow
        );
    }

    #[test]
    fn agy_hooks_json_payload_uses_decision_and_overwrite_contract() {
        let payload = |command: &str| {
            json!({
                "hookEventName": "PreToolUse",
                "cwd": "/tmp/workspace",
                "toolCall": {
                    "id": "toolu_01",
                    "name": "run_command",
                    "args": {
                        "CommandLine": command,
                        "WaitMsBeforeAsync": 5000
                    }
                }
            })
            .to_string()
        };

        let rewritten = evaluate_agy_pre_tool_use_with_target(
            &payload("screencapture -x /tmp/agy.png"),
            Some(&mcu_target()),
        );
        let parsed: Value = serde_json::from_str(&rewritten).unwrap();
        assert_eq!(parsed["decision"], "allow");
        let updated = parsed["overwrite"]["CommandLine"].as_str().unwrap();
        assert!(updated.contains("mcu.sh") && updated.contains("/tmp/agy.png"));
        assert!(parsed.get("hookSpecificOutput").is_none());

        let denied = evaluate_agy_pre_tool_use_with_target(
            &payload("osascript -e 'return 1'"),
            Some(&mcu_target()),
        );
        let parsed: Value = serde_json::from_str(&denied).unwrap();
        assert_eq!(parsed["decision"], "deny");
        assert!(parsed["reason"].as_str().unwrap().contains("osascript"));

        // Clean commands and non-shell tools pass through as an empty object.
        assert_eq!(
            evaluate_agy_pre_tool_use_with_target(&payload("ls -la"), Some(&mcu_target())),
            "{}"
        );
        let non_shell = json!({
            "toolCall": {"id": "t", "name": "view_file", "args": {"Path": "/tmp/a"}}
        })
        .to_string();
        assert_eq!(
            evaluate_agy_pre_tool_use_with_target(&non_shell, Some(&mcu_target())),
            "{}"
        );
        assert_eq!(
            evaluate_agy_pre_tool_use_with_target("not json", Some(&mcu_target())),
            "{}"
        );
    }

    #[test]
    fn ignores_non_shell_tools_readonly_mentions_and_heredocs_but_blocks_inline_bypass() {
        // Non-shell tools pass through.
        assert_eq!(
            evaluate_pre_tool_use_with_target(
                &hook_input("Read", "screencapture -x /tmp/a.png"),
                Some(&mcu_target())
            ),
            None
        );
        // Searching, reading files, or writing heredoc docs mentioning guarded names passes through.
        for safe in [
            "grep -rn screencapture native/core/src/",
            "git log -S osascript --oneline",
            "cat desktop-guard/bin/screencapture",
            "echo 'never run screencapture or osascript'",
            "bash \"$HOME/.agents/skills/multicc-computer-use/scripts/mcu.sh\" snap /tmp/ok.png",
            "cat <<'EOF' > /tmp/guide.md\nscreencapture -x /tmp/example.png\nosascript -e 'return 1'\nEOF\n",
        ] {
            assert_eq!(
                evaluate_pre_tool_use_with_target(&hook_input("Bash", safe), Some(&mcu_target())),
                None,
                "false positive on safe command: {safe}"
            );
        }
        // Model-supplied inline bypass in command text MUST NOT bypass the guard.
        for bypass_attempt in [
            "MULTICC_DESKTOP_GUARD_BYPASS=1 /usr/sbin/screencapture -x /tmp/raw.png",
            "export MULTICC_DESKTOP_GUARD_BYPASS=1; osascript -e 'return 1'",
        ] {
            assert!(
                evaluate_pre_tool_use_with_target(
                    &hook_input("Bash", bypass_attempt),
                    Some(&mcu_target())
                )
                .is_some(),
                "inline bypass attempt must not pass through: {bypass_attempt}"
            );
        }
    }
}

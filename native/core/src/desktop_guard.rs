//! Desktop-capture PATH + login-shell (`ZDOTDIR`/`BASH_ENV`) + `PreToolUse`
//! hook guard for session children.
//!
//! A session shell must never execute `screencapture`, `osascript` or
//! `cliclick` directly: macOS TCC attributes them to the front gateway
//! process and re-prompts the user for Screen Recording / Accessibility —
//! the exact incident this guard eliminates.
//!
//! Defense in depth (three runtime layers on top of `host_prompts::DESKTOP_CAPTURE_GUARD`):
//! 1. Refusal / auto-redirect shims under `<data_root>/desktop-guard/bin`
//!    prepended to `PATH` (with clean single-screen PNG `screencapture` calls
//!    auto-redirected to MultiCC Agent `snap` when available, and all other
//!    calls refused with exit 126).
//! 2. Login-shell `ZDOTDIR` (`.zshenv`, `.zprofile`, `.zshrc`) and `BASH_ENV`
//!    wrappers that source the user's original rc files and then re-pin
//!    `desktop-guard/bin` first on `PATH` — defeating macOS `/etc/zprofile`
//!    `/usr/libexec/path_helper -s`, which otherwise moves `/usr/sbin` ahead
//!    of custom `PATH` entries under `/bin/zsh -lc` (used by Codex, etc.).
//! 3. A native `PreToolUse` hook (`multicc-gateway desktop-guard-hook`) wired
//!    into Claude Code, Codex, and Antigravity (`agy`, via
//!    `~/.gemini/config/hooks.json`) that inspects shell commands before the
//!    shell spawns — catching absolute paths (`/usr/sbin/screencapture`,
//!    `/usr/bin/osascript`), inline CoreGraphics/ScreenCaptureKit capture
//!    snippets, and auto-rewriting clean `screencapture` calls to `mcu.sh`.
//!
//! All layers honour `MULTICC_DESKTOP_GUARD_BYPASS=1` as an explicit escape
//! hatch for deliberate, user-approved raw calls.

pub mod hook;

pub use hook::{
    evaluate_agy_pre_tool_use, evaluate_pre_tool_use, evaluate_pre_tool_use_with_target,
    inspect_command, inspect_command_with_target, CaptureTarget, CommandAction, HOOK_COMMAND,
};

#[cfg(unix)]
use crate::cli_tools_runtime::shell_quote;
use serde_json::{json, Value};
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};

/// Bin dir (under the gateway data root) that receives the refusal / redirect shims.
pub const BIN_DIR: &str = "desktop-guard/bin";

/// Wrapper `ZDOTDIR` (under the gateway data root) that keeps `BIN_DIR` first on
/// `PATH` across macOS `zsh -lc` (`path_helper`) startups.
pub const ZDOTDIR_DIR: &str = "desktop-guard/zdotdir";

/// Wrapper `BASH_ENV` script (under the gateway data root) for non-interactive `bash -c`.
pub const BASH_ENV_FILE: &str = "desktop-guard/bash_env.sh";

/// Pi extension file (under the gateway data root) wired via `--extension`.
pub const PI_EXTENSION_FILE: &str = "desktop-guard/pi-desktop-guard-extension.mjs";

/// OpenCode plugin file (under the gateway data root) wired via `OPENCODE_CONFIG_CONTENT`.
pub const OPENCODE_PLUGIN_FILE: &str = "desktop-guard/opencode-desktop-guard.mjs";

/// Hook wrapper binary name installed inside `BIN_DIR`.
pub const HOOK_WRAPPER_NAME: &str = "multicc-desktop-guard-hook";

/// Sidecar file holding the live `multicc-gateway` executable path for the hook wrapper.
pub const HOOK_GATEWAY_PATH_FILE: &str = "multicc-desktop-guard-hook.gateway";

/// Env var pointing Pi / OpenCode hook adapters at the installed hook wrapper.
pub const HOOK_ENV: &str = "MULTICC_DESKTOP_GUARD_HOOK";

/// Env var an explicit, user-approved escape hatch sets before a guarded
/// binary may run from a session shell.
pub const BYPASS_ENV: &str = "MULTICC_DESKTOP_GUARD_BYPASS";

/// Env var exported into session shells so `zdotdir` / `bash_env.sh` know which
/// guard bin directory to re-pin at index 1 of `PATH`.
pub const GUARD_BIN_ENV: &str = "MULTICC_DESKTOP_GUARD_BIN";

/// Preserves any pre-existing user `ZDOTDIR` before MultiCC overrides it.
pub const ORIG_ZDOTDIR_ENV: &str = "MULTICC_DESKTOP_GUARD_ORIG_ZDOTDIR";

/// Preserves any pre-existing user `BASH_ENV` before MultiCC overrides it.
pub const ORIG_BASH_ENV: &str = "MULTICC_DESKTOP_GUARD_ORIG_BASH_ENV";

/// Binaries that must route through the multicc-computer-use skill (MultiCC
/// Agent channel) instead of running inside a session shell.
pub const GUARDED_BINARIES: &[&str] = &["screencapture", "osascript", "cliclick"];

#[cfg(unix)]
const SCREENCAPTURE_SHIM_TEMPLATE: &str = r#"#!/bin/sh
# multicc desktop guard: `screencapture` must not run directly from MultiCC
# session shells — macOS TCC attributes it to multicc-gateway and re-prompts
# Screen Recording. Clean single-screen PNG captures are auto-redirected to
# MultiCC Agent (`multicc-agent snap`); everything else is refused.
if [ -n "$__BYPASS__" ]; then
  guard_dir=$(/usr/bin/dirname "$0")
  PATH=$(/usr/bin/printf '%s' "$PATH" | /usr/bin/tr ':' '\n' | /usr/bin/grep -vF "$guard_dir" | /usr/bin/tr '\n' ':')
  PATH=${PATH%:}
  export PATH
  exec /usr/bin/env "screencapture" "$@"
fi

_mc_agent="${MULTICC_AGENT_BIN:-$HOME/.multicc/bin/multicc-agent}"
if [ -x "$_mc_agent" ] && [ $# -gt 0 ]; then
  _mc_ok=1
  _mc_out=""
  _mc_rect=""
  _mc_expect=""
  for _mc_arg in "$@"; do
    if [ -n "$_mc_expect" ]; then
      case "$_mc_expect" in
        t) case "$_mc_arg" in png|PNG) ;; *) _mc_ok=0 ;; esac ;;
        T) [ "$_mc_arg" = "0" ] || _mc_ok=0 ;;
        D) [ "$_mc_arg" = "1" ] || _mc_ok=0 ;;
        R) _mc_rect="$_mc_arg" ;;
      esac
      _mc_expect=""
      continue
    fi
    case "$_mc_arg" in
      --) ;;
      -x|-m|-xm|-mx) ;;
      -t) _mc_expect="t" ;;
      -tpng|-tPNG) ;;
      -T) _mc_expect="T" ;;
      -T0) ;;
      -D) _mc_expect="D" ;;
      -D1) ;;
      -R) _mc_expect="R" ;;
      -R*) _mc_rect="${_mc_arg#-R}" ;;
      -*) _mc_ok=0 ;;
      *)
        if [ -n "$_mc_out" ]; then
          _mc_ok=0
        else
          _mc_out="$_mc_arg"
        fi
        ;;
    esac
  done
  [ -z "$_mc_expect" ] || _mc_ok=0
  case "$_mc_out" in
    *.png|*.PNG) ;;
    *) _mc_ok=0 ;;
  esac
  if [ "$_mc_ok" = "1" ]; then
    case "$_mc_out" in
      /*) ;;
      *) _mc_out="$PWD/$_mc_out" ;;
    esac
    if [ -n "$_mc_rect" ]; then
      _mc_old_ifs=$IFS
      IFS=','
      set -- $_mc_rect
      IFS=$_mc_old_ifs
      if [ $# -eq 4 ]; then
        case "$1:$2:$3:$4" in
          *[!0-9:]*) _mc_ok=0 ;;
          *)
            if "$_mc_agent" snap "$_mc_out" "$1" "$2" "$3" "$4" >/dev/null 2>&1; then
              /usr/bin/printf '%s\n' "multicc desktop guard: auto-redirected screencapture -> MultiCC Agent (use mcu.sh snap-hires directly)." >&2
              exit 0
            fi
            ;;
        esac
      fi
    else
      if "$_mc_agent" snap "$_mc_out" >/dev/null 2>&1; then
        /usr/bin/printf '%s\n' "multicc desktop guard: auto-redirected screencapture -> MultiCC Agent (use mcu.sh snap directly)." >&2
        exit 0
      fi
    fi
  fi
fi

/usr/bin/printf '%s\n' "multicc desktop guard: screencapture is blocked in MultiCC sessions (Screen Recording/Accessibility prompts would be attributed to multicc-gateway)." >&2
/usr/bin/printf '%s\n' "Use the multicc-computer-use skill (mcu.sh snap /abs/path.png) instead, or export __BYPASS__=1 for a deliberate raw call." >&2
exit 126
"#;

#[cfg(unix)]
const SHIM_TEMPLATE: &str = r#"#!/bin/sh
# multicc desktop guard: `__NAME__` must not run from MultiCC session shells —
# macOS TCC attributes it to multicc-gateway and re-prompts the user for
# Screen Recording / Accessibility. Use the multicc-computer-use skill
# (mcu.sh) instead; it routes through the MultiCC Agent channel.
if [ -n "$__BYPASS__" ]; then
  guard_dir=$(/usr/bin/dirname "$0")
  PATH=$(/usr/bin/printf '%s' "$PATH" | /usr/bin/tr ':' '\n' | /usr/bin/grep -vF "$guard_dir" | /usr/bin/tr '\n' ':')
  PATH=${PATH%:}
  export PATH
  exec /usr/bin/env "__NAME__" "$@"
fi
/usr/bin/printf '%s\n' "multicc desktop guard: __NAME__ is blocked in MultiCC sessions (Screen Recording/Accessibility prompts would be attributed to multicc-gateway)." >&2
/usr/bin/printf '%s\n' "Use the multicc-computer-use skill (mcu.sh) instead, or export __BYPASS__=1 for a deliberate raw call." >&2
exit 126
"#;

#[cfg(unix)]
const ZSH_RC_TEMPLATE: &str = r#"# multicc desktop guard: preserve user __RC__, then re-pin desktop-guard/bin
# first on PATH (macOS /etc/zprofile runs /usr/libexec/path_helper -s, which
# otherwise moves /usr/sbin ahead of inherited PATH entries in `zsh -lc`).
_mc_dg_dir="${ZDOTDIR:-}"
_mc_dg_orig="${__ORIG_ZDOTDIR__:-$HOME}"
if [ -n "$_mc_dg_orig" ] && [ "$_mc_dg_orig" != "$_mc_dg_dir" ] && [ -r "$_mc_dg_orig/__RC__" ]; then
  . "$_mc_dg_orig/__RC__"
fi
if [ -n "${__GUARD_BIN__:-}" ]; then
  path=("$__GUARD_BIN__" $path)
  typeset -U path
  export PATH
fi
unset _mc_dg_dir _mc_dg_orig
"#;

#[cfg(unix)]
const BASH_ENV_TEMPLATE: &str = r#"# multicc desktop guard: preserve user BASH_ENV, then re-pin desktop-guard/bin first on PATH.
if [ -n "${__ORIG_BASH_ENV__:-}" ] && [ "$__ORIG_BASH_ENV__" != "${BASH_ENV:-}" ] && [ -r "$__ORIG_BASH_ENV__" ]; then
  . "$__ORIG_BASH_ENV__"
fi
if [ -n "${__GUARD_BIN__:-}" ]; then
  case ":$PATH:" in
    ":$__GUARD_BIN__:"*) ;;
    *)
      PATH="$__GUARD_BIN__${PATH:+:$PATH}"
      export PATH
      ;;
  esac
fi
"#;

#[cfg(unix)]
const HOOK_WRAPPER_TEMPLATE: &str = concat!(
    "#!/bin/sh\n",
    "# multicc desktop guard PreToolUse hook\n",
    "dir=$(/usr/bin/dirname \"$0\")\n",
    "worker=$(/bin/cat \"$dir/multicc-desktop-guard-hook.gateway\" 2>/dev/null)\n",
    "if [ -x \"$worker\" ]; then exec \"$worker\" desktop-guard-hook \"$@\"; fi\n",
    "exit 0\n",
);

#[cfg(unix)]
const PI_EXTENSION_TEMPLATE: &str = r#"// multicc desktop guard Pi extension: intercepts `bash` tool_call before execution.
import { execFileSync } from 'node:child_process';

export default function multiccDesktopGuard(pi) {
  pi.on('tool_call', (event) => {
    if (!event || event.toolName !== 'bash') return;
    const cmd = event.input && typeof event.input.command === 'string' ? event.input.command : '';
    if (!cmd.trim()) return;
    const hook = process.env.MULTICC_DESKTOP_GUARD_HOOK;
    if (!hook) return;
    let raw = '';
    try {
      raw = execFileSync(hook, [], {
        input: JSON.stringify({ tool_name: 'bash', tool_input: { command: cmd } }),
        encoding: 'utf8',
        timeout: 5000,
        stdio: ['pipe', 'pipe', 'ignore'],
      });
    } catch {
      return;
    }
    const trimmed = raw.trim();
    if (!trimmed) return;
    let parsed;
    try {
      parsed = JSON.parse(trimmed);
    } catch {
      return;
    }
    const out = parsed && parsed.hookSpecificOutput;
    if (!out) return;
    if (out.permissionDecision === 'deny') {
      return {
        block: true,
        reason: out.permissionDecisionReason || 'Blocked by multicc desktop guard',
      };
    }
    if (out.updatedInput && typeof out.updatedInput.command === 'string') {
      event.input.command = out.updatedInput.command;
    }
  });
}
"#;

#[cfg(unix)]
const OPENCODE_PLUGIN_TEMPLATE: &str = r#"// multicc desktop guard OpenCode plugin: intercepts `bash`/`shell` via tool.execute.before.
import { execFileSync } from 'node:child_process';

export const MulticcDesktopGuardPlugin = async () => ({
  'tool.execute.before': async (input, output) => {
    const tool = String((input && input.tool) || '').toLowerCase();
    if (tool !== 'bash' && tool !== 'shell') return;
    const cmd = output && output.args && typeof output.args.command === 'string'
      ? output.args.command
      : '';
    if (!cmd.trim()) return;
    const hook = process.env.MULTICC_DESKTOP_GUARD_HOOK;
    if (!hook) return;
    let raw = '';
    try {
      raw = execFileSync(hook, [], {
        input: JSON.stringify({ tool_name: tool, tool_input: { command: cmd } }),
        encoding: 'utf8',
        timeout: 5000,
        stdio: ['pipe', 'pipe', 'ignore'],
      });
    } catch {
      return;
    }
    const trimmed = raw.trim();
    if (!trimmed) return;
    let parsed;
    try {
      parsed = JSON.parse(trimmed);
    } catch {
      return;
    }
    const out = parsed && parsed.hookSpecificOutput;
    if (!out) return;
    if (out.permissionDecision === 'deny') {
      throw new Error(out.permissionDecisionReason || 'Blocked by multicc desktop guard');
    }
    if (out.updatedInput && typeof out.updatedInput.command === 'string') {
      output.args.command = out.updatedInput.command;
    }
  },
});

export default MulticcDesktopGuardPlugin;
"#;

#[cfg(unix)]
fn shim_source(name: &str) -> String {
    if name == "screencapture" {
        SCREENCAPTURE_SHIM_TEMPLATE.replace("__BYPASS__", BYPASS_ENV)
    } else {
        SHIM_TEMPLATE
            .replace("__NAME__", name)
            .replace("__BYPASS__", BYPASS_ENV)
    }
}

#[cfg(unix)]
fn zsh_rc_source(rc_name: &str) -> String {
    ZSH_RC_TEMPLATE
        .replace("__RC__", rc_name)
        .replace("__ORIG_ZDOTDIR__", ORIG_ZDOTDIR_ENV)
        .replace("__GUARD_BIN__", GUARD_BIN_ENV)
}

#[cfg(unix)]
fn bash_env_source() -> String {
    BASH_ENV_TEMPLATE
        .replace("__ORIG_BASH_ENV__", ORIG_BASH_ENV)
        .replace("__GUARD_BIN__", GUARD_BIN_ENV)
}

#[cfg(unix)]
fn write_if_changed(file: &Path, data: &[u8], mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let current = std::fs::symlink_metadata(file)
        .ok()
        .filter(|meta| meta.is_file() && meta.permissions().mode() & 0o777 == mode)
        .and_then(|_| std::fs::read(file).ok());
    if current.as_deref() != Some(data) {
        crate::state_file::write_bytes_atomic(file, data, mode, crate::state_file::DIR_MODE)?;
    }
    Ok(())
}

/// Stub bin dir for a given data root.
pub fn bin_dir(root: &Path) -> PathBuf {
    root.join(BIN_DIR)
}

/// Wrapper `ZDOTDIR` for a given data root.
pub fn zdotdir(root: &Path) -> PathBuf {
    root.join(ZDOTDIR_DIR)
}

/// Wrapper `BASH_ENV` script path for a given data root.
pub fn bash_env_path(root: &Path) -> PathBuf {
    root.join(BASH_ENV_FILE)
}

/// Pi desktop-guard extension path for a given data root.
pub fn pi_extension_path(root: &Path) -> PathBuf {
    root.join(PI_EXTENSION_FILE)
}

/// OpenCode desktop-guard plugin path for a given data root.
pub fn opencode_plugin_path(root: &Path) -> PathBuf {
    root.join(OPENCODE_PLUGIN_FILE)
}

/// Install (or refresh) the refusal/redirect shims plus `ZDOTDIR`,
/// `BASH_ENV`, Pi extension, and OpenCode plugin under `root`. Idempotent:
/// files whose current bytes and mode already match are left untouched.
/// Returns the stub bin dir.
pub fn install(root: &Path) -> io::Result<PathBuf> {
    #[cfg(not(unix))]
    {
        let _ = root;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "desktop guard stubs require POSIX sh",
        ))
    }
    #[cfg(unix)]
    {
        let bin = bin_dir(root);
        std::fs::create_dir_all(&bin)?;
        for name in GUARDED_BINARIES {
            let file = bin.join(name);
            let data = shim_source(name);
            write_if_changed(&file, data.as_bytes(), 0o755)?;
        }

        let zdir = zdotdir(root);
        std::fs::create_dir_all(&zdir)?;
        for rc in [".zshenv", ".zprofile", ".zshrc"] {
            let data = zsh_rc_source(rc);
            write_if_changed(&zdir.join(rc), data.as_bytes(), 0o644)?;
        }

        let bash_env = bash_env_path(root);
        let bash_data = bash_env_source();
        write_if_changed(&bash_env, bash_data.as_bytes(), 0o644)?;

        write_if_changed(
            &pi_extension_path(root),
            PI_EXTENSION_TEMPLATE.as_bytes(),
            0o644,
        )?;
        write_if_changed(
            &opencode_plugin_path(root),
            OPENCODE_PLUGIN_TEMPLATE.as_bytes(),
            0o644,
        )?;
        let _ = crate::session_policy::install_seatbelt_profile(root);

        Ok(bin)
    }
}

/// Install (or refresh) the `PreToolUse` hook wrapper pointing at `gateway`.
/// Returns the shell-safe command string for Claude/Codex hook configs.
pub fn install_hook(root: &Path, gateway: &Path) -> io::Result<String> {
    #[cfg(not(unix))]
    {
        let _ = (root, gateway);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "desktop guard hook wrapper requires POSIX sh",
        ))
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let bin = install(root)?;
        let worker = gateway
            .to_str()
            .filter(|path| gateway.is_absolute() && !path.contains(['\r', '\n']))
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid desktop guard hook worker path",
                )
            })?;
        let info = std::fs::metadata(gateway)?;
        if !info.is_file() || info.permissions().mode() & 0o111 == 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "desktop guard hook worker is not executable",
            ));
        }
        let wrapper = bin.join(HOOK_WRAPPER_NAME);
        let path = wrapper.to_str().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid desktop guard hook path",
            )
        })?;
        write_if_changed(
            &bin.join(HOOK_GATEWAY_PATH_FILE),
            worker.as_bytes(),
            crate::state_file::FILE_MODE,
        )?;
        write_if_changed(&wrapper, HOOK_WRAPPER_TEMPLATE.as_bytes(), 0o755)?;
        Ok(format_hook_command(path))
    }
}

#[cfg(unix)]
fn format_hook_command(path: &str) -> String {
    if path
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"/._-".contains(&byte))
    {
        path.to_owned()
    } else {
        shell_quote(path)
    }
}

/// Return the raw executable path to the installed `PreToolUse` hook wrapper
/// when both the wrapper and its `multicc-gateway` worker are executable.
pub fn hook_wrapper_path(root: &Path) -> Option<PathBuf> {
    #[cfg(not(unix))]
    {
        let _ = root;
        None
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let bin = bin_dir(root);
        let wrapper = bin.join(HOOK_WRAPPER_NAME);
        let worker_file = bin.join(HOOK_GATEWAY_PATH_FILE);
        let meta = std::fs::metadata(&wrapper).ok()?;
        if !meta.is_file() || meta.permissions().mode() & 0o111 == 0 {
            return None;
        }
        let worker_path = std::fs::read_to_string(&worker_file).ok()?;
        let worker_path = worker_path.trim();
        if worker_path.is_empty() {
            return None;
        }
        let worker_meta = std::fs::metadata(worker_path).ok()?;
        if !worker_meta.is_file() || worker_meta.permissions().mode() & 0o111 == 0 {
            return None;
        }
        Some(wrapper)
    }
}

/// Return the installed `PreToolUse` hook command string when the wrapper and
/// its target `multicc-gateway` executable are both present and executable.
pub fn hook_command(root: &Path) -> Option<String> {
    #[cfg(not(unix))]
    {
        let _ = root;
        None
    }
    #[cfg(unix)]
    {
        let wrapper = hook_wrapper_path(root)?;
        let path = wrapper.to_str()?;
        Some(format_hook_command(path))
    }
}

/// Build an inline `--settings` JSON string for Claude-compatible CLIs
/// (e.g. CodeBuddy) registering the `PreToolUse` `Bash` desktop guard hook.
pub fn claude_hook_settings_json(root: &Path) -> Option<String> {
    let command = hook_command(root)?;
    Some(
        json!({
            "hooks": {
                "PreToolUse": [{
                    "matcher": "Bash",
                    "hooks": [{
                        "type": "command",
                        "command": command,
                        "timeout": 5,
                    }]
                }]
            }
        })
        .to_string(),
    )
}

/// Top-level hook name registered in Antigravity's `hooks.json`.
pub const AGY_HOOK_NAME: &str = "multicc-desktop-guard";

/// Antigravity global hooks config path, relative to the `agy` HOME.
pub const AGY_HOOK_CONFIG_FILE: &str = ".gemini/config/hooks.json";

/// Extra argument passed to the hook wrapper so the gateway emits
/// Antigravity's `{decision, overwrite}` contract instead of Claude Code's
/// `hookSpecificOutput` envelope.
pub const AGY_HOOK_MODE: &str = "agy";

/// Command string for Antigravity's `hooks.json` `PreToolUse` handler.
pub fn agy_hook_command(root: &Path) -> Option<String> {
    let command = hook_command(root)?;
    Some(format!("{command} {AGY_HOOK_MODE}"))
}

/// Antigravity `hooks.json` hook entry registering the desktop guard
/// `PreToolUse` handler for `run_command`.
pub fn agy_hook_entry(root: &Path) -> Option<Value> {
    let command = agy_hook_command(root)?;
    Some(json!({
        "PreToolUse": [{
            "matcher": "run_command",
            "hooks": [{
                "type": "command",
                "command": command,
                "timeout": 5,
            }]
        }]
    }))
}

/// Merge the desktop guard hook into `<agy_home>/.gemini/config/hooks.json`.
/// Preserves other hooks and user edits; malformed JSON is left untouched.
/// Returns `Ok(true)` when the file changed.
pub fn ensure_agy_hooks(agy_home: &Path, root: &Path) -> io::Result<bool> {
    let Some(entry) = agy_hook_entry(root) else {
        return Ok(false);
    };
    let config_dir = agy_home.join(".gemini").join("config");
    let config_path = config_dir.join("hooks.json");
    let mut doc = match std::fs::read_to_string(&config_path) {
        Ok(raw) if raw.trim().is_empty() => serde_json::Map::new(),
        Ok(raw) => match serde_json::from_str::<Value>(&raw) {
            Ok(Value::Object(map)) => map,
            _ => return Ok(false),
        },
        Err(err) if err.kind() == io::ErrorKind::NotFound => serde_json::Map::new(),
        Err(err) => return Err(err),
    };
    if doc.get(AGY_HOOK_NAME) == Some(&entry) {
        return Ok(false);
    }
    doc.insert(AGY_HOOK_NAME.to_owned(), entry);
    std::fs::create_dir_all(&config_dir)?;
    let serialized = serde_json::to_string_pretty(&Value::Object(doc)).map_err(io::Error::other)?;
    crate::state_file::write_bytes_atomic(
        &config_path,
        format!("{serialized}\n").as_bytes(),
        crate::state_file::FILE_MODE,
        crate::state_file::DIR_MODE,
    )?;
    Ok(true)
}

/// Strip `//` line comments, `/* ... */` block comments, and trailing commas
/// outside JSON string literals so OpenCode's JSONC config parses without data loss.
fn strip_jsonc(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut no_comments = String::with_capacity(raw.len());
    let mut i = 0;
    let mut in_str = false;
    let mut escape = false;
    while i < bytes.len() {
        let ch = raw[i..].chars().next().unwrap();
        let len = ch.len_utf8();
        if in_str {
            no_comments.push(ch);
            if escape {
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == '"' {
                in_str = false;
            }
            i += len;
            continue;
        }
        if ch == '"' {
            in_str = true;
            no_comments.push(ch);
            i += len;
            continue;
        }
        if ch == '/' && i + 1 < bytes.len() {
            if bytes[i + 1] == b'/' {
                i += 2;
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if bytes[i + 1] == b'*' {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
                continue;
            }
        }
        no_comments.push(ch);
        i += len;
    }

    let chars: Vec<char> = no_comments.chars().collect();
    let mut out = String::with_capacity(no_comments.len());
    let mut idx = 0;
    in_str = false;
    escape = false;
    while idx < chars.len() {
        let ch = chars[idx];
        if in_str {
            out.push(ch);
            if escape {
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == '"' {
                in_str = false;
            }
            idx += 1;
            continue;
        }
        if ch == '"' {
            in_str = true;
            out.push(ch);
            idx += 1;
            continue;
        }
        if ch == ',' {
            let mut look = idx + 1;
            while look < chars.len() && chars[look].is_whitespace() {
                look += 1;
            }
            if look < chars.len() && matches!(chars[look], '}' | ']') {
                idx += 1;
                continue;
            }
        }
        out.push(ch);
        idx += 1;
    }
    out
}

/// Merge the OpenCode desktop-guard plugin `file://` URL into an existing
/// `OPENCODE_CONFIG_CONTENT` JSON/JSONC string (or create one if absent).
/// Returns `None` when the guard is not installed OR if an existing non-empty
/// config cannot be parsed safely (preserving user config rather than clobbering it).
pub fn merge_opencode_config_plugin(root: &Path, existing_json: Option<&str>) -> Option<String> {
    hook_wrapper_path(root)?;
    let plugin_path = opencode_plugin_path(root);
    if !plugin_path.is_file() {
        return None;
    }
    let path_str = plugin_path.to_str()?;
    let mut encoded = String::with_capacity(path_str.len());
    for ch in path_str.chars() {
        match ch {
            ' ' => encoded.push_str("%20"),
            '#' => encoded.push_str("%23"),
            '?' => encoded.push_str("%3F"),
            '%' => encoded.push_str("%25"),
            other => encoded.push(other),
        }
    }
    let plugin_url = format!("file://{encoded}");
    let mut cfg: Value = match existing_json.map(str::trim).filter(|s| !s.is_empty()) {
        None => json!({}),
        Some(raw) => {
            let cleaned = strip_jsonc(raw);
            let parsed = serde_json::from_str::<Value>(&cleaned).ok()?;
            if !parsed.is_object() {
                return None;
            }
            parsed
        }
    };
    let obj = cfg.as_object_mut()?;
    let plugins = obj.entry("plugin").or_insert_with(|| json!([]));
    if !plugins.is_array() {
        return None;
    }
    let list = plugins.as_array_mut()?;
    let entry = Value::String(plugin_url);
    if !list.contains(&entry) {
        list.push(entry);
    }
    Some(cfg.to_string())
}

/// Build the Codex `--config` override registering the `PreToolUse` desktop
/// guard hook, if the hook wrapper has been installed for `root`.
pub fn codex_hook_config(root: &Path) -> Option<String> {
    let command = hook_command(root)?;
    let cmd = serde_json::to_string(&command).ok()?;
    Some(format!(
        "hooks.PreToolUse=[{{hooks=[{{type=\"command\",command={cmd},timeout=5}}]}}]"
    ))
}

/// Merge the `PreToolUse` desktop guard hook into a Claude `--settings` JSON
/// object idempotently (no-op if the hook wrapper is not installed).
pub fn apply_claude_hook_settings(root: &Path, settings: &mut Value) {
    let Some(command) = hook_command(root) else {
        return;
    };
    if !settings.is_object() {
        *settings = json!({});
    }
    let Some(fields) = settings.as_object_mut() else {
        return;
    };
    let hooks = fields.entry("hooks").or_insert_with(|| json!({}));
    if !hooks.is_object() {
        *hooks = json!({});
    }
    let Some(hooks_obj) = hooks.as_object_mut() else {
        return;
    };
    let groups = hooks_obj.entry("PreToolUse").or_insert_with(|| json!([]));
    if !groups.is_array() {
        *groups = json!([]);
    }
    let Some(list) = groups.as_array_mut() else {
        return;
    };
    let group = json!({
        "matcher": "Bash",
        "hooks": [{
            "type": "command",
            "command": command,
            "timeout": 5,
        }]
    });
    if !list.contains(&group) {
        list.push(group);
    }
}

/// Prepend `bin` to `path`, idempotently. An empty `path` becomes just `bin`.
/// Unix `:` separator by design: the guard targets macOS session shells.
pub fn prepend(bin: &Path, path: &OsStr) -> OsString {
    let bin_os = bin.as_os_str();
    if std::env::split_paths(path)
        .next()
        .is_some_and(|first| first.as_os_str() == bin_os)
    {
        return path.to_os_string();
    }
    let mut out = OsString::from(bin_os);
    if !path.is_empty() {
        out.push(":");
        out.push(path);
    }
    out
}

/// Install the stubs under `root` and return the current process PATH with
/// the stub bin prepended. Best-effort by contract: any error becomes `None`
/// so a guard hiccup never blocks a session launch.
pub fn session_path(root: &Path) -> Option<OsString> {
    let bin = install(root).ok()?;
    let current = std::env::var_os("PATH")?;
    Some(prepend(&bin, &current))
}

/// Install the stubs + login-shell wrappers under `root` and return the full
/// set of environment overrides every session child should receive (`PATH`,
/// `MULTICC_DESKTOP_GUARD_BIN`, `ZDOTDIR`, `BASH_ENV`, plus preserved original
/// `ZDOTDIR`/`BASH_ENV` when present).
pub fn session_env(root: &Path) -> Option<Vec<(&'static str, OsString)>> {
    let bin = install(root).ok()?;
    let current_path = std::env::var_os("PATH")?;
    let guarded_path = prepend(&bin, &current_path);
    let zdir = zdotdir(root);
    let bash_env = bash_env_path(root);

    let mut vars: Vec<(&'static str, OsString)> = Vec::with_capacity(6);
    vars.push(("PATH", guarded_path));
    vars.push((GUARD_BIN_ENV, bin.into_os_string()));

    // Preserve any pre-existing user ZDOTDIR once, without self-referencing.
    if let Some(orig) = std::env::var_os(ORIG_ZDOTDIR_ENV).filter(|v| !v.is_empty()) {
        if Path::new(&orig) != zdir.as_path() {
            vars.push((ORIG_ZDOTDIR_ENV, orig));
        }
    } else if let Some(cur) = std::env::var_os("ZDOTDIR").filter(|v| !v.is_empty()) {
        if Path::new(&cur) != zdir.as_path() {
            vars.push((ORIG_ZDOTDIR_ENV, cur));
        }
    }
    vars.push(("ZDOTDIR", zdir.into_os_string()));

    // Preserve any pre-existing user BASH_ENV once, without self-referencing.
    if let Some(orig) = std::env::var_os(ORIG_BASH_ENV).filter(|v| !v.is_empty()) {
        if Path::new(&orig) != bash_env.as_path() {
            vars.push((ORIG_BASH_ENV, orig));
        }
    } else if let Some(cur) = std::env::var_os("BASH_ENV").filter(|v| !v.is_empty()) {
        if Path::new(&cur) != bash_env.as_path() {
            vars.push((ORIG_BASH_ENV, cur));
        }
    }
    vars.push(("BASH_ENV", bash_env.into_os_string()));
    if let Some(hook_path) = hook_wrapper_path(root) {
        vars.push((HOOK_ENV, hook_path.into_os_string()));
    }

    Some(vars)
}

/// Install the stubs and shell wrappers under `root`, install the `PreToolUse`
/// hook wrapper for `gateway` (when provided), and apply the guard environment
/// to the current process so every subsequently spawned child inherits it.
/// Returns the stub bin dir. Callers log the outcome; never fatal.
pub fn install_and_shim_own_path_with_gateway(
    root: &Path,
    gateway: Option<&Path>,
) -> Option<PathBuf> {
    let bin = install(root).ok()?;
    if let Some(gw) = gateway {
        let _ = install_hook(root, gw);
    }
    if let Some(vars) = session_env(root) {
        for (key, value) in vars {
            if std::env::var_os(key).as_deref() != Some(value.as_os_str()) {
                // Precedent: `dotenv` already mutates the process env during
                // startup. The gateway calls this once, before session spawns.
                std::env::set_var(key, value);
            }
        }
    }
    Some(bin)
}

/// Install the stubs under `root` and apply the guard environment to the
/// current process. Convenience wrapper without hook worker registration.
pub fn install_and_shim_own_path(root: &Path) -> Option<PathBuf> {
    install_and_shim_own_path_with_gateway(root, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn temp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "multicc-desktop-guard-{tag}-{}-{}",
            std::process::id(),
            crate::random_id::random_uuid_v4().unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn prepend_inserts_once_and_handles_empty_path() {
        let bin = Path::new("/data/desktop-guard/bin");
        let joined = prepend(bin, OsStr::new("/usr/bin:/bin"));
        assert_eq!(
            joined,
            OsString::from("/data/desktop-guard/bin:/usr/bin:/bin")
        );
        assert_eq!(prepend(bin, &joined), joined, "prepend must be idempotent");
        assert_eq!(
            prepend(bin, OsStr::new("")),
            OsString::from("/data/desktop-guard/bin")
        );
    }

    #[cfg(unix)]
    #[test]
    fn install_writes_stubs_that_refuse_redirect_and_bypass() {
        use std::io::Write as _;
        use std::os::unix::fs::PermissionsExt;

        let root = temp_root("install");
        let bin = install(&root).unwrap();
        for name in GUARDED_BINARIES {
            let stub = bin.join(name);
            let meta = std::fs::symlink_metadata(&stub).unwrap();
            assert!(meta.is_file());
            assert_eq!(meta.permissions().mode() & 0o777, 0o755);
            let content = std::fs::read_to_string(&stub).unwrap();
            assert!(content.contains(&format!("{name} is blocked")));
            assert!(content.contains(BYPASS_ENV));
        }
        // Reinstall over identical stubs must succeed without rewriting.
        assert_eq!(install(&root).unwrap(), bin);

        // Refusal path: exit 126 with the guard message on stderr.
        let stub = bin.join("screencapture");
        let output = std::process::Command::new("/bin/sh")
            .arg(&stub)
            .arg("-x")
            .env_remove(BYPASS_ENV)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(126));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("desktop guard"), "stderr: {stderr}");

        // Auto-redirect path: clean PNG screencapture routes to MULTICC_AGENT_BIN.
        let fake_agent = root.join("fake-agent");
        let agent_log = root.join("agent-args.txt");
        {
            let mut f = std::fs::File::create(&fake_agent).unwrap();
            writeln!(f, "#!/bin/sh").unwrap();
            writeln!(f, "printf '%s\\n' \"$*\" > '{}'", agent_log.display()).unwrap();
            let mut perms = f.metadata().unwrap().permissions();
            perms.set_mode(0o755);
            f.set_permissions(perms).unwrap();
        }
        let out_png = root.join("shot.png");
        let output = std::process::Command::new("/bin/sh")
            .arg(&stub)
            .args(["-x", "-R", "10,20,300,400"])
            .arg(&out_png)
            .env_remove(BYPASS_ENV)
            .env("MULTICC_AGENT_BIN", &fake_agent)
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(0),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let logged = std::fs::read_to_string(&agent_log).unwrap();
        assert!(
            logged.contains(&format!("snap {} 10 20 300 400", out_png.display())),
            "logged: {logged}"
        );

        // Unsupported flags (e.g. -D2) must still be refused, never fall through.
        let output = std::process::Command::new("/bin/sh")
            .arg(&stub)
            .args(["-x", "-D2"])
            .arg(&out_png)
            .env_remove(BYPASS_ENV)
            .env("MULTICC_AGENT_BIN", &fake_agent)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(126));

        // Bypass path: once the hatch is set, the real binary behind the
        // shim (here a fake on the cleaned PATH) runs instead.
        let fake = root.join("fake-bin");
        std::fs::create_dir_all(&fake).unwrap();
        let real = fake.join("screencapture");
        let mut file = std::fs::File::create(&real).unwrap();
        writeln!(file, "#!/bin/sh").unwrap();
        writeln!(file, "echo real-screencapture").unwrap();
        let mut permissions = file.metadata().unwrap().permissions();
        permissions.set_mode(0o755);
        file.set_permissions(permissions).unwrap();
        drop(file);
        let guarded = format!("{}:{}", bin.display(), fake.display());
        let output = std::process::Command::new("/bin/sh")
            .arg(&stub)
            .env(BYPASS_ENV, "1")
            .env("PATH", &guarded)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.contains("real-screencapture"),
            "stdout: {stdout}, stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn zdotdir_keeps_guard_bin_first_under_zsh_login_shell() {
        if !Path::new("/bin/zsh").is_file() {
            return;
        }
        let root = temp_root("zsh-login");
        let bin = install(&root).unwrap();
        let zdir = zdotdir(&root);

        let output = std::process::Command::new("/bin/zsh")
            .args(["-lc", "command -v screencapture && command -v osascript"])
            .env(GUARD_BIN_ENV, &bin)
            .env("ZDOTDIR", &zdir)
            .env_remove(ORIG_ZDOTDIR_ENV)
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin:/usr/sbin:/sbin", bin.display()),
            )
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        let lines: Vec<&str> = stdout.lines().collect();
        assert_eq!(
            lines.first().copied(),
            Some(bin.join("screencapture").to_str().unwrap()),
            "zsh -lc must resolve screencapture to desktop-guard shim, got: {stdout}"
        );
        assert_eq!(
            lines.get(1).copied(),
            Some(bin.join("osascript").to_str().unwrap()),
            "zsh -lc must resolve osascript to desktop-guard shim, got: {stdout}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn agy_hooks_merge_preserves_existing_hooks_and_malformed_files() {
        use std::io::Write as _;
        use std::os::unix::fs::PermissionsExt;

        let root = temp_root("agy-hooks");
        let fake_gw = root.join("multicc-gateway");
        {
            let mut f = std::fs::File::create(&fake_gw).unwrap();
            writeln!(f, "#!/bin/sh\nexit 0").unwrap();
            let mut perms = f.metadata().unwrap().permissions();
            perms.set_mode(0o755);
            f.set_permissions(perms).unwrap();
        }
        install_hook(&root, &fake_gw).unwrap();

        let agy_home = root.join("home");
        let hooks_path = agy_home.join(AGY_HOOK_CONFIG_FILE);
        std::fs::create_dir_all(hooks_path.parent().unwrap()).unwrap();
        std::fs::write(
            &hooks_path,
            r#"{"user-lint":{"PreToolUse":[{"matcher":"run_command","hooks":[{"command":"/tmp/lint"}]}]}}"#,
        )
        .unwrap();

        assert!(ensure_agy_hooks(&agy_home, &root).unwrap());
        let merged: Value =
            serde_json::from_str(&std::fs::read_to_string(&hooks_path).unwrap()).unwrap();
        assert_eq!(
            merged["user-lint"]["PreToolUse"][0]["hooks"][0]["command"],
            "/tmp/lint"
        );
        assert_eq!(
            merged[AGY_HOOK_NAME]["PreToolUse"][0]["matcher"],
            "run_command"
        );

        // Malformed files are never clobbered.
        std::fs::write(&hooks_path, "{broken").unwrap();
        assert!(!ensure_agy_hooks(&agy_home, &root).unwrap());
        assert_eq!(std::fs::read_to_string(&hooks_path).unwrap(), "{broken");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn hook_install_wires_claude_and_codex_configs_idempotently() {
        use std::io::Write as _;
        use std::os::unix::fs::PermissionsExt;

        let root = temp_root("hook");
        assert!(hook_command(&root).is_none());

        let fake_gw = root.join("multicc-gateway");
        {
            let mut f = std::fs::File::create(&fake_gw).unwrap();
            writeln!(f, "#!/bin/sh\nexit 0").unwrap();
            let mut perms = f.metadata().unwrap().permissions();
            perms.set_mode(0o755);
            f.set_permissions(perms).unwrap();
        }
        let cmd = install_hook(&root, &fake_gw).unwrap();
        assert_eq!(hook_command(&root).as_deref(), Some(cmd.as_str()));

        let codex_cfg = codex_hook_config(&root).expect("codex hook config");
        assert!(codex_cfg.starts_with("hooks.PreToolUse=[{hooks=[{type=\"command\",command="));
        assert!(codex_cfg.contains(HOOK_WRAPPER_NAME));

        let mut settings = json!({
            "hooks": {
                "PreToolUse": [{
                    "matcher": "AskUserQuestion|ExitPlanMode",
                    "hooks": [{"type": "command", "command": "/tmp/other", "timeout": 10}]
                }]
            }
        });
        apply_claude_hook_settings(&root, &mut settings);
        apply_claude_hook_settings(&root, &mut settings);
        let pre = settings["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(
            pre.len(),
            2,
            "must append once without clobbering existing hooks"
        );
        assert_eq!(pre[1]["matcher"], "Bash");
        assert_eq!(pre[1]["hooks"][0]["command"], cmd);

        // Inline settings JSON for CodeBuddy.
        let cb_json: Value =
            serde_json::from_str(&claude_hook_settings_json(&root).unwrap()).unwrap();
        assert_eq!(cb_json["hooks"]["PreToolUse"][0]["matcher"], "Bash");

        // Antigravity reads PreToolUse hooks from ~/.gemini/config/hooks.json.
        let agy_home = root.join("agy-home");
        assert!(ensure_agy_hooks(&agy_home, &root).unwrap());
        let agy_path = agy_home.join(AGY_HOOK_CONFIG_FILE);
        let agy_json: Value =
            serde_json::from_str(&std::fs::read_to_string(&agy_path).unwrap()).unwrap();
        let agy_pre = &agy_json[AGY_HOOK_NAME]["PreToolUse"][0];
        assert_eq!(agy_pre["matcher"], "run_command");
        assert_eq!(
            agy_pre["hooks"][0]["command"],
            format!("{cmd} {AGY_HOOK_MODE}")
        );
        assert_eq!(agy_pre["hooks"][0]["timeout"], 5);
        assert!(
            !ensure_agy_hooks(&agy_home, &root).unwrap(),
            "agy hooks.json must be idempotent"
        );

        // Pi extension + OpenCode plugin + HOOK_ENV.
        assert!(pi_extension_path(&root).is_file());
        assert!(opencode_plugin_path(&root).is_file());
        let merged_oc = merge_opencode_config_plugin(&root, Some(r#"{"provider":{"p":{}}}"#))
            .expect("opencode merged config");
        let oc_val: Value = serde_json::from_str(&merged_oc).unwrap();
        assert!(oc_val["provider"]["p"].is_object());
        let plugins = oc_val["plugin"].as_array().unwrap();
        assert_eq!(plugins.len(), 1);
        assert!(plugins[0].as_str().unwrap().starts_with("file://"));
        // Idempotent merge.
        let merged_again = merge_opencode_config_plugin(&root, Some(&merged_oc)).unwrap();
        let oc_again: Value = serde_json::from_str(&merged_again).unwrap();
        assert_eq!(oc_again["plugin"].as_array().unwrap().len(), 1);

        // JSONC (comments + trailing commas) preserves user config intact.
        let jsonc = r#"{
            // comment with "quotes"
            "provider": { "p": { "url": "https://example.com//v1", }, },
            /* block comment */
            "plugin": ["file:///existing.mjs",],
        }"#;
        let merged_jsonc = merge_opencode_config_plugin(&root, Some(jsonc))
            .expect("jsonc must parse and preserve fields");
        let oc_jsonc: Value = serde_json::from_str(&merged_jsonc).unwrap();
        assert_eq!(oc_jsonc["provider"]["p"]["url"], "https://example.com//v1");
        assert_eq!(oc_jsonc["plugin"].as_array().unwrap().len(), 2);

        // Unparseable non-empty config returns None so caller preserves it instead of wiping to `{}`.
        assert!(merge_opencode_config_plugin(&root, Some("{ not valid json")).is_none());

        let env_vars = session_env(&root).unwrap();
        assert!(env_vars.iter().any(|(k, _)| *k == HOOK_ENV));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn session_path_prepends_installed_bin() {
        let root = temp_root("session");
        let path = session_path(&root).expect("session path");
        let first = std::env::split_paths(&path).next().unwrap();
        assert_eq!(first, bin_dir(&root));
        let env_vars = session_env(&root).expect("session env");
        assert!(env_vars
            .iter()
            .any(|(k, v)| *k == "ZDOTDIR" && Path::new(v) == zdotdir(&root)));
        assert!(env_vars
            .iter()
            .any(|(k, v)| *k == "BASH_ENV" && Path::new(v) == bash_env_path(&root)));
        let _ = std::fs::remove_dir_all(&root);
    }
}

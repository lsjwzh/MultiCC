# Session Governance & Host Boundary Architecture

MultiCC's desktop permission architecture ([`docs/desktop-agent-protocol.md`](./desktop-agent-protocol.md))
establishes one hard rule: **`MultiCC Agent` is the only process allowed to touch OS desktop
capture/automation APIs**. All other processes — gateway, CLI lanes, built-in agent, remote
`host_exec`, and managed terminals — must never invoke `screencapture`, `osascript`, `cliclick`,
or inline CoreGraphics/ScreenCaptureKit capture directly, because macOS TCC walks the process
tree and attributes those calls to `multicc-gateway`, popping repeated Screen Recording /
Accessibility prompts for the server binary.

This document specifies the structured **4-layer Session Governance architecture** that enforces
that boundary systematically across every CLI and execution channel, rather than via ad-hoc
per-CLI patches.

---

## 1. Architecture Overview

```text
Layer 1 · Capability Front Door (Make the safe path the easiest path)
  MultiCC Agent (agent.sock: status / displays / windows / snap[displayId, rect] / see / ...)
    ├── router-mcp first-class tools: `desktop_inspect`, `desktop_snap`
    └── CLI helper: `mcu.sh displays | windows | snap [--display ID]`

Layer 2 · Unified Policy Engine & CLI Capability Registry
  multicc-core::session_policy
    ├── PolicyRule engine -> PolicyDecision { Allow | Rewrite | Deny, rule_id, reason }
    ├── cli_capability::hook_strategy(cli) -> single authoritative hook-wiring table
    └── Structured JSONL audit trail (<data_root>/logs/session-policy-audit.jsonl)
        + Gateway inspection endpoint: GET /api/session-policy/audit

Layer 3 · Execution Interception (Pre-Execution + Login-Shell Shield + OS Hard Boundary)
  ├── Pre-execution hooks / in-process guards (per cli_capability::HookStrategy):
  │     Claude Code / CodeBuddy (--settings hooks.PreToolUse)
  │     Codex CLI (--config hooks.PreToolUse=...)
  │     Antigravity / agy (~/.gemini/config/hooks.json PreToolUse matcher=run_command, CommandLine)
  │     Pi (--extension pi-desktop-guard-extension.mjs, tool_call)
  │     OpenCode (OPENCODE_CONFIG_CONTENT plugin tool.execute.before)
  │     MultiCC Builtin aux-agent (in-process Rust inspect_command)
  │     Remote Relay host_exec (in-process Rust inspect_command)
  │     ACP Bridge (session/request_permission deny)
  ├── Login-shell PATH shield (all CLIs, including ShellGuardOnly lanes):
  │     desktop-guard/bin/{screencapture,osascript,cliclick}
  │     + desktop-guard/zdotdir/{.zshenv,.zprofile,.zshrc} (beats macOS /etc/zprofile path_helper)
  │     + desktop-guard/bash_env.sh
  └── macOS OS hard boundary (deny-only Seatbelt profile `session-boundary.sb`):
        kernel-level `EPERM` on direct exec of `/usr/sbin/screencapture`,
        `/usr/bin/osascript`, `/opt/homebrew/bin/cliclick`, `/usr/local/bin/cliclick`
        for non-nesting leaf shell runners (`aux-agent`, `host_exec`, and opt-in
        CLI launches via `MULTICC_SESSION_SANDBOX=1`).

Layer 4 · Prompt Contract & Governance Telemetry
  ├── host_prompts::DESKTOP_CAPTURE_GUARD wired into both compose_system_prompt
  │   and compose_first_turn_prefix (all 12+ CLIs, excluding system aux/gateway sessions)
  └── GET /api/session-policy/audit -> recent interceptions, counts by rule/session/CLI
```

---

## 2. Layer 1 — Capability Front Door (`MultiCC Agent` + `router-mcp`)

Models previously reached for `screencapture -D$d` and `osascript` because:
1. They had to remember the shell path to `mcu.sh` after context compaction.
2. `MultiCC Agent` lacked read-only `displays` and `windows` inspection operations.

### Agent Protocol Additions (`scripts/macos-agent/MultiCCAgent.swift`)

| op | Request fields | Response |
|---|---|---|
| `displays` | `{}` | `{ ok, displays: [{ displayId, index, main, builtIn, x, y, width, height, pixelWidth, pixelHeight, scale }] }` |
| `windows` | `{ app?, onScreenOnly?, limit? }` | `{ ok, windows: [{ windowId, pid, app, title, layer, onScreen, bounds: [x,y,w,h] }] }` |
| `snap` (extended) | `{ path, rect?, displayId?, displayIndex?, backend? }` | `{ ok, path, width, height, pixelWidth, pixelHeight, backend, displayId }` |

### First-Class `router-mcp` Tools (`native/core/src/router_mcp_catalog.json`)

- **`desktop_inspect`**: Read-only query forwarded directly to `MultiCC Agent` over `agent.sock`
  (`action`: `"status" | "displays" | "windows"`, optional `app`, `on_screen_only`).
- **`desktop_snap`**: Screen capture forwarded directly to `MultiCC Agent` over `agent.sock`
  (optional `path`, `display_id`, `display_index`, `rect: [x,y,w,h]`). Default output path is
  `<assist_root>/<session_id>/snap_<ts>.png` so images render directly in chat and respect the
  7-day retention policy.

Neither tool ever executes `screencapture` or `osascript` from `multicc-gateway`; both speak
JSON over the local user-owned Unix socket (`~/.multicc/agent/agent.sock`).

---

## 3. Layer 2 — Unified Policy Engine & CLI Capability Table

### `cli_capability::HookStrategy`

Every CLI family declares its pre-execution interception strategy in one table
(`native/core/src/cli_capability.rs`):

| Strategy | CLIs | Mechanism |
|---|---|---|
| `ClaudeSettingsPreToolUse` | `claude`, `codebuddy` | `--settings` JSON `hooks.PreToolUse` (`matcher: "Bash"`) |
| `CodexConfigPreToolUse` | `codex` | `--config hooks.PreToolUse=...` |
| `AgyHooksJsonPreToolUse` | `agy` | `~/.gemini/config/hooks.json` `PreToolUse` (`matcher: "run_command"`, `CommandLine`) |
| `PiExtension` | `pi` | `--extension desktop-guard/pi-desktop-guard-extension.mjs` |
| `OpenCodePlugin` | `opencode` | `OPENCODE_CONFIG_CONTENT` `plugin: ["file:///.../opencode-desktop-guard.mjs"]` |
| `InProcessRust` | `builtin` (`aux-agent`), `host_exec` | Direct `session_policy::evaluate_command()` before shell spawn |
| `AcpPermissionOnly` | `grok` (and ACP fallback) | `acp_transport.rs` cancels denied `session/request_permission` |
| `ShellGuardOnly` | `qoder`, `kimi`, `dsh`, `commandcode`, `zcode` | `ZDOTDIR` + `BASH_ENV` + `PATH` shims (+ optional macOS Seatbelt) |

Adding a new CLI requires registering one row in `cli_capability.rs`; launch assembly reads
`hook_strategy(cli)` rather than duplicating ad-hoc CLI checks.

### `session_policy::PolicyDecision` & Audit Trail

- Every evaluation produces a structured `PolicyDecision { Allow | Rewrite | Deny }`.
- Every non-`Allow` decision emits one bounded, secret-redacted JSONL record to
  `<data_root>/logs/session-policy-audit.jsonl` (mode `0600`, cross-process `flock` serialized,
  auto-rotated at 5 MiB):
  ```json
  {"ts":1798520000000,"ruleId":"desktop_tcc","action":"rewrite","channel":"pre_tool_use","sessionId":"task-...","cli":"codex","commandPreview":"screencapture -x /tmp/a.png","rewrittenPreview":"bash '.../mcu.sh' --agent-only snap '/tmp/a.png'","reason":"..."}
  ```
- Authenticated `GET /api/session-policy/audit?limit=50` exposes aggregate counts (`total`,
  `rewrites`, `denies`, `byRule`, `byChannel`, `bySession`, `byCli`), `available` health state,
  and recent entries.
- `desktop_snap`, `desktop_inspect`, and `desktop_act` are confined server-side on the
  Client user's local Gateway (`desktop_snap` writes exclusively to
  `<client_home>/.multicc/assist/<session>/`, `O_CREAT | O_EXCL | O_NOFOLLOW`, `0600`) and gated
  by per-turn `desktop_access`. Borrowed/remote CLI relay sessions (e.g. borrowed Agy/Claude/Codex)
  strictly forbid touching the **borrowed relay donor host's** desktop (donor host built-in tools
  are disabled and `HostRelayBridge` strips donor router env), while tunneling `multicc_router`
  calls back to the **Client user's own local Gateway** so Agy can operate the user's own desktop.

---

## 4. Layer 3 — macOS Kernel Hard Boundary (`sandbox-exec`, Opt-In)

Because macOS Seatbelt unconditionally blocks setuid binaries (`/bin/ps`, `sudo`, `ping`,
`crontab`) even under `(allow default)` and forbids nested `sandbox_apply` (`EPERM` / exit 71),
the Seatbelt boundary is **strictly opt-in** (`MULTICC_SESSION_SANDBOX=1|true|on|yes`) and
probes once whether the current process is not already sandboxed:

1. When opted in (`MULTICC_SESSION_SANDBOX=1`), leaf shell executors (`multicc-aux-agent`
   `bash` tool and remote-relay `host_exec` `/bin/sh -c`) and `ShellGuardOnly` CLIs wrap
   execution in the deny-only profile `<data_root>/desktop-guard/session-boundary.sb`:
   ```scheme
   (version 1)
   (allow default)
   (deny process-exec
     (literal "/usr/sbin/screencapture")
     (literal "/usr/bin/osascript")
     (literal "/opt/homebrew/bin/cliclick")
     (literal "/usr/local/bin/cliclick"))
   ```
2. Model-supplied command text can **never** disable Seatbelt or policy evaluation; inline
   `MULTICC_DESKTOP_GUARD_BYPASS=...` assignments in shell commands are ignored.

Note: `sandbox-exec` is a known-binary `process-exec` restriction for opt-in hardened runs and
never interferes with `~/.multicc/agent/agent.sock` (Unix domain sockets remain allowed under
`(allow default)`), `git`, `node`, `python3`, `cargo`, or `mcu.sh` / `multicc-agent`.

---

## 5. Escape Hatch

Only the trusted host process environment (`MULTICC_DESKTOP_GUARD_BYPASS=1|true|on|yes` on the
gateway/executor process itself) enables an emergency bypass for deliberate, user-approved raw
desktop calls. Model-generated shell commands cannot set or export it to bypass policy. Never
set it automatically in scheduled tasks or unattended sessions.

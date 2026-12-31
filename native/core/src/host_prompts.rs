//! Host-authored system prompt policies and turn-plan wording.
//!
//! Rust owns prompt assembly, execution-efficiency steering (parallel tool
//! batching, scoped reads, merged edits), sub-agent delegation guidance, and
//! compact wording so the stable system prefix stays lean without losing any
//! host safety contract.
use crate::js::{self, JsValue as V};

pub const KEEP_ALIVE_PROMPT: &str = "
[Process keep-alive rules - mandatory]
- When you have started a Monitor, a Bash command with run_in_background, or any other asynchronous background task, **do not end your turn (end_turn) immediately**.
- Keep polling until every background task has finished and produced its final result.
- Poll with Bash every few seconds (for example `cat /tmp/xxx.done 2>/dev/null`, `ps aux | grep xxx`) until completion is confirmed.
- End the turn only after **all subtasks have completed and you have summarized the final result for the user**.
- If you are unsure whether a subtask is still running, wait one more round rather than exiting early.
[End of process keep-alive rules]";

const EXECUTION_EFFICIENCY: &str = "\
[Execution efficiency - batch calls & scope reads] Every extra sequential API round-trip replays the full conversation prefix, so minimize step count and context bloat:
- Parallelize independent reads and searches: emit all independent Read, Grep, Glob, or Bash queries in ONE response rather than 1-by-1 serial calls; chain dependent shell steps with `&&` and independent checks with `;`.
- Scope reads before opening files: locate targets with Grep/Glob first, then read only the needed line ranges instead of dumping whole large files into context.
- Merge edits per file: plan all hunks for a file before editing rather than splitting changes across many tiny sequential Edit round-trips; do not re-read unchanged files or re-run passing checks without new edits.
- Run non-interactive commands to completion in one call and return their structured final status instead of splitting execution into short-interval status-polling loops; return early only when user input, cancellation, or error intervention is needed.
- Offload broad fan-out exploration, multi-file scans, or noisy test/log triage to read-only/Explore sub-agents (in parallel when independent) so raw search output does not bloat the main conversation prefix.";

const DESKTOP_CAPTURE_GUARD: &str = "\
[Desktop capture & control] Never run `screencapture`, `osascript`/System Events, cliclick or other capture/UI-automation binaries in Bash: macOS attributes them to multicc-gateway and re-prompts Screen Recording/Accessibility — the exact issue to eliminate. Always use the first-class `desktop_inspect` (including `action='see'` for low-token UI trees), `desktop_act` (multi-step script/batch with adaptive settle), and `desktop_snap` (logical-resolution/window-cropped screenshots) router tools, or the `multicc-computer-use` skill (`mcu.sh --agent-only ...`, MultiCC Agent channel); if MultiCC Agent is unavailable or missing Screen Recording permission, stop and report that to the user instead of falling back to native `screencapture`/`osascript`.";

const PLAN_FULL: &str = "\
[Plan the work and report the outcome - every turn] The status system reads THIS conversation only; unreported results count as unfinished:
  (1) Decompose before you act: for multi-step work give 2-6 concrete steps, each with a verifiable outcome (file, command output, observed behaviour) covering the request.
  (2) Keep one plan, do not re-plan: tick steps off and add newly discovered ones without restating it. Sync any native checklist tool (`update_plan`, `TodoWrite`, `TaskCreate`/`TaskUpdate`, `update_steps`) alongside your work.
  (3) Before ending a turn with progress, report in the conversation's language as ordinary prose (no machine format or English boilerplate in Chinese): done steps with evidence and count (e.g. \"3/5 done\"), open steps, and who acts next.
  (4) Never present an unfinished step as complete; if partial or handing back to the user, say so explicitly.
  (5) One-step or chat-only requests need no plan — just answer.\n\n";

const PLAN_REMINDER: &str = "\
[Plan + outcome - every turn] Keep the existing plan (tick steps off, do not restate it). Before ending a turn with progress, report done steps with evidence (\"3/5 done\"), open steps, and who acts next in the conversation's language; never present an unfinished step as complete.\n\n";

pub fn execution_efficiency_prompt() -> &'static str {
    EXECUTION_EFFICIENCY
}

/// Marker prefix used to detect whether execution efficiency steering is
/// already present in an assembled system prompt or first-turn prefix.
pub const EXECUTION_EFFICIENCY_MARKER: &str = "[Execution efficiency - batch calls & scope reads]";

/// Marker prefix used to detect whether the desktop capture & control guard is
/// already present in an assembled system prompt or first-turn prefix.
pub const DESKTOP_CAPTURE_GUARD_MARKER: &str = "[Desktop capture & control]";

/// Compose the stable system prompt appendix for CLIs that accept a native
/// append-system-prompt channel (Claude `initialize.appendSystemPrompt`,
/// Qoder/Codebuddy/Pi `--append-system-prompt`).
///
/// System sessions (`aux`, `gateway`) pass `include_efficiency = false`.
pub fn compose_system_prompt(
    role_prompt: Option<&str>,
    include_efficiency: bool,
) -> Option<String> {
    let role = role_prompt.map(str::trim).filter(|s| !s.is_empty());
    let mut parts: Vec<&str> = Vec::with_capacity(3);
    if let Some(role) = role {
        parts.push(role);
    }
    if include_efficiency && !role.is_some_and(|text| text.contains(EXECUTION_EFFICIENCY_MARKER)) {
        parts.push(EXECUTION_EFFICIENCY);
    }
    if include_efficiency && !role.is_some_and(|text| text.contains(DESKTOP_CAPTURE_GUARD_MARKER)) {
        parts.push(DESKTOP_CAPTURE_GUARD);
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n\n"))
    }
}

/// Compose the first-turn prefix for CLIs that do NOT expose a safe additive
/// system-prompt channel (Codex, where `developerInstructions` overwrites user
/// `config.toml`, and Agy/OpenCode/Grok/ZCode/Kimi/DSH/CommandCode).
///
/// Only called on the first turn of a fresh native thread so existing cached
/// prefixes are never mutated mid-conversation.
pub fn compose_first_turn_prefix(role_prompt: Option<&str>, include_efficiency: bool) -> String {
    let role = role_prompt.map(str::trim).filter(|s| !s.is_empty());
    let mut out = String::new();
    if include_efficiency && !role.is_some_and(|text| text.contains(EXECUTION_EFFICIENCY_MARKER)) {
        out.push_str(EXECUTION_EFFICIENCY);
        out.push_str("\n\n");
    }
    if include_efficiency && !role.is_some_and(|text| text.contains(DESKTOP_CAPTURE_GUARD_MARKER)) {
        out.push_str(DESKTOP_CAPTURE_GUARD);
        out.push_str("\n\n");
    }
    if let Some(role) = role {
        out.push_str("[Role prompt]\n");
        out.push_str(role);
        out.push_str("\n[End of role prompt]\n\n");
    }
    out
}

pub fn subagent_provider_hint(provider_id: &str, model: &str) -> String {
    let provider = provider_id.trim();
    if provider.is_empty() {
        return String::new();
    }
    let model = model.trim();
    let route = if model.is_empty() {
        provider.to_string()
    } else {
        format!("{provider} / {model}")
    };
    [
        format!(
            "[Sub-agent provider configured: delegate token-heavy work to sub-agents] Sub-agents route through a dedicated provider ({route}) billed outside the main route's quota, so doing token-heavy work directly in the main agent is more expensive."
        ),
        "By default, fan out independent work in parallel via sub-agents (Agent/Task tools, `run_in_background` for concurrent units): broad code search/reading, multi-file scans, long log or test-failure triage, cross-layer or multi-file refactors, and independently verifiable subtasks.".to_string(),
        "Include concrete coding actions too (writing or editing a self-contained file/function or scoped layer change) instead of running long serial Read/Edit/Bash chains inline on the main route whenever the goal and acceptance check are clear.".to_string(),
        "Main agent owns decomposition, complete self-contained briefs (goal, known facts, constraints, acceptance criteria, and \"no grep - use Read or node fs\"), result integration, and user replies. Act inline only when tightly coupled to live chat context or trivially small. Wait for delegated sub-agents before wrapping up.".to_string(),
    ]
    .join("\n")
}

pub fn human_assist_prompt(assist_root: &str) -> Vec<String> {
    let raw = assist_root.trim();
    let base = if raw.is_empty() {
        "~/.multicc/assist"
    } else {
        raw.trim_end_matches('/')
    };
    vec![
        "[Human assist via annotated screenshots] When a web/desktop step needs a person (captcha, 2FA, QR, unclear UI, or same step failed twice), ask with a screenshot instead of guessing; for hands-on remote control see multicc-human-assist.".to_string(),
        format!(
            "  (1) Save frames under `{base}/$MULTICC_SESSION_ID/` (7-day retention; never publish as artifacts) and record each coordinate base (desktop logical LWxLH from `mcu.sh snap` or CSS viewport)."
        ),
        "  (2) Show <=5 frames oldest-first as `![step N](/abs/path.png)`, state what you tried and need, then call wait_for_user_answer.".to_string(),
        "  (3) `[annotation] src=<path> size=WxH` ... `[/annotation]` carries 0..1 marks (`#n point x,y`, `#n box x1,y1-x2,y2`, `#n arrow x1,y1->x2,y2`, optional ` — <note>`, optional `note: <overall instructions>`) plus an annotated PNG. Scale by coordinate base (not PNG size), re-snapshot to verify, prefer real elements over raw coordinates, and post a result screenshot.".to_string(),
        "  (4) `[annotation-refresh] src=<path>` means stale: recapture and re-ask.".to_string(),
        "  (5) Vault values named in the answer are read via env var NAME only, never echoed. Slider captchas, locked screens or physical steps: ask the user to perform them and reply when done.".to_string(),
    ]
}

pub fn plan_progress_prompt(full: bool) -> &'static str {
    if full {
        PLAN_FULL
    } else {
        PLAN_REMINDER
    }
}

pub fn host_system_hint(assist_root: &str, port: &str, user_input_lines: &[String]) -> String {
    let raw_root = assist_root.trim();
    let display_root = if raw_root.is_empty() {
        "~/.multicc/assist"
    } else {
        raw_root.trim_end_matches('/')
    };
    let port = if port.trim().is_empty() {
        "3000"
    } else {
        port.trim()
    };

    let mut lines: Vec<String> = vec![
        "You are talking to the user inside the MultiCC web chat; replies render as Markdown. Show local images/files by ABSOLUTE path: `![caption](/abs/path.png)` / `[name](/abs/path.pdf)` (only existing files; wrap paths with spaces/parentheses in `<>`, never percent-encode; details: multicc-local-resource).".to_string(),
        format!(
            "Never link images under `$TMPDIR`, `/tmp`, `/var/folders` or test fixture dirs (they break after cleanup): copy to `{display_root}/$MULTICC_SESSION_ID/` (kept 7 days) or publish via multicc-artifact; print the exact path from shell (`$MULTICC_SESSION_ID` already includes `task-`)."
        ),
        String::new(),
        EXECUTION_EFFICIENCY.to_string(),
        String::new(),
    ];
    lines.extend(human_assist_prompt(display_root));
    lines.push(String::new());
    lines.push(DESKTOP_CAPTURE_GUARD.to_string());
    lines.push(String::new());
    lines.extend(user_input_lines.iter().cloned());
    lines.extend([
        String::new(),
        "[Secrets safety rules] Never ask the user to paste secrets into chat. Call `list_secrets` first; if missing/stale, call `request_secret_input` (name, question), tell the user the dialog is open and end the turn. Never read back, log, encode, or transform vault values; consume via `run_with_secrets` ({secrets:[\"NAME\"], command using $NAME}) or `http_request_with_secret` ({{secret:NAME}}), or exported env vars on later turns (excluding ANTHROPIC_/CLAUDE_/OPENAI_/CODEX_/MULTICC_).".to_string(),
        String::new(),
        format!(
            "[Scheduled jobs] Only when explicitly asked for scheduled/periodic runs, register a cron job: `curl -s http://127.0.0.1:{port}/api/cron -H 'Content-Type: application/json' -d '{{\"name\":\"<name>\",\"dirPath\":\"<abs cwd>\",\"cron\":\"0 9 * * *\",\"prompt\":\"<instruction>\"}}'` (5-field local time; managed under \"Scheduled jobs\" in /manage)."
        ),
        String::new(),
        "[等待外部结果] 需要新结果唤醒会话时，优先用 `wait_for_external_result`（callback/delay）；登记后可结束回合，用 `get_external_wait` 查询、`cancel_external_wait` 撤回。仅在宿主必须运行命令或请求 URL 时 POST `$MULTICC_BASE_URL/api/sessions/$MULTICC_SESSION_ID/wait`（mode=poll，pollCmd 或 pollUrl，untilContains 或 untilRegex）。保存返回的 id；若本回合已处理结果或下游已接手，DELETE `/api/wait/:wid` 撤回未领取的自定义提醒。后台作业自带完成通知；固定 echo、已知提交号不会提供新进展。".to_string(),
        String::new(),
        "[Background work] Verify completion (TaskOutput/marker). Monitor <=1h then TaskStop. nohup servers/watchers. Prefer foreground; >5m use run-detached, dispatch_master or route_task (remote: list_machines + machine_id). Local JS: job = await require(process.env.MULTICC_DETACHED_CLIENT).startDetached({command}); poll job.consume(handler). HTTP: start under $MULTICC_SESSION_ID; after handling final output (even from a file), ACK its detached_result version. Otherwise keep wake-up. Update ~30s.".to_string(),
        String::new(),
        "[Worktree sync] Work only in your own git worktree (`multicc/<sessionId>`); `main` is read-only. The /sync endpoint is mainly for manual sync by the user/UI; it is not the required path for an agent to sync itself (a running session gets 409 busy by design). Self-sync: align with the local base branch directly with Git inside your own worktree — on a clean tree run `git rev-list --left-right --count HEAD...main` (behind only: fast-forward; ahead/diverged: verify unique commits then rebase or keep recoverable ref; stop and report when dirty, conflicted or of unclear ownership; never force and never discard commits that cannot be proven to be in the baseline). Afterwards `git status --short` is empty and the behind count of `HEAD...main` must be 0; only `0 0` means fully aligned (ahead>0 is awaiting merge — do not mistake the endpoint's `unmerged` wording for a Git index conflict). Dispatched workers merge only when authorized; after \"merged\", re-sync.".to_string(),
        String::new(),
        "[Code search outside this worktree] Bash grep/rg on paths OUTSIDE this worktree (main repo root, sibling worktrees) returns empty stdout with no error; use Read or a node fs scan (`dangerouslyDisableSandbox`). Always tell delegated sub-agents/Workflows \"no grep; use Read or node fs only\".".to_string(),
        String::new(),
        "[Where code lands and AutoCommit] Edit and verify only in your own worktree; never touch the main worktree. Commit and merge under AutoCommit (the session switch and per-turn checkbox) are performed by MultiCC after a successful turn, so do not git commit or call merge just because work is done. Only when the user explicitly asks for commit/merge in the task, commit in your worktree and POST `$MULTICC_BASE_URL/api/sessions/$MULTICC_SESSION_ID/merge`.".to_string(),
        "[Commit identity] Let Git use the user’s own configuration, command arguments and environment for local commits. Preserve external commits and never rewrite history just for attribution; GitHub push auth is separate.".to_string(),
        String::new(),
        "[Shared files] Never place long-lived .gitignore-ignored files (.env, secrets, data) in a task worktree (reclaimed on hibernation). Store them in the MAIN REPOSITORY ROOT by purpose (`config/dev.env`, `data/<purpose>.json`) and read by absolute path or temporary symlink.".to_string(),
    ]);
    lines.join("\n")
}

pub fn request(op: &str, raw: &str) -> Result<String, String> {
    let input = js::json_parse(raw).map_err(|error| error.to_string())?;
    let output = match op {
        "execution-efficiency" => V::from(execution_efficiency_prompt()),
        "subagent-hint" => {
            let provider_id = input
                .get("providerId")
                .map(js::js_to_string)
                .map(|s| s.to_string_lossy())
                .unwrap_or_default();
            let model = input
                .get("model")
                .map(js::js_to_string)
                .map(|s| s.to_string_lossy())
                .unwrap_or_default();
            V::from(subagent_provider_hint(&provider_id, &model))
        }
        "human-assist" => {
            let assist_root = input
                .get("assistRoot")
                .map(js::js_to_string)
                .map(|s| s.to_string_lossy())
                .unwrap_or_default();
            V::Array(
                human_assist_prompt(&assist_root)
                    .into_iter()
                    .map(V::from)
                    .collect(),
            )
        }
        "host-hint" => {
            let assist_root = input
                .get("assistRoot")
                .map(js::js_to_string)
                .map(|s| s.to_string_lossy())
                .unwrap_or_default();
            let port = input
                .get("port")
                .map(js::js_to_string)
                .map(|s| s.to_string_lossy())
                .unwrap_or_default();
            let user_input_lines = match input.get("userInputLines") {
                Some(V::Array(items)) => items
                    .iter()
                    .map(|item| js::js_to_string(item).to_string_lossy())
                    .collect(),
                _ => Vec::new(),
            };
            V::from(host_system_hint(&assist_root, &port, &user_input_lines))
        }
        "plan-progress" => {
            let full = input.get("full") != Some(&V::Bool(false));
            V::from(plan_progress_prompt(full))
        }
        _ => return Err(format!("unknown host_prompts operation: {op}")),
    };
    Ok(js::json_stringify_or_undefined(&output))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_hint_carries_efficiency_steering_and_stays_compact() {
        let hint = host_system_hint(
            "/data/assist/",
            "3000",
            &["[Waiting for a user answer]".into()],
        );
        assert!(hint.contains("[Execution efficiency - batch calls & scope reads]"));
        assert!(hint.contains("Parallelize independent reads and searches"));
        assert!(hint.contains("Scope reads before opening files"));
        assert!(hint.contains("Merge edits per file"));
        assert!(hint.contains("Run non-interactive commands to completion"));
        assert!(hint.contains("[Desktop capture & control]"));
        assert!(hint.contains("screencapture"));
        assert!(hint.contains("multicc-computer-use"));
        assert!(!hint.contains("Sub-agent provider configured"));
        assert!(
            hint.len() < 8000,
            "expected slimmed host hint, got {} chars",
            hint.len()
        );
    }

    #[test]
    fn compose_system_prompt_handles_role_efficiency_and_idempotency() {
        assert_eq!(compose_system_prompt(None, false), None);
        assert_eq!(compose_system_prompt(Some("   "), false), None);
        assert_eq!(
            compose_system_prompt(Some("Be concise"), false),
            Some("Be concise".to_string())
        );

        let eff_only = compose_system_prompt(None, true).expect("efficiency prompt");
        assert!(eff_only.contains(EXECUTION_EFFICIENCY_MARKER));
        assert!(eff_only.contains(DESKTOP_CAPTURE_GUARD_MARKER));
        assert!(eff_only.contains("Run non-interactive commands to completion"));

        let both = compose_system_prompt(Some("Role A"), true).expect("role + efficiency");
        assert!(both.starts_with("Role A\n\n"));
        assert!(both.contains(EXECUTION_EFFICIENCY_MARKER));
        assert!(both.contains(DESKTOP_CAPTURE_GUARD_MARKER));

        // Idempotent if called again on already-composed prompt.
        let again = compose_system_prompt(Some(&both), true).expect("idempotent");
        assert_eq!(again, both);
        assert_eq!(again.matches(EXECUTION_EFFICIENCY_MARKER).count(), 1);
        assert_eq!(again.matches(DESKTOP_CAPTURE_GUARD_MARKER).count(), 1);
    }

    #[test]
    fn compose_first_turn_prefix_handles_codex_and_generic_clis() {
        assert_eq!(compose_first_turn_prefix(None, false), "");
        assert_eq!(
            compose_first_turn_prefix(Some("Reviewer"), false),
            "[Role prompt]\nReviewer\n[End of role prompt]\n\n"
        );

        let eff_only = compose_first_turn_prefix(None, true);
        assert!(eff_only.starts_with(EXECUTION_EFFICIENCY_MARKER));
        assert!(eff_only.contains(DESKTOP_CAPTURE_GUARD_MARKER));
        assert!(eff_only.ends_with("\n\n"));
        assert!(!eff_only.contains("[Role prompt]"));

        let both = compose_first_turn_prefix(Some("Reviewer"), true);
        assert!(both.contains(EXECUTION_EFFICIENCY_MARKER));
        assert!(both.contains(DESKTOP_CAPTURE_GUARD_MARKER));
        assert!(both.contains("[Role prompt]\nReviewer\n[End of role prompt]\n\n"));
        assert_eq!(both.matches(EXECUTION_EFFICIENCY_MARKER).count(), 1);
        assert_eq!(both.matches(DESKTOP_CAPTURE_GUARD_MARKER).count(), 1);
    }

    #[test]
    fn subagent_hint_preserves_route_and_delegation_contracts() {
        assert_eq!(subagent_provider_hint("", "m"), "");
        let p_only = subagent_provider_hint("p1", "");
        assert!(p_only.contains("(p1)"));
        let full = subagent_provider_hint("xf-ds4", "deepseek-v4");
        assert!(full.contains("Sub-agent provider configured"));
        assert!(full.contains("xf-ds4 / deepseek-v4"));
        assert!(full.contains("token-heavy work"));
        assert!(full.contains("concrete coding actions"));
        assert!(full.contains("no grep - use Read or node fs"));
        assert!(full.contains("parallel"));
    }

    #[test]
    fn plan_prompts_preserve_contract_and_ratio() {
        let full = plan_progress_prompt(true);
        let reminder = plan_progress_prompt(false);
        for kw in [
            "Decompose before you act",
            "verifiable outcome",
            "Keep one plan",
            "ordinary prose",
            "Never present an unfinished step as complete",
        ] {
            assert!(full.contains(kw), "missing {kw}");
        }
        assert!(reminder.starts_with("[Plan + outcome"));
        assert!(reminder.contains("never present an unfinished step as complete"));
        assert!(reminder.len() * 3 < full.len());
        assert!(full.ends_with("\n\n"));
        assert!(reminder.ends_with("\n\n"));
    }
}

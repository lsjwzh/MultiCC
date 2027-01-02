# Changelog

All notable changes to MultiCC are documented in this file.

## v2.27.35 - Relay usage reporting and Android remote screen recovery (2027-01-02)

- Show daily outbound token usage for shared providers in Air, with per-model totals and historical labels that remain available after a share is revoked.
- Restore missing default employees in existing file stores while preserving user changes.
- Improve Android remote screen playback in app 2.50.38+242. Reuse frame buffers to reduce garbage collection pauses and request a new keyframe when the H.264 decoder stalls.
- Adapt the macOS remote screen capture rate to network conditions when connected to a compatible mobile client.
- Add automated mobile tests for remote gestures and playback under poor network conditions.

## v2.27.34 - Air voice panel CSS fix, worktree auto-sync, live Air terminal status, and turn progress updates (2027-01-02)

- Fix missing voice panel CSS in the collapsed Air composer state that caused the page to clip into a large blue circle, align the Web Chat and Air voice composer HUD and refine panel styles with real-time streaming dictation, and restore missing terminal voice localization keys (`termVhInsertTitle`, `termInsert`, `voiceTranscribeDone`) in the generated i18n catalog.
- Auto-align equivalent ghost divergence, drop clean ghost merges, and add a per-session `autoSync` toggle across the Rust core/gateway, Web Chat, and Flutter client (`2.50.37+241`).
- Report live Air terminal session state and inject configured Claude provider settings into terminal launches.
- Improve turn progress live tracing, settled history snapshots, turn-progress card presentation, and turn-explain summaries across the Rust core/gateway, Web Chat, and Flutter client (`2.50.37+241`).
- Detect missing or expired native CLI sessions across supported CLIs and recover turn execution cleanly without dropping user turns.

## v2.27.33 - Remote screen control and queued message reliability (2027-01-01)

- Fix remote-screen gesture, H.264, WebRTC, P2P, and touch-controller paths across the Flutter client and macOS Agent, including safer pointer activation and direct-drag handling.
- Fix queued-message editing and staged-send reconciliation so edited messages remain consistent across queue snapshots, claims, and chat metadata.
- Harden Rust Codex transcription, AGY relay, maintenance, and cron paths while keeping provider and session state isolated.
- Refresh localized catalogs, voice composer/setup behavior, and the associated regression coverage.

## v2.27.32 - Air voice workflows and smart routing updates (2026-12-31)

- Improve Air task groups, voice dictation and composer workflows across web and Flutter clients, with updated localized catalogs and regression coverage.
- Refine smart routing, provider balance and quota handling in the Rust gateway, including voice transcription and model catalog updates.
- Add blocked AutoCommit guidance, local Web2API bundling support and more resilient local Chrome/CDP retries.
- Preserve the shared voice composer streaming contract while keeping the one-shot recording fallback available to Chat and Air.
- Keep generated catalog budgets and Windows gateway fixtures aligned with the expanded localization and isolated test environments.

## v2.27.31 - AutoCommit deduplication and Air workspace improvements (2026-12-30)

- Prevent AutoCommit from creating empty merge commits or repeatedly wrapping merge titles when branches already contain the same content. Fast-forward synchronization now avoids redundant history while preserving conflict and local-file protection.
- Improve Air task-group navigation, task configuration, mobile workspace behavior, and smart-tier routing controls across the web and Flutter clients.
- Add Skydive voice controls and guided setup for remote desktop sessions.
- Allow cleanup of sessions after their project folder has been deleted, including Windows checkouts saved with extended path prefixes. Cleanup still checks the project path and branch.
- Expand employee defaults, session administration, task deletion handling, and localized UI coverage with regression tests for the updated routes and task flows.

## v2.27.30 - Air task group navigation and longer question lists (2026-12-30)

- Fix an error that prevented the Air task group board from showing navigation when opened. Folder and topic buttons now appear as their data loads.
- Session questions now keep all choices when a list has more than 12 options. Updated tool guidance tells agents when to allow multiple selections.

## v2.27.29 - Cross-machine queue rescue, Agent build 14 permission guide, and voice settings refinements (2026-12-30)

- **Organize Air tasks in shared folders**. Devices connected to the same MultiCC server share folders. Conflicting edits prompt a review before saving. Task directories and worktrees stay in place.
- **Reuse custom routing rules**. Web and mobile can reuse the last saved smart routing rules when starting a task.
- **Recover interrupted Claude Code downloads on macOS**. If the native installer loses its connection, MultiCC can fetch and verify the release directly.
- **Warn before deleting referenced history**. Web and mobile now warn when deleting a task could break references from other tasks. Context details mark missing sources so readers can tell when the original history is unavailable.
- **Upgrade macOS MultiCC Agent to build 14**: add a non-activating floating permission guide window (`AgentPermissions.swift`) to help drag MultiCC Agent into System Settings, and refresh the remote-screen/global permission guidance copy across Web and i18n source catalogs.
- **Refine cross-end voice settings and Whisper presets**: scope inherited `OPENROUTER_API_KEY` credentials strictly to the official OpenRouter endpoint in the Rust gateway, and update Flutter (`2.50.28+232`) and Web Air voice settings, dictation, and composer panels with matching tests.
- **Simplify Air UI and update newcomer demo**: streamline `air.html`/`air.css`/`air.js` and `air-navigation.css`, and refresh `public/newcomer-demo.html`.
- **Keep local CLI sync runtime state out of Git**: untrack `local-cli-sync-state.json` and `local-cli-sync-backups/`, add them to `.gitignore` and repository artifact checks, sync `app/assets/i18n/{zh,en}.json` with `public/i18n-catalog.js`, and ratchet the generated catalog line budget.

- **Add cross-machine session-queue rescue endpoints**: paired machines can now read a session's FIFO queue state (`GET /api/cross-machine/session-queue/:sid`) and run queue control actions (`POST /api/cross-machine/session-queue/:sid/action` — `insert_queued`/`resolve`/`resume`/`skip`/…, same `confirm: true` contract as the local endpoint) with their machine grant, so a remote dispatcher can revive a session whose consumer died without opening the web UI on the target machine.
- **Keep dispatched sessions visible in the cross-machine roster**: sessions with non-terminal dispatches parked on them now stay in `GET /api/cross-machine/targets` even when archived, are marked with `parkedDispatches`/`archived`, and are stable-sorted ahead of idle sessions so the capped page can no longer hide sessions that still have queued work.

## v2.27.28 - Relay host-exec approvals and background jobs, API error policy, and Air employee runtime defaults (2026-12-29)

- **Coordinate host-exec across relay turns**: verify one-time cwd approvals and coordinate background jobs across relay turns in Rust, with hardened approval and background-job handling from code review and ported host-exec test configs passing `data_root`.
- **Harden API error policy and retry decisions**: extend `api_error_policy` envelopes, patterns, and retry-time logic, and remap Codex models across providers during compaction and switches.
- **Improve smart routing and provider selection**: refine `agy_quota`, provider proxy/selection pool, quota health, and auto-provider selection key/runtime turn machine.
- **Default Air employee runtime to global smart routing**: align the employee runtime with `MultiCCRunConfig`, streamline the editor UI, and add an aux local skill advisor.
- **Polish Flutter run config and chat UX**: update run-config sheets/lanes/models, employee mentions, and session creation dialogs, with matching tests.

## v2.27.27 - macOS 26 Rust gate, standalone screen control, and Web2API quota tracking (2026-12-29)

- **Move Rust release gate macOS jobs to `macos-26`**: switch `parity` and `gateway-tests` in `.github/workflows/rust-kernels.yml` (and preflight evidence verification in `scripts/release-rust-evidence.js`) from `macos-15` to `macos-26` to avoid hosted runner acquisition timeouts (supersedes unreleased tag `v2.27.26`).
- **Add standalone screen control entry in Air**: open view-only remote screen control directly from the web sidebar or mobile/app top bar without requiring an active task, with updated mobile navigation and remote-screen tests.
- **Add Web2API quota tracking and estimated token readouts**: support local `gemini-web2api` quota polling and gateway balance integration, and display estimated turn usage and cache-unreported hints across Web and Flutter.
- **Harden Flutter provider switching and quota sync**: prevent stale or late vendor quota responses from overwriting the newly selected provider's limit bar.

## v2.27.26 - Switch macOS release builds to macos-26 with minos floor gate (2026-12-29)

- **Switch macOS release packaging runners to `macos-26`**: move `Package darwin-arm64` and `Package darwin-x64` in `.github/workflows/desktop-release.yml` off the congested `macos-15` hosted pool to avoid 15-minute runner acquisition timeouts (supersedes unreleased tag `v2.27.25`).
- **Enforce macOS 11.0 deployment target and `minos` gate**: pin `MACOSX_DEPLOYMENT_TARGET=11.0` for macOS release builds and add `scripts/check-macos-minos.js` to verify via `vtool` that all shipped macOS binaries (`multicc-standalone`, Rust companions, plugins, and universal `MultiCCAgent`) stay within `minos <= 11.0`.

## v2.27.25 - Parallelized release pipeline, employee route presets, and chat project file links (2026-12-29)

- **Accelerate CI and release workflows**: split `rust-kernels` into parallel parity and sharded `cargo-nextest` gateway test jobs on `macos-15`, consolidate 64 gateway integration test binaries into 2, auto-trigger Rust preflight on release bumps to `main`, and stabilize Windows concurrency and employee picker tests.
- **Update optional `gemini-web2api` plugin**: improve proxy handling and supervisor lifecycle resilience.

- **Open project files from chat on Web and Flutter**. Relative Markdown links and images now use the session’s working directory, including for history with an available worktree. Web opens supported files in the attachment preview. External URLs and MultiCC routes keep their usual behavior.
- **Preset the employee default route with smart routing first**: the virtual employee editor's default route is now a dropdown with an explicit "smart routing" option plus provider routes from `/api/providers` filtered by the chosen CLI family (Web falls back to free text when the catalog is unavailable; Flutter mirrors the same dropdown), so users pick presets instead of typing route IDs.
- **Surface the default route (Provider) in the default-visible virtual employee form**: the employee editor now shows the default CLI and default route ID alongside name and work instructions on both Web and Flutter, since MultiCC routes providers natively (unlike CLI-owned model settings); model/effort stay under "More settings", and saving with no default CLI still omits `runtime` so stored values are preserved.

## v2.27.24 - Live Windows Registry CLI discovery, Codex proxy model isolation, and remote screen control polish (2026-12-28)

- **Discover CLIs installed after MultiCC starts on Windows**: add read-only Windows Registry helpers (`multicc_cli_bridges::windows_registry`) to read the latest system and user `PATH` (expanding `%VAR%` references and deduplicating case-insensitively) and query installed OpenAI ChatGPT / Codex MSIX packages without spawning subprocesses, needing admin rights, or enumerating ACL-protected `WindowsApps` directories.
- **Find Windows Codex CLI across desktop MSIX, staged bin, and npm installs**: extend `multicc_core::windows_tools::discover_tools` and `cli_bin::resolve_codex_bin` to locate bundled `codex.exe` inside `OpenAI.Codex_*` / `OpenAI.ChatGPT-Desktop_*` packages (explicitly ignoring the Electron GUI `Codex.exe`), `%LOCALAPPDATA%\OpenAI\Codex\bin`, `%LOCALAPPDATA%\Programs\OpenAI\Codex\bin` (with prerelease-aware version ordering), and `%APPDATA%\npm`, and wire gateway Windows startup `PATH` preparation directly through `discover_tools`.
- **Prevent cross-provider Codex model leakage during compaction and switches**: remap mismatched Codex request models (including pre-turn `model_downshift` compaction payloads) in the local Codex proxy to the active provider's target model and strip GPT-6.x-only `reasoning.context` fields when remapping across providers.
- Upgrade Android and iOS to **2.50.25 (build 229)** with clearer touch/mouse remote-screen control activation prompts and pointer guidance, and split remote-screen painters into a dedicated library part to stay within the source-line budget.

## v2.27.23 - Multi-CLI local terminal switcher, Aux AI Executor, and Gemini Web2API forwarder (2026-12-28)

- **Switch the local terminal between multiple CLI engines**: the provider hub gains a multi-CLI local terminal switcher with local proxy sync, adding OpenCode, ZCode, and Kimi support alongside the existing engines so a session can jump between locally installed CLIs from one place.
- **Run Aux jobs through the built-in AI Executor**: the Aux Agent adds audit fixes, built-in diagnostics, and a Built-in AI Executor CLI option, so cron and Aux job execution can ride on the resident executor instead of an external CLI.
- **Run and forward requests through the `gemini-web2api` plugin (0.3.2)**: the plugin now supervises its bundled native service binary directly and includes a built-in HTTP forwarder and isolation proxy binding, so clients can reach Web2API through the plugin port or the MultiCC service route with peer and status UI diagnostics.
- **Isolate CLI-bound runtime defaults for virtual employees**: switching an employee task's CLI away from its stored default (or dispatching across CLI families) now clears incompatible `model`, `provider`, `providerSelection`, `effort`, `agent`, and `subagent` fields instead of leaking mismatched tuples, clears `providerSelection` on providerless lanes, and streamlines virtual employee copy and pickers across Web and Flutter.
- Speed up local Rust builds and release pipelines: 4-way cargo jobs with a nice-wrapped fast test loop, a pinned toolchain, a low-impact cargo wrapper so builds yield to foreground load, and unified tag release workflows (`desktop-release` calling `release.yml` to share test gates and avoid duplicate Cargo rebuilds).
- Upgrade Android and iOS to **2.50.24 (build 228)** with the Built-in AI Executor CLI option, refreshed CLI names, connection diagnostics, faster task creation, updated employee UI copy, and improved navigation from notifications.
- Distinguish local network and proxy outages from provider failures to avoid switching providers when the connection itself is down.
- Fix provider switching, session listing, and gateway stability: keep Codex model ownership and session profile binding scoped to the selected provider on switches, include OpenCode native entries in the smart pool and switch to Auto mode when applying automatic presets, tolerate reclaimed source sessions when listing `/api/sessions`, export `quickCli` in the Air console, raise the macOS `launchd` `NumberOfFiles` limit to `10240`, and add gateway performance/resilience improvements (SWR AGY quota caching, Aux job queue pruning, compact session writes, CLI catalog negative cache, paired-machine proxy cooldown circuit breaker, and session-list caching).
- Fix the runtime-write inventory anchor for the portable Git directory after its logic moved into `multicc_core::git_binary`, and raise the generated i18n catalog line budget.
- Stabilize the Rust kernels gate across platforms: retry the background `ff-only` worktree sync briefly instead of silently skipping it while turn-finalization locks are still contended, and scope the desktop-guard PATH launch assertion to Unix, where the guard stubs exist.

## v2.27.22 - Per-line stream idle timeout for Codex lanes and Gemini optional plugins (2026-12-23)

- **Configure the Codex stream idle timeout per line**: the gateway now computes a stream idle timeout for each provider line (default 90 seconds) and an optional separate value for the sub-agent line, and passes both to the Codex runner. The runner clamps values to 10-600 seconds (0 falls back to the default) instead of using a hard-coded 90 seconds, so slow lines such as Web2API that return data only after the full generation finishes can be given a longer window.
- Add the optional `gemini-web2api` and `gemini-session-keeper` plugins (Rust, with local build/install scripts, a status UI and an end-to-end test) for connecting a Gemini web session to Codex lanes.

## v2.27.21 - Smart-routing escalation floor, AI direct-pick guardrails, and unified line policy (2026-12-22)

- **Enforce a hard escalation floor on upward tier nudges**: when a session applies an upward tier nudge (`smartTierNudge: "up"`), smart routing now requires the selected slot's effective score to be strictly stronger than what the previous turn actually ran (accounting for the recorded reasoning effort or the effort embedded in an `agy` model id), capping at the strongest slot in the pool that can serve the turn (for example excluding a non-vision model on an image turn) instead of landing back on the same or a weaker rung. Both AI direct picks and local utility scoring enforce this floor.
- **Hand unguarded AI direct picks back to local scoring**: when an Aux verdict picks a superseded model generation (unless custom routing rules are active), a model lacking required capabilities (such as vision on an image turn or a sufficient context window), a slot below the escalation floor, or the exact line and model that failed on the previous turn while that line is still recovering, smart routing hands the turn back to local utility scoring with a recorded reason rather than landing on the unpenalized pick.
- **Preserve literal `agy` effort rungs and `effortHint` defaults in direct picks**: match literal model ids before normalized ids so Antigravity rungs that fold effort into the model id (such as `-low` vs. `-xhigh`) land on the exact rung Aux named rather than the first-listed rung sharing the base name; on lanes with a separate reasoning effort, an Aux pick without an explicit effort follows `effortHint` (falling back to `medium`) instead of defaulting to the first-listed level.
- **Share one `LinePolicy` between the Aux candidate table and final selection**: unify line-level eligibility rules (hard-blocked or cooldown health, cross-CLI, cross-trust pinning against the sticky line even when the sticky line was already attempted, background restrictions, and attempted providers) so the Aux evaluator is only offered lines that `select_best` can actually accept.
- **Record structured `PreviousTurn` history for smart routing and cache keys**: persist the previous turn's CLI lane, provider, model, reasoning effort, tier, and sanitized outcome/error under `autoProviderLastRoute.lastTurn`, include it in the Aux prompt (referencing the line's current row in the candidate table or noting when it dropped out), and fold `PreviousTurn::fingerprint()` into the smart-evaluation cache key so a changed turn outcome never reuses a stale cached verdict.
- Add replay and gateway integration tests covering `agy` rung matching, escalation floors, capability and recovery handbacks, unified `LinePolicy` filtering, and previous-turn persistence.

## v2.27.20 - README refresh for engines and smart routing (2026-12-22)

- Refresh `README.md` and `README.zh.md`: list Antigravity (`agy`) among the supported engines and in the engine badge, and document the smart-routing Details inspector and one-shot tier nudge that shipped in v2.27.14 and v2.27.15.
- Documentation-only release: no runtime, installer or app behavior changes.

## v2.27.19 - CDP dialog approval via MultiCC Agent and immediate queue insertion during unattended runs (2026-12-21)

- **Approve Chrome's remote-debugging dialog through MultiCC Agent**: while `multicc-cdpd` waits for a CDP handshake on macOS, it now asks the resident MultiCC Agent (new `approve-cdp-dialog` op over `agent.sock`) to find and press "Allow" in the target browser's "Allow remote debugging?" dialog (default `Google Chrome`), instead of running `osascript` / System Events itself. Accessibility permission stays on the single signed `MultiCC Agent.app`, so macOS no longer attributes an extra permission prompt to `multicc-gateway`. The gateway now passes `MULTICC_AGENT_SOCK` and `MULTICC_AGENT_DIR` through to the daemon, and the MultiCC Agent build moves to 12.
- If the Agent is not running, lacks Accessibility permission, or is an older build without the new op, auto-approve logs the specific reason and falls back to the existing manual Allow / timeout backoff path.
- **"Insert now" takes over an unattended session immediately**: an inserted queue entry (`insert_queued`) is now the priority entry, so it is claimed right away even during an unattended fault-backoff window (`retryAt`) or while a question is open. Inserting also pauses active unattended supervision (`pausedBy: "input"`) and clears the armed retry.
- Cancelling an inserted entry clears its priority and supersession marks, so inserting another queued message is no longer refused with `active_supersession_in_progress`; a supersession now only blocks while the superseded entry is still pending or leased.
- Settle a turn interrupted by queue insertion, force-insert, or a new user message as a deliberate user cancel (`user_cancelled`, idle) instead of a fault, and end a cancelled turn cleanly when it reaches a mid-turn route switch or retry instead of re-arming it.
- Recognize unattended recovery deliveries by the `unattended-recovery:` client message id on the payload (receipts carry `sr_<hash>` ids), and match fault-recovery messages with or without the mute prefix, so recovery work is admitted and prioritized correctly.
- Let the standalone scheduler claim legacy task-shell queue entries that predate the `nativeShellWork` flag, and skip re-publishing the chat queue snapshot on session wake when it has not changed.
- Add regression tests for queue insertion during fault backoff, supersession cleanup, legacy task-shell claiming, recovery receipt detection, and the new cancel sources.

## v2.27.18 - Antigravity missing-conversation recovery (2026-12-17)

- **Recover when an Antigravity native conversation is gone**: if an `agy` turn resumes a conversation (`--conversation <id>`) that no longer exists on the active account or remote host (for example after switching or deleting an AGY account, or pruning remote brain state), the gateway clears the stale conversation id, builds a bounded checkpoint from the MultiCC chat history (the active turn is excluded), and retries the same message once as a fresh native conversation. A system warning says that the context was rebuilt and the message was retried.
- If the turn can no longer be replayed safely inside the same turn, the dead conversation id is still cleared, so the next user message starts cleanly instead of failing with `conversation not found` forever.
- Do not count a missing native conversation against route health: it is a stale session reference, not a provider or account fault.
- **Clear stale native session ids when an AGY or CodeBuddy account changes**: changing the account of a session, or deleting an account that sessions still reference, now clears that CLI lane's stored native session ids even when the lane is not the active one, and also clears the prompt ledger together with the session ids when it is the active CLI, so a session never resumes a conversation that belongs to a different account.
- Keep failed-turn error text readable: stderr that only echoes the error line already reported on stdout (such as `error: conversation "<id>" not found`) is no longer appended a second time.
- Add a regression test for the missing-conversation recovery.

## v2.27.17 - OpenRouter usage bridge fail-fast diagnostics (2026-12-17)

- Make the `scripts/openrouter-usage` isolated-browser bridge **fail fast with a specific cause**: a Chrome network error page (`chrome-error://`) now reports its `ERR_*` code and a Cloudflare block page reports that the egress IP was refused, instead of both waiting out the 45-second polling deadline behind a generic timeout; the top-level error line now carries the actual reason (up to 400 characters) instead of one fixed message.
- **Auto-start the isolation environment** when it is not running: the bridge probes it first and only runs `mbrowser start` on an explicit not-running verdict, so any other probe failure still surfaces instead of masking the real cause. The default profile is now `iso:openrouter-usage` (override with `OPENROUTER_BROWSER_PROFILE`).
- Execute `mbrowser` **directly** rather than through `process.execPath`, because it is a POSIX shell wrapper now rather than a Node script, and wait up to 5 seconds of stable readings when the upstream chart first serves its latest-two preview, so the full history can hydrate before the snapshot is taken.
- Ignore the repository-root `tmp/` scratch directory in `.gitignore` so throwaway screenshots and dumps are never committed.
- Add regression tests for the network error page, the Cloudflare block page, and the transient latest-two preview.

## v2.27.16 - Paired-machine client TLS reuse (2026-12-17)

- Load the OS root certificate store **once per process** for paired-machine HTTPS clients instead of re-reading and re-parsing every root certificate each time a client is built; the shared copy is loaded off the async workers, and the client falls back to reqwest's built-in native roots if the shared load fails or comes back empty.
- Reuse the pooled machine client for **stream requests**: streams no longer build a fresh reqwest client (and a new rustls root store) per call, so they share one TLS configuration and connection pool while request deadlines stay per-request. Together these remove a large share of the gateway's CPU spent on certificate parsing under paired-machine traffic.

## v2.27.15 - Smart-routing detail inspector and borrowed-CLI relay observability (2026-12-14)

- Add a **Smart Routing Details** inspector to web chat: auto-routed messages gain a "Details" button that opens a panel (Overview / Request / Response / Raw JSON tabs) showing the request data, response data, and scoring behind each routing decision, with one-click copy-JSON. Decisions are labeled by mode (AI Direct, Rule Scored, Cache Locked, Failover Switch, Jev Judge, Fallback); records created before detailed traces were enabled fall back to a summary-only view.
- Add an **Air provider local-login toggle**: each account can be Enabled or Disabled for local login. Disabling removes that login from manual and smart selection (sessions pinned to it must pick a new route) while the underlying terminal stays signed in, plus new "select a default route" / "select an account" affordances in the provider sheet.
- Introduce **borrowed-CLI (借道) relay observability**: a dedicated append-only JSONL log (`<data_root>/logs/relay-YYYY-MM-DD.jsonl`, one file per UTC day) records relay turns, their dial timings, and tunnel reachability, separate from the copy-truncated 5 MB `multicc.log` tail, so "which hop failed at 07:12 three days ago" stays answerable. Retention folds into the existing log housekeeping.
- Add a continuous **relay reachability probe**: every configured relay host is dialled on a fixed interval and logged as `tunnel_probe`, stopping at the TCP/TLS handshake so it never sends the share token, opens a turn, or consumes remote CLI quota.
- Self-heal the **Sakura tunnel**: resolve SakuraLauncher 3.x's NatfrpService endpoint over the user-local socket and uniquely match the monitor address to a local tunnel before restarting it, skipping ambiguous or unmatched cases instead of restarting the wrong tunnel.
- Rework relay transport (`cli_relay_client`) and smart-routing scoring, and improve chat-history caching/indexing (`chat_history_cache`, `chat_history_index_db`, `chat_replay_buffer`), session-record ownership, turn classification, the provider catalog, and the trigger scheduler.
- Add `scripts/benchmark-gateway-residency.py`, a macOS A/B residency probe that compares two gateway binaries over idle, a fixed 720-request load schedule, and a 16-client burst.
- Upgrade Android and iOS to **2.50.21 (build 225)**.

## v2.27.14 - One-shot smart tier nudge for Air auto-routing (2026-12-13)

- Add a one-shot **tier nudge** to the Air smart pool: an ↑ Up / ↓ Down button pair appears next to the capsule whenever routing is smart (Global Smart or Smart switch), and clicking it shifts the next smart re-evaluation exactly one demand rung (Simple ↔ Standard ↔ Complex ↔ Frontier, clamped at both edges) while skipping the 24-hour routing cache lock. The nudge is consumed on the next turn — `turn_prepare` reads `smartTierNudge`, applies it, drops a "已按用户要求升/降档重判" note into the decision, and clears the key so it never repeats.
- Accept and validate the nudge over the session PATCH route (`smartTierNudge` must be `up`/`down`, otherwise 400), persist it on the session record, and clear it alongside `autoProviderLastRoute` whenever routing state is reset, so a stale nudge cannot leak into a later turn.
- Ship the four bilingual `airTierNudge*` catalog keys and raise the i18n source-line budget accordingly (11448 lines / 748432 bytes).
- Upgrade Android and iOS to **2.50.20 (build 224)**.

## v2.27.13 - Dispatch recovery backoff, dispatch-row retention, and process reclaim (2026-12-13)

- Back off **per operation** in cross-machine dispatch recovery: an unreachable peer is re-probed on a 2s → 8s → 30s → 120s ladder instead of every 2 seconds, and the recovery loop now sleeps until the earliest due retry, so a dead peer no longer turns `recover_remote` into a CPU hot loop (the mechanism behind a serve process spinning at 159% CPU for 26+ hours while a paired machine was down).
- Bring `orchestration_operations` into retention: terminal dispatch rows are pruned 7 days after both sides settled their receipts, with a 30-day hard TTL for terminal rows whose receipt is never acknowledged — unacked rows are never deleted inside the TTL, so receipt catch-up keeps working. Tune via `MULTICC_ORCHESTRATION_RETENTION_OPERATION_DAYS` and `MULTICC_ORCHESTRATION_RETENTION_UNACKED_OPERATION_DAYS`; the offline maintenance tool gained `--operation-days` / `--unacked-operation-days` and richer report counters.
- Reap the Codex turn subtree as a **process group**: the codex app-server now leads its own process group (its router-mcp child inherits it), and termination upgrades from single-pid SIGTERM to group-wide SIGTERM/SIGKILL, aligning the Codex path with the Claude path so bridge / app-server / router-mcp leftovers no longer survive a finished turn.
- Retire an idle `mbrowser-daemon` after 45 minutes without any IPC request instead of staying resident forever (override with `MBROWSER_DAEMON_IDLE_MS`, `0` restores the old behavior). Only headless Chrome instances the daemon launched itself are recycled — the daily browser, external attaches, and any headed window are always kept — and the next call transparently re-spawns and re-attaches via the profile SingletonLock.

## v2.27.12 - Smart-switch provider routing, native crate split, and Codex capacity notices (2026-12-13)

- Add a **Smart switch** auto-provider routing mode to the run-config sheet: pick a model and reasoning effort per turn from task difficulty, model capability, and available quota, with a policy preference (Quality first / Balanced / Save quota), a choice of difficulty assessor (the AI Assistant model, the JEV assessment service, or on-device local rules), optional custom routing rules, and an official "Global Smart" preset that carries your saved rules and exclusions. Soft preferences never override hard limits such as exhausted quota or unhealthy lines.
- Re-publish the model catalog verified against vendor sites, drop the unused `tierGroup`, give GLM-5 a relative cost (catalog revision 6), and match relay model spellings loosely so DeepSeek V4.1-Flash ranks above V4-Pro.
- Surface a stalled Codex turn: after 90 seconds without a new protocol event, emit a warning that the line may be queued or waiting on upstream capacity (`at capacity`) and suggest switching lines, since Codex retries those sampling errors internally without any visible event. Pin per-provider `request_max_retries`/`stream_max_retries`/`stream_idle_timeout_ms` so a stuck stream cannot hang forever.
- Distinguish cancellation sources when settling a turn: only an explicit user/control-plane cancel resolves to `idle`, while a server restart, an upstream/CLI interruption, or a provider cancel is treated as a fault and resolves to `error`. Persist a precise `cancelReason` (`user_cancelled`/`server_restart`/`interrupted`/`provider_cancelled`) and apply the same rule in task-state reconciliation so a non-user interruption is no longer misread as a clean idle.
- Hydrate the active provider's upstream base URL directly from the init/switch payload (`providerBaseUrl`) on Web and Flutter, and add `resolve_provider_base_url` in native core so the gateway can look up a concrete provider's configured base URL by `(app_type, id)`. Avoid a spurious provider-limit revision bump when only the base URL fills in, scope the in-flight quota key by revision, and drop a stale cached bar that no longer matches the incoming limit.
- Split client-side quota/limit bar handling into `public/chat-rate-limit.js`: bars are rendered once on the server and arrive as a `bar` field, while the client only caches, fetches, paints, and expands the two time-relative tokens (`{cd:...}` deadline and `{ago:...}` timestamp), rolling a passed deadline forward to its window's next reset so a long-cached bar never prints a stale percentage.
- Remove the language toggle button from the Web chat header.
- Internal: split the Rust gateway into focused workspace crates — extract `relay-transport`, `cli-bridges`, `cli-relay`, `cli-runner`, and `terminal` out of `gateway`, and break the largest gateway modules (`app`, `session_routes/native`, `task_shell_advanced`) into smaller files — to shrink the per-file surface and make the request path easier to audit.
- Upgrade Android and iOS to **2.50.19 (build 223)**.

## v2.27.11 - Voice dictation pooling, classification hardening, and gateway turn refactor (2026-12-09)

- Reuse warm voice-dictation WebSocket connections across recordings on Web and Flutter with a prewarmed hot pool and lazy ticket fetch, and flush the audio worklet within 50 ms on stop so the last words are not lost.
- Auto-refine finished dictation transcripts in the Flutter composer with a debounced call, submitting the refined text and falling back to the raw transcript.
- Compress dictation audio frames with fast gzip to cut upstream bandwidth.
- Detach the chrome-proxy-launcher relay and kernel subprocesses from the MultiCC process group on Unix (`setsid`) so service restarts no longer kill the egress of already-launched browsers; re-triggering `egress`/`probe` rebuilds the exit on the original port.
- Speed up Aux classification (smart routing, turn classify, task board) with tightened single-line-JSON prompts, and treat a `max_tokens` truncation that emits no text as an error instead of an empty result.
- Preserve the idle state of cancelled scheduled tasks during task-state reconciliation instead of overwriting it from a newer classify letter.
- Warm the shared TLS root store in the background so the first outbound `wss://` dial does not pay a cold keychain lookup; cache voice-settings dotenv reads by file stamp.
- Split native chat turn handling into explicit prepare/execute/finalization modules for auditable end-of-turn settlement.
- Upgrade Android and iOS to **2.50.18 (build 222)**.

## v2.27.10 - Rust gateway completes Node-host fallback removal (2026-12-08)

- Remove the dead Node-host forwarding branches from the remaining Rust gateway routes — voice, accounts, quotas, provider relay, secrets, subagent defaults, Air, orchestration, sessions, tasks, task shell, push, docs/memory, events, cross-machine dispatch, host ops, plugins, release history, and TUI mirror — and from the AGY and Claude CLI WebSocket relays, so every gateway request is served natively in Rust without the legacy fallback.
- Run the gateway test suites without a Node host (`--no-node`), aligning tests with the Rust-only request path and cutting roughly 43k lines of legacy branches and fixtures.
- Mobile apps are unchanged in this release and remain at **2.50.17 (build 221)**.

## v2.27.9 - Chat context, provider management, and gateway reliability (2026-12-08)

- Reduce repeated prompt context for native Claude and Codex sessions, and rotate eligible idle threads with a checkpoint when the prompt cache is no longer warm.
- Restore the live assistant bubble when streamed text arrives after a provider switch.
- Preserve in-progress chat text when reconnecting to a task, and keep AGY turns active while their own subagents are still writing.
- Render images and file attachments inside user messages on Web and Air with inline previews and a click-to-preview overlay, matching the Flutter app.
- Show saved CLI references when deleting a provider route and clear those references when an eligible session is detached. Update the provider management experience in Web and Flutter.
- Report the specific reason an Auto Provider selection was rejected when saving a provider route, instead of a generic invalid-selection error.
- Expand the Auto Provider smart-switching pool to 100 routes, with the Web editor mirroring the server's truncation and rejection details.
- Merge token usage split across stream events so providers like Kimi report accurate prompt and cache totals in native chat sessions.
- Show a transient chat notice while a send waits for the previous turn's writer lock to release, instead of failing silently.
- Show scheduled tasks and their paused state in Air on Web and Flutter, including tasks linked to existing schedules.
- Prevent false file-deletion triggers when a directory scan is truncated, and improve cron handling for schedules near minute boundaries.
- Restore tokenless loopback access and return HTTP 404 for unmatched routes in the Rust gateway. Improve session history writes, orchestration recovery, readiness reporting, and Feishu rich-text posts.
- Serve the Android APK as a single-stream download to prevent corrupt files from parallel range requests.
- Upgrade Android and iOS to **2.50.17 (build 221)**.

## v2.27.8 - Chat provider failover and installer improvements (2026-12-07)

- Recover from retryable provider failures, including CodeBuddy quota and connection errors, when the provider echoes an error before producing a reply or running a tool.
- Remove live bubbles from failed attempts when Web and Flutter chat switch providers, preserving replies already saved to the conversation.
- Add `--help` to the PowerShell installer and verify the Developer ID signature and notarization of each signed macOS disk image before publishing it.
- Upgrade Android and iOS to **2.50.16 (build 220)**.

## v2.27.7 - Turn progress explanations and Windows worktree fixes (2026-12-07)

- Open a plain-language explanation of live or historical turn progress in Web and Flutter chat. The explanation appears in a movable overlay and can be generated from the available trace when no auxiliary model is configured.
- Fix Windows worktree lookup and relocation by normalizing paths reported by Git and passing compatible paths to Git commands.
- Run the standard release gates for this version and include the updated turn-progress test classification.
- Upgrade Android and iOS to **2.50.15 (build 219)**.

## v2.27.6 - Plain-language turn progress explainer and Windows worktree relocation fix (2026-12-07)

- Fix Windows worktree registration matching (`WORKTREE_NOT_REGISTERED`) by canonicalizing `git worktree list` paths in the gateway and stripping the Windows `\\?\` verbatim prefix before handing paths to Git in `worktree_sync` and `directory_migration`. The `v2.27.3`, `v2.27.4`, and `v2.27.5` tags were created while resolving full release gate regressions and did not publish.
- Ship the on-demand plain-language turn progress explainer ("说人话") via `POST /api/sessions/:id/explain-progress`, with a draggable, collapsible floating overlay in both Web chat and the Flutter app and deterministic fallback when no Aux helper model is configured.
- Classify `app/test/turn_progress_card_test.dart` in `tests/test-tiers.json`, clean up `rustfmt`/`clippy` across the turn-progress, chat gateway, and workspace permit modules, and restore full release gates after the one-time `v2.27.2` hotfix.
- Upgrade the Android and iOS app version to **2.50.14 (build 218)**.

## v2.27.5 - Plain-language turn progress explainer and cross-platform release gate (2026-12-07)

- Fix a Windows-only `unused_variables` clippy error in `workspace_permit.rs` tests so the full Linux/macOS/Windows `rust-kernels` release gate passes. The `v2.27.3` and `v2.27.4` tags were created but did not publish.
- Ship the on-demand plain-language turn progress explainer ("说人话") via `POST /api/sessions/:id/explain-progress`, with a draggable, collapsible floating overlay in both Web chat and the Flutter app and deterministic fallback when no Aux helper model is configured.
- Classify `app/test/turn_progress_card_test.dart` in `tests/test-tiers.json`, clean up `rustfmt`/`clippy` across the turn-progress and chat gateway modules, and restore full release gates after the one-time `v2.27.2` hotfix.
- Upgrade the Android and iOS app version to **2.50.13 (build 217)**.

## v2.27.4 - Plain-language turn progress explainer and Rust lint cleanup (2026-12-07)

- Fix `rustfmt` formatting across the turn-progress / chat gateway modules and resolve a `clippy::collapsible-match` warning in `live_trace.rs` so the full cross-platform `rust-kernels` release gate passes. The `v2.27.3` tag was created but its release did not publish.
- Ship the on-demand plain-language turn progress explainer ("说人话") via `POST /api/sessions/:id/explain-progress`, with a draggable, collapsible floating overlay in both Web chat and the Flutter app and deterministic fallback when no Aux helper model is configured.
- Classify `app/test/turn_progress_card_test.dart` in `tests/test-tiers.json` and restore full release gates after the one-time `v2.27.2` hotfix.
- Upgrade the Android and iOS app version to **2.50.12 (build 216)**.

## v2.27.3 - Plain-language turn progress explainer and full release gate (2026-12-07)

- Add on-demand plain-language turn progress explanations ("说人话") via `POST /api/sessions/:id/explain-progress`, translating active or historical tool traces into concise summaries with automatic deterministic fallback when no Aux helper model is configured.
- Add a draggable, collapsible floating turn-explain overlay in both Web chat and the Flutter app, wired into live turn progress cards and historical tool details.
- Classify `app/test/turn_progress_card_test.dart` in `tests/test-tiers.json` and remove the one-time `v2.27.2` expedited gate overrides so standard release gates run on every tag.
- Upgrade the Android and iOS app version to **2.50.11 (build 215)**.

## v2.27.2 - Workspace admission hotfix (2026-12-07)

- Fix `workspace_admission_required` when an existing chat session starts after an upgrade to the Rust server. Rebuild missing workspace registrations and reconcile recorded workspace state.
- Include the improved chat doctor workspace diagnostics, the workspace admission repair script, and clearer errors when a task or session cannot be moved.
- Fix a cross-platform Rust lint failure in the remote-screen host so the release can be built for Linux, Windows, and macOS. The `v2.27.1` tag was created but its release did not publish.
- Show live turn progress in Web and Flutter chat.
- Android and iOS use **2.50.10 (build 214)**.
- This expedited release skips the standard release test suites.

## v2.27.1 - Workspace admission recovery for upgraded sessions (2026-12-07)

- Fix `workspace_admission_required` after upgrading to the Rust server. Existing chat sessions recover missing workspace registrations and reconcile recorded workspace state before a turn starts.
- Improve workspace diagnostics in the chat doctor and include `scripts/repair-workspace-admission.py` for administrators repairing existing installations.
- Clarify task and session relocation errors when the source workspace has uncommitted changes or commits that need to be merged.
- Upgrade the Android and iOS app version to **2.50.9 (build 213)**.

## v2.27.0 - Air workbenches, native browser tooling, and runtime reliability (2026-12-07)

- Add desktop workbench layouts for the Air console and workspace home, including a resizable task list that adjusts page size to the available space and keeps the current rows visible while loading.
- Ship the Rust `mbrowser` in the gateway across macOS, Windows, and Linux. Local Chrome control is available on macOS and Linux. Windows supports commands such as environment discovery and read-only access through the isolation plugin API.
- Expand native account and CLI management with CodeBuddy account selection, Claude Code compatibility and version alignment, and better handling of official accounts in Claude and Codex subagent defaults.
- Improve task and session recovery, including active-run reconciliation and task status reporting. Extend the Rust implementations of message search, session bundle import and export, memory maintenance, skill sync, scheduled triggers, and push delivery.
- Recover abandoned workspace writer leases left after an upgrade once their owner processes have exited. Resume older Codex threads using the provider recorded in their rollout, and use the current unattended setting when claiming scheduled tasks.
- Restore worktree listing on Git versions older than 2.36 by using the porcelain output supported by those versions.
- Improve desktop and standalone startup and restart, including the handling of pinned ports, and clarify the macOS unlock setup message on Web and mobile.
- Upgrade Android and iOS to **2.50.8 (build 212)** with updated CLI controls, run settings, and task error labels.

## v2.26.12 - Native voice and host services without Node, iOS OTA install fix (2026-12-06)

- Fix the iOS over-the-air install: the Rust gateway dropped the real bundle identifier (`com.multicc.multiccApp`) because its check only accepted lowercase letters, so the install page answered `installable: false` and the manifest was a 404. The check is case-insensitive again, as the retired implementation was (`9493df72f`).
- Voice runs without a Node child: the gateway service, the ASR and Qwen installers, the supervisor and the voice proxy are native, with `voice_no_node` coverage (`c64fb3a91`).
- More host services are native: CLI tools, host operations, the iOS UDID flow, maintenance, plugins, provider relay, quota, session zip bundles, skill sync, the advanced task shell, tunnel settings, LAN discovery, text-to-speech and router tools (`fd52eb7cf`).
- Voice dictation is reworked across the Rust voice service, the browser voice stream and the app: local ASR handling, the voice composer and the WebSocket ticket service (`b43aa1600`, `83f768a59`).
- Upgrade the Flutter mobile app to **2.50.7 (build 211)** with the voice dictation and composer changes; the official APK and the iOS OTA build follow this release.

## v2.26.11 - Windows launcher fix, v2.26.10 reissued (2026-12-05)

- v2.26.10 was tagged but never published: its desktop release pipeline hung in the Windows one-click installer smoke. The cause was in the launcher, not the installer: on Windows a detached `multicc start` supervisor inherited the caller's output pipe, so a shell that redirected the launcher's output (`multicc.cmd start | Out-Null`, `> install.log`) waited for the pipe to close for as long as the service ran. The launcher now clears the inherit flag on its standard handles before it spawns the supervisor.
- The release smoke for the Windows installer starts the installer with its output written to a file, is bounded by a step timeout, and dumps the installer transcript, the launcher processes and `standalone.log` when it fails.
- Everything below under v2.26.10 ships in this release; the Android and iOS apps stay at **2.50.6 (build 210)**.
- iOS over-the-air install works again without Node: `/ios-ota/manifest.plist` and `/api/ios-ota-info` are answered by the Rust gateway from the published IPA sidecar.

## v2.26.10 - Pure-Rust no-node milestone, AI smart routing, and Air 4096 task cap (2026-12-05)

- Land the no-node milestone: the Node backend is retired end to end — `server.js`, the legacy Pi adapter, the `native/addon` crate, and obsolete Node backend tests are gone (`cdd2bbcb9`, `2a06dc1c9`), with terminal/PTY/relay/packaging wiring completed in pure Rust and the desktop/standalone suites plus the runtime-write inventory migrated with it (`9c7d5f0e9`).
- Smart routing: the AI can now pick the model and effort itself, with an exclusion mode and filtering of borrowed CLIs (`4a0066189`), plus prefer-subtasks gets a plain-language hint (`99f30a383`).
- Native chat hardening: all registered chat CLIs run in pure-Rust native chat and task-shell (`a9a4d0c67`), Claude/Codex subagent provider routing is restored (`2ec826340`), Claude native chat stays resident across turns while unfinished background work is held (`f6e2bd07f`), codex-session FIFO recovers after restart (`008d3b04f`), and mixed-CLI auto pools, session PATCH cli validation, and codex provider dispatch are fixed.
- Air: the active task cap rises from 1024 to 4096 with auto-archive of tasks inactive for 30 days and capacity auto-eviction plus ghost reclamation (`c580a02c6`, `3bd64eb51`).
- Performance: eliminate 8.9MB records churn, an O(N^2) JSON object parse, and serial git probes (`8a6dc6791`).
- Upgrade the Flutter mobile app to **2.50.6 (build 210)** with the agy account sync fix and the raised Air task cap wording; the official APK and the iOS OTA build follow this release.
- Later fixes that landed on `main` during this release: native chat keeps the Claude settings override, in-turn failover and FIFO live broadcast (`d80d6108a`), converges Codex on a single App Server lane and repairs the CLI gate (`2245d96bd`), carries the auto pool model to native vendor CLI lanes (`c9d1e6865`), and cron reports the pinned task's real outcome instead of draining parked rows (`dab75e205`).
- Release gates follow the no-node milestone: 38 gateway integration cases that pinned the retired `--node` host contract are ignored pending a native-mode rewrite, the CPU emulator pin is refreshed, and the Linux no-AVX check runs the Rust companions only.
- Known issues on Windows: without a Node child and without a local access token the fail-closed refusal takes about 3 seconds, a forced directory delete can answer 500 `session operation failed`, and the orphan worktree scanner does not remove an eligible checkout; the four cases covering them are ignored on Windows until the gateway fixes land.

## v2.26.9 - Batches 50-54 Rust host migration and Air provider wording (2026-12-03)

- Complete Batches 50 through 54 of the Rust runtime migration, retiring further Node.js host modules behind the native host bridge ports: Aux, memory and task board ports (`514a7a9f1`), task, history and host wiring ports (`1e9eee256`), post-turn, question and session work ports (`e17721219`), host metrics, background task and Air ports (`5dc77ac6d`), and chat, scheduling and monitor ports (`9b75ded08`).
- Air provider screen: the Aux route is now labelled as the AI Assistant model in English and Chinese, with the unbound hint pointing at the AI Assistant settings instead of the retired Aux settings (`a04fb77e1`).
- Upgrade the Flutter mobile app to **2.50.5 (build 209)**; the official APK and the iOS OTA build follow this release.

## v2.26.8 - Chat history storage hardening and Batches 44-49 Rust host migration (2026-12-03)

- Harden chat history storage (`feat(chat-history)`): large fields move into content-addressed blobs with a per-record byte cap, message reads reuse the SQLite offset index, the index database is created `0600`, and a startup maintenance pass plus an hourly job garbage-collect zero-reference blobs, age idle sessions after 24 hours, and trim `aux_runs` by TTL without rewriting unchanged rows.
- Fix chat history edge cases: task context snapshots expand blobs on read (`fix(chat-history)`), the aux ring compressor writes a single newline and trims to UI fields, and the history body budget and pagination read amplification are corrected (`5e476663`).
- Complete Batches 44 through 49 of the Rust runtime migration, retiring further Node.js host modules behind the native host bridge ports: records, memory and probe hosts (`84a07090d`), host assembly and provider adapters (`8c72a618e`), session and provider host assembly (`75211993f`), and the classify and workspace host ports (`8df08e0f4`).
- Build tooling: `scripts/build-rust-kernels.js` and the Rust source cache gain a shared kernel build path used by the `Makefile` and `package.json` scripts.
- The Android and iOS apps stay at **2.50.4 (build 208)**; no `app/` changes ship in this release, so no mobile OTA is published.

## v2.26.7 - Batches 37-39 Rust host bridge migration (2026-12-02)

- Complete Batches 37, 38, and 39 of the Rust runtime migration, retiring thirty more Node.js backend modules behind the native host bridge ports (about 4,100 JS lines removed, zero net JS growth in `binding.js`).
  - Batch 37: host bridge ports and CLI bridges moved to Rust (`native/addon/src/host_bridge_ports/`, `multicc-core` zcode app server, and the `multicc-gateway` `claude-sdk-bridge` / `zcode-bridge` / `zcode-terminal` subcommands) covering the iOS UDID ports, release history ports, Telegram client adapter, TUI chat ports, management/runtime ports, turn-engine ports, and the ZCode and Claude Agent SDK bridges.
  - Batch 38: platform, quota, and eight utility ports moved to Rust (workspace inventory, classify history backtest, macOS agent build, host battery, iOS OTA, git queue, HTTP error presenter, upload middleware).
  - Batch 39: the ten remaining legacy JS leaf facades (chat error persistence, missing-resume recovery, macOS unlock password and probe, FCM transport, Ark quota routes, runtime homes janitor, task routing delivery view and facts, workspace orphan scan) now call the Rust host bridge ports.
- Later batches that landed on `main` during this release (Batches 40-43: directory and terminal host flows, task run context, session lifecycle cascade) retire the remaining `src/paths`, `src/classify/vocab`, and `src/workspace/air-routes` JS shells; their frozen oracles now read `src/native/binding` or ship a frozen shim.
- Release governance moves to `521` core entries / `492` runner commands; the Android and iOS apps move to **2.50.4 (build 208)** with the Air employees screen update and refreshed en/zh strings.

## v2.26.6 - Batches 33-35 Rust runtime migration, restart cache fallback, AGY quota fix, and remote-screen input refit (2026-12-02)

- Complete Batches 33, 34, and 35 of Rust runtime migration (`multicc-addon` / `multicc-core`), moving sixty backend modules behind the native bindings with frozen-implementation differential suites:
  - Batch 33: admission progress, auto-route notes, Codex rollout host, delivery evidence, host write routes, OpenCode context host, SQLite compat driver, workspace registry, writer escalation, and the auto-provider host catalog/turn modules.
  - Batch 34: CLI switch host, CLI tools host, detached client, doctor LLM loop, doctor tools, iOS UDID lookup, native session guard host, provider reassign, voice proxy host, and force-detach support.
  - Batch 35: auto-provider routing host, chat file work, Claude SDK stream, CLI upstream host, Codex app stream and official OAuth, egress fetch host, environment doctor, handoff env, lifecycle support, price table, quota sources (Chrome, Codex, managed browser, relay, and the Claude/Kimi/OpenCode/Qoder/Zen vendor pages), server processes, server restart host, session admin/git/query hosts, share routes host, stream router, task goal, task orchestration (actions, context, decisions, independent continue, operations, runtime, separation), turn hook installer, turn ledger owner, unattended adapter, update runner host, and Windows standalone update host.
  - Re-audit five new hermetic differential suites into the core release manifest (`513` core entries, `484` runner commands).

- Fix graceful restart failing when the Rust source cache directory has been pruned (`fix(restart)`): fall back to a rebuild instead of aborting.

- Fix AGY quota lookups missing the session account: pass the session `accountId` when fetching AGY quota (`fix(agy)`).

- Upgrade the Flutter mobile app to **2.50.3 (build 207)** (cleanly upgrading over `v2.26.5`'s `2.50.2+206`) with a remote-screen input refit: a dedicated remote IME controller and pointer queue, a revised remote key sheet and gesture handling, Air task-detail and quota service updates, and refreshed en/zh strings (`app/lib/services/remote_ime_controller.dart`, `app/lib/services/remote_pointer_queue.dart`, `app/lib/widgets/remote_key_sheet.dart`, `app/lib/screens/remote_screen_screen.dart`), plus regression tests for the IME controller, pointer queue, and remote-screen gestures/shell.

- Add an iOS simulator build path (`scripts/build-ios-simulator.sh`, `.github/workflows/ios-simulator.yml`) for producing simulator-running app builds in CI.

## v2.26.5 - Flutter remote-screen touch/mouse refit and Batch 32 Rust runtime migration (2026-12-01)

- Upgrade the Flutter mobile app to **2.50.2 (build 206)** (cleanly upgrading over `v2.26.4`'s `2.50.1+205`) with a redesigned remote-screen touch and mouse interaction model:
  - Centralize gesture arbitration in `RemoteTouchController` (`app/lib/services/remote_touch_controller.dart`, `app/lib/screens/remote_screen_screen.dart`): single-finger pan moves the viewport locally, tap/double-tap clicks remotely, 400ms long-press enables drag-selection with haptic feedback and frame-clock edge scrolling, and two-finger parallel scroll / pinch zoom stay cleanly separated from letterbox areas.
  - Add a persistent Touch/Mouse mode switcher with full-screen mouse mode, dedicated left/right mouse buttons, explicit drag lock, independent scroll wheel (`app/lib/widgets/remote_control_pod.dart`, `app/lib/widgets/remote_mouse_buttons.dart`), optional floating virtual mouse, and ordered clipboard copy/fetch flows backed by expanded gesture/controller tests.

- Complete Batch 32 of Rust runtime migration (`multicc-addon`), migrating `cdpd`, developer tools, host power routes, macOS privacy routes, message corpus, ops terminal, providers host routes, search index/slice, and subagent defaults host into Rust, with three new hermetic differential suites re-audited into the core release manifest (`508` core entries, `479` runner commands).

## v2.26.4 - Air multi-computer rail, unified worktree sync, cross-tab notification dismissal, and Batches 30–31 Rust migration (2026-12-01)

- Redesign the Web Air multi-computer navigation experience (`public/air-machines.js`, `public/air-machines.css`, `public/machine-scope.js`, `public/air.html`):
  - Replace the previous machine switcher with a slim left-hand computer rail and full remote sidebar shell switching, keeping local and remote scopes cleanly isolated across navigation and Air views.

- Unify worktree synchronization and task archival across Web and Flutter:
  - Consolidate the "Align to latest" worktree sync entry point (`public/chat-worktree-status.js`, `public/chat-worktree-sync.js`, `app/lib/services/worktree_sync.dart`, `app/lib/widgets/worktree_status.dart`) and move legacy task archival into the global console.
  - Upgrade the Flutter mobile app to **2.50.1 (build 205)** (cleanly upgrading over `v2.26.3`'s `2.50.0+204`) with updated worktree sync flows, chat header/status widgets, i18n strings, and regression tests (`app/test/worktree_conflict_test.dart`, `app/test/chat_header_title_test.dart`).

- Synchronize bottom-right Air task notification dismissal across browser tabs using local event watermarks (`public/air-task-notify.js`, `public/air-notify-deck.js`).

- Complete Batches 30 and 31 of Rust runtime migration (`multicc-core` and `multicc-addon`), migrating account refresh, detached jobs, doctor service, official CLI login, session sharing, task graph context/routes, task lifecycle, task routes host, task shell owner, held-turn injection, hibernation composition, host-ops host, migration page worker, Qwen audio installer/supervisor, resident pool runtime, SDK bridges, voice routes, and workspace admission into Rust, along with runtime inventory reconciliation (`docs/backend-runtime-inventory.md`) and native crate formatting.

## v2.26.3 - Cross-platform agy multi-account isolation, agy skill sync, Claude Agent SDK 0.3.332, and Batches 28–29 Rust consolidation (2026-12-01)

- Deliver cross-platform `agy` multi-account isolation and skill synchronization:
  - Isolate `agy` multi-account sessions across Rust, Web, and Flutter while streamlining sign-in and share panels, cleaning redundant `agy` i18n keys, and removing the stale `agyLoginEnvironment` native module probe check.
  - Extend skill synchronization to cover `agy` and automatically symlink host skills into isolated account homes.

- Upgrade the Flutter mobile app to **2.50.0 (build 204)** (cleanly upgrading over `v2.26.1`/`v2.26.2`'s `2.49.1+203`):
  - Add `agy` multi-account isolation and streamlined sign-in/share dialogs (`agy_accounts_service.dart`, `agy_signin_dialog.dart`, `provider_screen.dart`, `import_share_code_sheet.dart`).
  - Restore the chat message-clearing action outside developer mode and keep it synchronized across multi-computer mode (`chat_screen.dart`, `chat_header.dart`, `settings_service.dart`).

- Align `@anthropic-ai/claude-agent-sdk` and the native Rust `claude_lane` protocol kernel (`native/core/src/claude_lane.rs`, `docs/claude-lane-protocol.md`) to **0.3.332**.

- Complete Batches 28 and 29 of Rust runtime consolidation (`multicc-core`, `multicc-addon`, and `multicc-gateway`), migrating sharing, dispatch, workspace, session runtime, WebSocket, directory, chat streaming, and wait-injection modules into Rust alongside post-integration regression fixes and formatting alignment.

## v2.26.2 - Isolated browser extension re-attachment, egress plugin HOME forwarding, and Batch 27 Rust host consolidation (2026-11-30)

- Improve isolated browser identity and egress proxy handling:
  - Automatically re-attach configured local extensions (`extraExtensions`) when launching isolated browser identities in `chrome-proxy-launcher`.
  - Forward the real user `$HOME` via `MULTICC_EGRESS_PLUGIN_HOME` to egress-plugin subprocesses when resolving egress proxies for isolated `agy` accounts while keeping `agy` itself isolated, and treat explicit `null` egress bindings from the UI as clearing the binding (`native/core/src/egress_plugin.rs`, `native/gateway/src/egress_runtime.rs`, `native/addon/src/cli_environment/accounts.rs`).

- Complete Batch 27 backend host module migration into Rust (`multicc-core` and `multicc-addon`):
  - Migrate orchestration host routes, session bundle export/restore, session lifecycle, session profile, auth runtime, chat history host, server restart route, skills, token usage, and update route directly into Rust, backed by hermetic batch-27 differential suites and gateway fixture readiness / fresh native module detection fixes (`scripts/build-rust-kernels.js`, `scripts/rust-source-cache.js`).

- Re-audit the core release manifest (`503` core entries, `474` runner commands) to include the three new hermetic batch-27 session differential suites (`test-session-bundle-native-differential.js`, `test-session-lifecycle-native-differential.js`, `test-session-profile-native-differential.js`) and format native Rust crates.

## v2.26.1 - Reliable detached completion notices, Web/Flutter scroll fixes, non-blocking SakuraFrp checks, and final Rust host consolidation (2026-11-30)

- Improve detached job completion and cross-machine orchestration reliability:
  - Detached jobs return completion notices to the session registered at launch; once the caller handles the result and acknowledges its version, MultiCC withdraws the pending notice while retaining unacknowledged notices to resume the session.
  - Retain gateway capability for live SSE receipt push and filter already-acknowledged pending receipts, preserve `remoteMaster` in task-shell dispatch with slimmer router MCP tool schemas, and ensure `session_work` state exists before claiming outbox items.

- Upgrade the Flutter mobile app to **2.49.1 (build 203)** (cleanly upgrading over `v2.26.0`'s `2.49.0+202`):
  - Fix initial open and session-restore chat scroll positioning across Web (`chat-scroll-controller.js`, `chat-composer-collapse.js`, `chat.js`) and Flutter (`chat_screen.dart`, `chat_composer_fold.dart`), backed by new scroll regression tests.

- Avoid synchronous main-thread macOS TCC blocking when reading SakuraFrp container logs and configuration (`native/core/src/sakura_launcher.rs`, `native/addon/src/tunnel/`).

- Complete sweeping backend host consolidation batches into Rust (`multicc-core` and `multicc-addon`), migrating task-shell orchestration and code watchers, event and push notification runtimes, triggers/watchdogs/liveness monitors, provider routing/CLI switching/session probes, host lifecycle/router tools/hibernation/memo runtime, APK distribution/search/skill sync, official accounts/quota/balance/skill converter, and session creation/login/orchestration/turn-engine host modules while retiring legacy Node host entry points.

- Fix `tests/helpers/frozen-file-batch9/aux-runs.js` to load the frozen batch-21 `auxLog` module after `src/classify/aux-run-log.js` migrated into Rust, restoring the `npm run test:contracts` CI gate.

## v2.26.0 - Cross-machine dispatch, resident agy sessions, paginated Air transcripts, Flutter multi-computer spaces, and broad Rust runtime consolidation (2026-11-29)

- Add cross-machine task orchestration (`dispatch_master`, `route_task`, `dispatch_slave`) with direct SSE receipt push, hardened gateway authentication and public-origin resolution for cross-host wait callbacks, and Step-1 local SSH / macOS Remote Login setup guidance in the tunnel wizard.

- Upgrade the Flutter mobile app to **2.49.0 (build 202)** (cleanly upgrading over both `v2.25.0`'s `2.47.0+200` and `2.48.0+201` OTA builds):
  - Introduce independent multi-computer desktop spaces (`computer_spaces_shell.dart`, `spaces_overview.dart`, `computer_pairing_dialog.dart`) with zoom switching, wide-screen bottom navigation and authorization entry, and fix input-bar bottom clipping and nested Navigator dialog dismissal.
  - Add pre-send attachment preview with image cropping/annotation and tappable user-message media previews, plus multi-account and remote shared account switching for `agy`.

- Speed up Air and chat transcript handling while eliminating scheduling deadlocks:
  - Paginate task transcript reads directly in the Rust gateway (`message_page`) with bounded long-history responses, accelerate Air home snapshots, and add batch archiving for completed old tasks.
  - Reuse resident `agy` processes per session (`agy_resident`), unify local `agy`/`claude`/`codex` executable resolution (`cli_bin.rs`), retry rejected `agy` reasoning effort tiers against live per-account catalogs, release scheduling slots cleanly on passive `task.interrupted` notifications to avoid `active_task_mismatch` deadlocks, and isolate WeChat bridge polling generations.

- Complete major backend consolidation batches into Rust (`multicc-core`, `multicc-addon`, and `multicc-gateway`):
  - Migrate recurring cron scheduling and calendar views, Slack/Telegram/Discord/Feishu/WeChat bridge runtimes, voice ASR/TTS/ACP bridges, Air sync and task read models, chat finalization and lifecycle hosts, wait/operation services, tunnel probes, plugin catalog/installer hosts, secrets vault, auxiliary HTTP, Git push, and Codex usage directly into Rust, retiring legacy Node compatibility entry points.

- Add a manual `workflow_dispatch` Android OTA APK workflow (`.github/workflows/android-ota-apk.yml`) reusing the official `android-release` signing environment, and keep release gates green by restoring `d6430f13` shared host export order in `chat_host`, preserving planned task binding on `task-detail-scope`, lazily loading `providerAttemptRuntime` in `src/task-context-host.js`, recognizing Rust route entries in `scripts/check-node-surface-ledger.js`, handling empty cron stores in `tests/test-session-persistence-api.js`, formatting native crates, and re-auditing the core release manifest (`497` entries).

## v2.25.0 - Unified SSH tunnel endpoints, Flutter share-code import, Air UI refinements, and deep Rust runtime consolidation (2026-11-27)

- Add unified SSH port 22 endpoint configuration and guided tunnel setup across Rust (`native/core/src/ssh_tunnel.rs`, `native/gateway/src/app/ssh_tunnel.rs`), Air (`public/air-tunnel.js`), and the Flutter mobile app (`tunnel_settings_screen.dart`), plus Flutter share-code parsing and import (`share_code.dart`, `import_share_code_sheet.dart`, `manage_service.dart`, `provider_screen.dart`) with unit test coverage (`share_code_test.dart`).

- Improve the Air web UI and provider visibility:
  - Add on-demand provider reset-card lookup in the Rust gateway (`provider_reset_cards.rs`) and Air provider panel (`air-provider.js`), displaying available reset-card counts, expiry dates, and last-checked timestamps.
  - Add sidebar pin / auto-hide controls and edge trigger button in Air (`air.html`, `air-sidebar.js`, `air-navigation.css`).

- Streamline standalone installation, upgrades, and startup recovery:
  - Unify standalone updates across Web UI and CLI (including dedicated Windows standalone updater `windows-standalone-update.js` / `windows-standalone-update.ps1`), keeping user data untouched while fetching and verifying the selected release archive.
  - Reconcile interrupted session hibernation/thawing states cleanly on startup (`session_hibernation_reclaimer.rs`, `src/session/hibernation.js`), surface workspace recovery status during desktop supervisor and `install.sh` readiness probes, and avoid echoing raw `ACCESS_TOKEN` to non-TTY stdout in `install.sh`.

- Continue sweeping backend consolidation from Node.js into Rust (`multicc-core`, `multicc-addon`, and `multicc-gateway`):
  - Migrate macOS power management (retiring the legacy plugin), host battery probing & caching, macOS Agent build/digest inspection, delivery-card evidence selection & sync projection, portable Git & Git queue entrypoints, session recovery & startup tmux restoration, shared paths, dispatch busy checks, unattended supervisor policies, Monitor control protocol, bounded task-history snapshots & CLI checkpoints, chat turn engine & history hooks, Responses history normalization, Claude/Codex usage ledgers & token estimation, auto-provider policy/pricing facades, Commander startup migration, and 20+ leaf domain modules directly into Rust.

- Update the Flutter mobile app to **2.47.0 (build 200)** with unified SSH tunnel setup, share-code import, and updated i18n copy so Android APK upgrades cleanly replace `2.46.0+199`.

## v2.24.0 - Revocable SSH account sharing for agy, broad Rust backend consolidation, and hardened CI release pipelines (2026-11-25)

- Share `agy` accounts over SSH with revocable one-time ed25519 keys (`mcssh1.` share codes). Generating an SSH share mints a dedicated key pair, installs the public key into `~/.ssh/authorized_keys` behind `restrict` with a `multicc-relay:<shareId>` tag, and passes the private key to the borrower (stored locally at `~/.multicc/ssh-keys/agy-<id>.key` with `0600` permissions while keeping only the path in metadata). Revoking a share or deleting the account removes that exact tagged key line. The web share dialog adds explicit security warnings, a preflight check panel (`sshd` listener, `authorized_keys` writability, active loans with per-row revocation), and tunnel guidance when no public SSH endpoint is configured.

- Continue migrating backend domain logic from Node.js into Rust (`multicc-core`, `multicc-addon`, and `multicc-gateway`):
  - **Chat, turns, and CLI runtime**: move chat replay, reconnect history trimming/reference backfill, managed chat context & selection conversion, host prompt assembly, turn finalization & delivery receipts, post-turn routing, adapter completion evidence, CLI launch/relay arguments (including Gemini, Grok, Codex terminal session ID lookup, and CLI switching), resident process reclaim guards, model-timeout recovery & stop dispatch, and artifact reference detection into Rust.
  - **Providers and OpenCode**: migrate OpenCode native provider catalog, model context-limit lookup, and context rollover handoff records to Rust; refine Claude model catalog, provider attempt lifecycle/event policies, and public session text redaction.
  - **Tasks, Air board, events, and notifications**: move Air storage notices, task pinning, manual todo/ignore pruning, task short-code registry & tags, task ownership mode & state seeding, board plan write-back/HTTP error mapping/search ordering, task-repository migration progress, monitor notification admission, event rules/state transitions, quota display & subscription filtering, push title/legacy classification mapping, and Aux verdict freshness into Rust.
  - **Voice**: move voice readiness, transcription entry rules, announcement text cleanup, hotword alignment/filtering/alias veto, and voice-history vocabulary ranking & duplicate template filtering into Rust.

- Harden CI and release pipelines against runaway hangs and duplicate Cargo rebuilds: add explicit job and step `timeout-minutes` in `rust-kernels.yml` and `desktop-release.yml`, enable `Swatinem/rust-cache@v2` and align `CARGO_TARGET_DIR` to `native/target` across `rust-kernels`, `core-tests`, `ci`, and `desktop-release`, split `desktop-release` macOS builds into parallel `macos-arm64` and `macos-x64` jobs, make `release.yml` `publish-apk` fail fast when `desktop-release` ends without succeeding, bound `remote_child::shutdown_waits_for_exit_cleanup_before_returning` with a 15-second timeout guard, and isolate repository artifact tests from external Git environments.

## v2.23.0 - Relay share modes, unified CLI effort catalog, and Rust large-context retrieval (2026-11-25)

- Embed the relay share mode directly inside `mcrelay1.` share codes (`v:3`). Sharers now choose between `proxy` (reverse-proxy API relay) and `cli` (remote CLI execution with local tool/file operations; `agy` shares are always `cli`), so importers receive the relay base URL, provider-scoped credential, share mode, and live model catalog automatically while remaining backwards-compatible with `v:1`/`v:2` codes. Official account and provider relay management in Rust (`provider_registry.rs`, `relay_shares.rs`, `agy_catalog.rs`), Web, and Flutter (`agy_models_service.dart`, `live_model_catalog.dart`) also refresh and surface live model catalogs consistently.

- Introduce a unified per-CLI and per-model reasoning effort catalog (`cli_efforts.json` schema v2, `effort_catalog.rs`, `effort_catalog_update.rs`) with background catalog refresh across Claude, Codex / `codex-exp`, OpenCode, Pi, `agy`, Qoder, and CodeBuddy, plus session-level `claudeWorkflow` (Claude dynamic workflows) and `preferSubtasks` controls across Rust (`session_records`, `session_pending_configuration`, `message_composer`, `ws_chat_native`, `ws_claude_relay`), Web (`run-config-controls.js`, Air), and Flutter (`run_config_sheet.dart`, `create_session_dialog.dart`, `air_task_config.dart`, `run_chip.dart`). Source-mode native addon verification (`scripts/rust-source-cache.js`) now validates the expanded pending configuration field set.

- Move host prompt assembly and large-context memory retrieval into Rust (`native/core/src/host_prompts.rs`, `native/core/src/memory_retrieval.rs`). Cold-start managed context on large memory stores now avoids mid-body rule false-positive pins and `_auto.md` preference floods, preserves genuine project rules and current-task memory within a tighter token budget, recalls omitted facts and 1-hop wikilink neighbors on demand, and keeps history snapshots and CLI-switch handoffs bounded and verifiable. A hermetic, sanitized large-context regression suite (`tests/test-large-context-prefix.js`) joins the deterministic core release tier.

- Update the Flutter mobile app to **2.46.0 (build 199)** with live model catalog queries, unified reasoning effort selection, Claude dynamic workflow and prefer-subtasks toggles, and updated i18n copy so Android APK upgrades cleanly replace `2.45.0+198`.

- Keep release and governance gates green: guard optional `codexReasoningConfigArg` / `codexReasoningLevel` callbacks in `src/cli-adapters/index.js` (fixing `tests/test-windows-env.js` on Node 22/24), register the disposable `cliEffortCatalogFile` cache path in `governance/runtime-write-inventory.json`, record `tests/test-large-context-prefix.js` in the reviewed core manifest audit (`489` core entries), and format all native Rust crates.

## v2.22.3 - Standalone Rust production gateway, unified WSS CLI relay, and hardened source upgrades (2026-11-24)

- Ship a standalone Rust production gateway and node-free runtime. `multicc-gateway serve` now owns the production entry point (including `--no-node` mode and a node-free container image), moving cron scheduling, script and fan-out execution, the task calendar and run history, Aux job execution and goal/transport routes, notification preferences, provider catalog snapshots and statistics, secrets vault metadata, standalone update status, and voice runtime routes into Rust, verified against clean-install and real package layouts.

- Share local CLI accounts (`agy`, `claude`, and `codex`) over unified WSS relay share codes (`mcr1.`) without SSH or local CLI installation. Building on the reverse host-exec WebSocket bridge, MultiCC now provides a shared WSS CLI relay (`ws_agy_relay`, `ws_claude_relay`, `ws_codex_relay`), reverse `multicc_router` and client MCP stdio/HTTP tunneling (`cli_relay_mcp_tunnel`), attachment transfer (`cli_relay_attachments`), client skills sync (`cli_relay_skills`), and `host_edit_file` local editing: the borrower runs commands, tools, and file operations locally while querying live quota and model catalogs transparently through the host's account (including its bound `chrome-proxy-launcher` egress) without receiving host credentials, with full Air and Flutter provider UI support.

- Harden source-mode `./multicc update` and `./multicc restart` against stale processes. After fetching a new revision, `./multicc update` now re-execs the updated manager script, records a one-shot `.restart-generation` token, waits for all previous gateway PIDs to exit before launching or reloading `launchd`, and verifies `/readyz` against both old-PID exit and the new `X-Multicc-Restart-Generation` header so upgrades can never report success while the old process is still serving.

- Normalize nested Claude `cliStates` IDs and prune dormant Claude transcripts in Rust (`multicc_core::transcript_prune`), keeping multi-slot Claude contexts bounded cleanly and updating task code-revision tracking in Rust (`code_revision.rs`).

- Run anti-gravity (agy) accounts on a remote VPS. An account can now live on another machine: the gateway keeps a host-exec bridge to it, installs and manages Mutagen on the machine for file sync, and starts the agy CLI there while the chat, tools and files stay on this host. Accounts can also be added with a browser OAuth login, so several Google identities can sit side by side. The account list in Air and the control center shows where each account runs and lets you add, log in and pin one.

- Bind an egress to every agy account. A local or remote agy account can be tied to a chrome-proxy-launcher egress, so its traffic leaves through the line you chose instead of the machine default. The binding is stored with the account, applied when the CLI is spawned, and shown next to the account.

- Add an edit action to each row of the secrets panel. Edit prefills the name and description, leaves the value empty so a stored secret is never read back into the page, and explains that saving overwrites the same name.

- Fold live transcript events in the app. Streamed transcript updates are now merged into one folded view with a unit test, and agy usage is shown with the other CLI families. The app version moves to 2.45.0 (build 198) so it can replace the previous stable build.

- Move more of the task board to Rust. Task dependency checks, related-task grouping, display attribution for board responses and shell details, the queue event decision chain (run-state mapping, freeze and reconcile branches, completed-turn projection), the transcript projections (stable task id, canonical messages and body), and the legacy import projections now live in the native core behind differential checks against the frozen JavaScript implementations. Task dispatch, search tokenization and the terminal turn contracts moved too, and the turn-ledger modules they replaced were deleted.

- Clear stale Codex native session IDs when switching providers after rollout cleanup. Changing a Codex session's provider after its native rollout file was swept now drops the stale `cliSessionId` inside the session patch transaction instead of failing with `500 internal_error`, while surfacing genuine multi-rollout conflicts as `409`. Tail-append chat history writes also preserve concurrent appends cleanly.

- Keep the release gates honest. Build the workspace Node compatibility addon explicitly in the clean-install container image, keep desktop and standalone bundles defaulting to the bundled compatibility host (with `MULTICC_NO_NODE=1` opt-in) while pure-Rust deployments ship as `multicc-service-*` and the root image, wait for `/readyz` and use `durable_state` session envelopes in gateway WebSocket tests, gate Unix-only test locks cleanly on Windows, match `multicc-gateway` by argv in `./multicc status`, rewrite the agy adapter isolation test against `multicc_core::agy_stream`, align the `electron-builder` extraResources dependency fixture count with the single packaged direct dependency (`cli-provider-router`), give Windows runners startup margin in the Rust CPR cancel-race test, disable detached `cdpd` autostart in `scripts/standalone-smoke.js` so temporary smoke homes clean up cleanly on Windows, format all native crates, re-record the source line budget ratchet, and include the task-board auto suite in the exact core manifest.

## v2.21.3 - Native session runtime and multi-account routing (2026-11-23)

- Give each anti-gravity (agy) account its own HOME. agy keeps its whole login inside `$HOME/.gemini` and honours `HOME`, so an account is simply a separate home directory under `~/.multicc/official-accounts/agy/`, with `active.json` naming the pinned one. The layout and validation live in Rust (`agyAccountHome`, exposed as the `agyAccountHome` native binding), and Node reads the pinned home once, at spawn, instead of parsing the store itself. The account layout is the shared contract with the agy routes and the gateway, which read the same paths with no FFI in between. Account ids are checked as 16 hex characters, a missing or malformed account falls back to the real `HOME` instead of failing the launch, and login status reports only whether a usable credential is present, never the token.

- Move the remaining session runtime ports to Rust: session creation, runtime busy state, pending configuration, login-terminal cleanup, resume delivery, task-history retention, claude-exp history, the handoff-zip container, subagent and fork-configuration, and public-session access. Each port carries a frozen baseline and a differential check against the previous implementation, and the Node modules they replaced are retired rather than kept as fallbacks.

- Port the session hibernation reclaimer to the native runtime and retire its Node module, preserving the same reclaim decisions and keeping the differential check against the frozen copy.

- Move startup state bootstrap policies and physical path safety guards to Rust, so a path is validated by the same code whether it arrives over HTTP or from the host.

- Retire dead Node runtime modules that no longer had a caller: the legacy unmounted WeChat MCP bridge, the unused HTTP diagnostic result and asyncRoute adapters, the provider reference transport facade, the official fetch compatibility entry, and the startup service registry alongside the single chat turn registration it held. No replacement logic is introduced and no direct runtime dependency is dropped.

- Stop the app chat view from blocking scrolling while a message streams: auto-scroll no longer fights a manual drag, and the composer no longer expands over the history.

- Keep the app remote-screen RFB transport, its service layer and their tests consistent with the current server contract.

- Speed up the release test tier: the debug crypto and HTTP paths the suite exercises are cheaper, slow feature scripts are split so a single failure does not drag the rest, and the agy accounts boundary test is classified so the shared clippy gate stays green.

- Keep the Windows build honest as the native addon probe grew: the verification script now runs from a temporary file instead of an inline `-e` argument, because Windows caps a process command line at 32767 characters and the probe had outgrown it, which made a failed spawn look like a version mismatch. A failed probe now also reports whether it could not run or an assertion failed. Format the native workspace so the shared rustfmt gate passes.

## v2.21.1 — Compatibility, routing, and reliability (2026-11-21)

- Rework the app's screen-page interaction after review. The keyboard panel is no longer modal: the stage yields its height instead of being covered, so tapping a remote field while typing keeps working. Two fingers sliding together now scroll the remote on the stage itself, anchored on the midpoint between the fingers, which retires the scroll capsule and the stage scroll rail. The edge rail hides when a finger lands on the picture and returns after a pause instead of on a timer, its collapsed handle is a full-size touch target that also opens on an inward drag, and its seven items collapse to four with view, clipboard, host and status behind one sheet that opens from the bottom on phones. Control hand-over moves onto the pinned view-only status capsule, clipboard transfer keeps one primary paste action with set-without-paste on long press and a paste key beside the text field, and the magnifier scales relative to the current zoom and flips below the finger near the top edge. Clip remote clipboard reads by UTF-16 units in both the Rust route and the macOS agent, which the documented limit previously missed for astral characters, and localize two hard-coded strings.

- Rebuild the app's 🖥 screen page as a chrome-free canvas: the picture fills the page, a collapsible edge rail carries pointer, keyboard, host, view, clipboard and status actions, a draggable floating trackpad with a scroll capsule replaces the global trackpad mode, and the keyboard becomes an on-demand bottom sheet that keeps latched modifiers visible as a strip. Zooming with two fingers keeps single-finger direct input and adds a magnifier plus explicit fit/2×/3× controls for precise placement. Add one-shot clipboard transfer between the phone and the host: new `clipboard-read` / `clipboard-write` agent ops and `GET/POST /api/remote-screen/clipboard`, both restricted to the remote-screen session and only ever triggered by an explicit tap; older agents surface `clipboard-unavailable` instead of a raw op error. Rust owns the new routes and the macOS agent the pasteboard access; Node only forwards.

- Keep Air task filters and pagination consistent while metadata writes and index refreshes overlap. The existing Node host only coordinates the read barrier for the Rust-owned index; move that coordination into Rust when it owns the full snapshot and socket lifecycle. A delayed or failed refresh returns a bounded temporary error instead of an older snapshot.

- Refresh the shared Codex account's model catalog when a borrower explicitly refreshes a MultiCC relay, retaining the last account snapshot if discovery fails. Rust owns account cache and discovery policy; the existing Node host and HTTP adapters only carry the refresh request until those interfaces move to Rust. Both ends need this version for the refresh to propagate.

- 不再强制提交信息和发布说明使用英文；用户可以自行选择语言，并按需通过本地 Git hook 等方式设置检查。
- Let Auto Provider return to an earlier line once the quota window that exhausted it has reset. A line that is skipped produces no new quota readings, so a cached "5h window full" reading used to stay unmeasured after its reset time and the session kept riding its fallback line indefinitely. The policy now offers such a line back (`limit_window_reset_elapsed`) when no still-running window is at or above 90%, and a renewed rejection records a fresh cooldown, which bounds the retry. The change is read-only in the Rust Auto policy; quota collection and refresh triggers are unchanged.
- Pin the Linux x64 CPU baseline for Rust and bundled C/C++ dependencies, including SQLite, to prevent startup crashes on CPUs without AVX2. Keep Linux x64 builds on Ubuntu 24.04 so the loader and libc support both the CPU gate and the legacy comparison. Add CI execution checks on emulated CPUs without AVX/AVX2 and validate the final standalone archive before publication.
- Keep native turn-state host values alive while a runtime facade is reachable, preventing preparation failures during garbage collection. The Node change only adds a V8-visible ownership edge required by the current N-API bridge; state transitions remain in Rust, and the edge can move when the native binding exposes equivalent cycle-aware ownership.
- Wait for the native Claude send acknowledgement before finalizing an early result, preventing an aborted turn from leaving subsequent messages stuck in assessment. This Node change only orders existing SDK/N-API Promise callbacks; classification and scheduling policies remain unchanged. Move this bridge when the Rust host owns both send completion and turn finalization.
- Preserve Node-compatible filename ordering in Rust native-session scans, keeping bounded scans and same-name archive collisions consistent across filesystems.
- Keep Codex rollout archives beside Windows session directories supplied by the host. Preserve drive and UNC roots when finding the parent so a backslash-only path cannot redirect the archive into the working directory or fail with a cross-volume rename.
- Synchronize subscription disconnect fixtures with actual upstream receipt before closing clients, and reserve fixture listeners before starting their threads. Execute native-session Rust regressions explicitly in CI and retain bounded browser startup diagnostics without relaxing test assertions or deadlines.

- Exercise the experimental isolated orchestration owner across CI platforms, including concurrent updates, shared ownership, and owner failure. Reject a second experimental owner for the same database with a process-lifetime lease; production storage selection remains unchanged. Capture bounded queue and result metadata when isolated chat-events tool or suppressed-error completion times out without changing test deadlines.
- Add experimental, transaction-bound scans of bounded scheduler queue ordering, active and priority metadata, with ordered pagination and version-checked preparation; scheduling behavior and production store selection remain unchanged.
- Apply the orchestration database hard-link safety check on Windows as well as Unix.
- Ignore the local provider limit cache migration lock when checking repository changes.
- Open the newly created provider-limit cache with write access when flushing it, avoiding Windows access-denied failures.

- Hide the console window of background child processes on Windows. Node's `spawn`/`execFile` default to `windowsHide: false`, so each CLI launch, git invocation and version probe flashed a console window onto the desktop and stole no focus but remained visible; the host CLI spawn in `router-tool-host.js` is the path an ordinary turn takes, which made the flashes track normal usage. Set `windowsHide: true` on the Windows-relevant background spawns, covering the Claude and Codex CLI launch, repository git access, CDP, Qoder, Ark and model-list probes, doctor checks, the bash tools host, battery and tunnel helpers. POSIX-only `/bin/sh` helpers, the macOS agent provisioner and interactive login flows are left unchanged, since a login window must stay visible.

## v2.21.0 — Relay balances, terminal provider sync, and resilient presets (2026-11-13)

- Discover balance APIs on supported third-party relay panels, including new-api, sub2api, legacy billing endpoints, and the common user-balance endpoint. Cache the detected panel and distinguish account balances from token balances. Unlimited-token markers and HTML error pages are not reported as usable balances.
- Add a provider-card action to sync a selected Claude or Codex line to the local terminal configuration. Back up the existing files before replacing them, preserve unrelated settings, and show which line the terminal currently uses. OAuth account lines cannot be copied through this action.
- Apply the available lines of a run configuration preset on web and mobile, list every skipped line, and reject the preset only when no usable line remains. Mark references to deleted providers and prevent saving those references back into a preset; applying a preset leaves its stored definition unchanged.
- Default Claude lanes to a one-hour prompt-cache lifetime while preserving explicit prompt-cache settings.
- Add a clear-all action to the expanded notification deck. Refresh background activity by querying only the displayed task IDs in bounded batches.
- Keep background continuations moving through an available lane in the same CLI family when the current lane is exhausted. Preserve exhausted-pool diagnostics and stop unattended retries when the run requires human input.
- Read orchestration state through indexed SQLite queries with terminal receipts and bounded retention, while keeping full record bodies available for detail views and rollback exports. Append chat history tails and observe code revisions in Rust, and use cross-process writer leases to prevent workspace release, snapshots, or finalization while a writer still owns the workspace.
- Move provider management, CLI switching and version checks, quota rules, and system and history-scan routes into Rust. These migrations retain necessary Node adapters for existing SDK, process, filesystem, and streaming operations until equivalent Rust lifecycle behavior is verified. Other unmigrated host routes remain in Node. The new Node-free runtime image validates the Rust binaries in CI; the complete server still requires the remaining Node host.
- Update the mobile app to 2.44.0 (build 192), including the preset availability and partial-application improvements.

## v2.20.2 — Unattended tasks, resilient routing, and Rust request handling (2026-11-11)

The v2.20.0 and v2.20.1 candidates did not reach a published Release. Both tags are preserved. The v2.20.1 release checks exposed timing assumptions in regression fixtures; this candidate corrects those checks and retains the feature updates below.

- Validate shutdown drain grace against the remaining shared budget after checkpoint work, rather than an exact elapsed-time log string. Give streaming-timeout fixtures room for admission and connection startup while continuing to require correct timeout attribution, a single outcome, and upstream connection cleanup. Production timeout settings are unchanged.

- Include the required Rust gateway in fresh-install and regression containers, validate transcript paths using the host platform, and remove a redundant loop rejected by Rust 1.99 Clippy.
- Keep the gateway process fixture alive under GNU command-line parsing and route isolated Claude completion tests through the fake SDK engine so they never start the real model client.
- Keep the stale restart lock's recovery guard until the replacement manager identity is recorded, preventing concurrent recovery requests from starting duplicate source servers. Retain the existing shell launcher and Node process-inspection adapter as the migration bridge: moving the restart lifecycle during this fix would also change bootstrap and process-drain behavior. Migrate them together once the Rust host preserves those lifecycle contracts.
- Reconcile queued chat messages with the transcript so reconnects and message acknowledgements do not leave duplicate entries in the conversation.
- Switch to the selected CLI before saving an automatic-provider configuration, preserving the provider selection for that CLI.
- Share stopped-writer evidence across workspace checks and batch code-revision file hashing in Rust, reducing repeated scans while retaining publication evidence checks. The Node host remains a narrow adapter for existing repository and workspace lifecycle interfaces until those interfaces move to the Rust host.
- Make release regression fixtures portable across Windows, macOS, and Linux, including temporary home directories, line endings, SQLite handle cleanup, gateway-owned routes, and streaming timeout attribution.

- Add unattended supervision on web and mobile. Set a goal, acceptance criteria, and a time limit; MultiCC evaluates progress and queues follow-ups until the goal is reached, time expires, or human help is required. Pause to take over, resume when ready, and clear a finished run. Recover from transient capacity and host interruptions with bounded retry delays and visible status.
- Improve Auto Provider continuity. An optional low-quota rule switches to the line with the most remaining quota when the current line falls below 20 percent, while preserving configured priority otherwise. A continuation can leave an exhausted lane, and run configuration presets can be updated in place on web and mobile.
- Select a dedicated network exit before opening a Claude or Codex account login link, so account authorization and later requests use the selected route. The existing Node network and OAuth adapters remain necessary for the current login clients; move them when the Rust account host provides equivalent authorization and proxy behavior.
- Keep background work and messages delivered during an active turn under one Rust runtime. Preserve query outcomes, delivery acknowledgements, route attribution, and progress through background completion and reconnects, and avoid finishing a turn while its queued work is still pending.
- Persist chat history asynchronously in Rust and serialize history mutations, rotation, and transcript pruning. This also fixes recursive append callbacks and makes durable delivery checks wait for their history writes.
- Route desktop and standalone startup through the Rust gateway on macOS, Windows, and Linux. Move authentication, selected API routes, workspace subscriptions, session persistence, provider routing decisions, and secret redaction into Rust while retaining the existing Node adapters for unmigrated host and SDK interfaces.
- Consolidate Claude chat execution on the Agent SDK and normalize retired lane aliases in saved run configurations. The Node SDK adapter remains the compatibility boundary until the Rust host can support the same SDK transport and lifecycle.
- Update the mobile app to 2.43.0 (build 191), including unattended controls, clearer live progress, and the latest Auto Provider settings.

## v2.20.1 — Unattended tasks, resilient routing, and Rust request handling (2026-11-11)

The v2.20.0 candidate did not reach a published Release. Its tag is preserved. This release includes the feature updates below and fixes the cross-platform release checks.

- Include the required Rust gateway in fresh-install and regression containers, validate transcript paths using the host platform, and remove a redundant loop rejected by Rust 1.99 Clippy.
- Keep the gateway process fixture alive under GNU command-line parsing and route isolated Claude completion tests through the fake SDK engine so they never start the real model client.
- Keep the stale restart lock's recovery guard until the replacement manager identity is recorded, preventing concurrent recovery requests from starting duplicate source servers. Retain the existing shell launcher and Node process-inspection adapter as the migration bridge: moving the restart lifecycle during this fix would also change bootstrap and process-drain behavior. Migrate them together once the Rust host preserves those lifecycle contracts.
- Reconcile queued chat messages with the transcript so reconnects and message acknowledgements do not leave duplicate entries in the conversation.
- Switch to the selected CLI before saving an automatic-provider configuration, preserving the provider selection for that CLI.
- Share stopped-writer evidence across workspace checks and batch code-revision file hashing in Rust, reducing repeated scans while retaining publication evidence checks. The Node host remains a narrow adapter for existing repository and workspace lifecycle interfaces until those interfaces move to the Rust host.
- Make release regression fixtures portable across Windows, macOS, and Linux, including temporary home directories, line endings, SQLite handle cleanup, gateway-owned routes, and streaming timeout attribution.

- Add unattended supervision on web and mobile. Set a goal, acceptance criteria, and a time limit; MultiCC evaluates progress and queues follow-ups until the goal is reached, time expires, or human help is required. Pause to take over, resume when ready, and clear a finished run. Recover from transient capacity and host interruptions with bounded retry delays and visible status.
- Improve Auto Provider continuity. An optional low-quota rule switches to the line with the most remaining quota when the current line falls below 20 percent, while preserving configured priority otherwise. A continuation can leave an exhausted lane, and run configuration presets can be updated in place on web and mobile.
- Select a dedicated network exit before opening a Claude or Codex account login link, so account authorization and later requests use the selected route. The existing Node network and OAuth adapters remain necessary for the current login clients; move them when the Rust account host provides equivalent authorization and proxy behavior.
- Keep background work and messages delivered during an active turn under one Rust runtime. Preserve query outcomes, delivery acknowledgements, route attribution, and progress through background completion and reconnects, and avoid finishing a turn while its queued work is still pending.
- Persist chat history asynchronously in Rust and serialize history mutations, rotation, and transcript pruning. This also fixes recursive append callbacks and makes durable delivery checks wait for their history writes.
- Route desktop and standalone startup through the Rust gateway on macOS, Windows, and Linux. Move authentication, selected API routes, workspace subscriptions, session persistence, provider routing decisions, and secret redaction into Rust while retaining the existing Node adapters for unmigrated host and SDK interfaces.
- Consolidate Claude chat execution on the Agent SDK and normalize retired lane aliases in saved run configurations. The Node SDK adapter remains the compatibility boundary until the Rust host can support the same SDK transport and lifecycle.
- Update the mobile app to 2.43.0 (build 191), including unattended controls, clearer live progress, and the latest Auto Provider settings.

## v2.20.0 — Unattended tasks, resilient routing, and Rust request handling (2026-11-11)

- Add unattended supervision on web and mobile. Set a goal, acceptance criteria, and a time limit; MultiCC evaluates progress and queues follow-ups until the goal is reached, time expires, or human help is required. Pause to take over, resume when ready, and clear a finished run. Recover from transient capacity and host interruptions with bounded retry delays and visible status.
- Improve Auto Provider continuity. An optional low-quota rule switches to the line with the most remaining quota when the current line falls below 20 percent, while preserving configured priority otherwise. A continuation can leave an exhausted lane, and run configuration presets can be updated in place on web and mobile.
- Select a dedicated network exit before opening a Claude or Codex account login link, so account authorization and later requests use the selected route. The existing Node network and OAuth adapters remain necessary for the current login clients; move them when the Rust account host provides equivalent authorization and proxy behavior.
- Keep background work and messages delivered during an active turn under one Rust runtime. Preserve query outcomes, delivery acknowledgements, route attribution, and progress through background completion and reconnects, and avoid finishing a turn while its queued work is still pending.
- Persist chat history asynchronously in Rust and serialize history mutations, rotation, and transcript pruning. This also fixes recursive append callbacks and makes durable delivery checks wait for their history writes.
- Route desktop and standalone startup through the Rust gateway on macOS, Windows, and Linux. Move authentication, selected API routes, workspace subscriptions, session persistence, provider routing decisions, and secret redaction into Rust while retaining the existing Node adapters for unmigrated host and SDK interfaces.
- Consolidate Claude chat execution on the Agent SDK and normalize retired lane aliases in saved run configurations. The Node SDK adapter remains the compatibility boundary until the Rust host can support the same SDK transport and lifecycle.
- Update the mobile app to 2.43.0 (build 191), including unattended controls, clearer live progress, and the latest Auto Provider settings.

## v2.16.0 — Windows desktop agent preview and clearer live progress (2026-11-06)

- Add the first Windows desktop agent in Rust. It captures the primary screen, sends pointer and keyboard input, and connects to the remote host through a per-user named pipe. The user-level installer manages login startup without an administrator service and safely replaces an existing installation. The agent refuses input on locked and secure desktops and in password fields. Windows CI covers the pipe protocol and installation, while real desktop control still requires hands-on validation before it is described as fully verified.
- Improve Linux X11 remote control with horizontal scrolling, modifiers, safer pointer handling, and broader conformance and installation checks. The existing C/Xlib agent remains the platform adapter because replacing its display and input layer before equivalent Rust conformance and real desktop checks would expand migration risk; replace it when those checks pass.
- Keep live chat progress in the streaming reply: show background task activity beside the generation indicator and route attribution, restore that state after a reconnect, and keep the final attribution on the completed message. Codex background events now provide more useful task progress.
- Refresh Windows CLI discovery and Git probes so installed tools and their paths are found reliably, and make doctor reports preserve the underlying model error.
- Remove stale CLI session homes through the current Node host lifecycle adapter to prevent abandoned runtime data from accumulating. This adapter remains limited to the existing session-home cleanup contract; move the scan and cleanup to Rust when the Rust host owns CLI home lifecycles and its asynchronous filesystem path has parity coverage.

## v2.15.6 — Run preset and provider routing fixes (2026-11-04)

The v2.15.4 candidate stopped before a Release was created: the deterministic
CI suite found duplicate CLI display-name maps in two browser modules. Its tag
is preserved. The v2.15.5 candidate also stopped before a Release was created:
Linux Rust parity rejected an unnecessary question mark in provider-error
serialization. Its tag is preserved; v2.15.6 carries both fixes.

- Save Auto Provider run configurations as named presets and use them across web and mobile. The Rust core validates, normalizes, and merges presets while the existing Node host adapter handles local persistence and session injection. Applied named presets can now be updated in place without creating duplicates; the current session still changes only after its run configuration is saved. Move host persistence and injection to Rust once the Rust host has equivalent session and storage contracts.
- Let the Auto Provider pool use native lines for Command Code, Qoder, CodeBuddy, Gemini, Pi, DeepSeek, and Grok on web and mobile. Each CLI owns its account and model catalog; the existing Node CLI and provider adapters bridge these lines into cross-CLI routing until those host interfaces move to Rust. Ordered pools return to a recovered higher-priority line after a quota reset instead of staying on the fallback.
- Keep a reopened chat's status accurate: restore the persisted API error bar, show user cancellation as cancelled rather than an upstream API failure, and preserve the stale-verdict marker during a repaint. A reconnect also displays attributed streaming frames before the first route event instead of hiding the live reply.
- Recover a Codex native session when its saved provider is no longer configured, and find the macOS Chrome remote-debugging Allow button inside nested dialog groups. The Codex bridge is a required Node app-server adapter until native host session recovery moves to Rust.
- Refresh an OpenCode session's worktree directory before spawning its next turn, and probe a borrowed Claude line with a model the lender actually serves. Official Claude relay sharing now supplies its known model list when the account stores no default model.
- Read vendor-native CLI labels from the shared provider catalog in the browser Auto Provider editor and model picker, so a renamed lane has one display name across the app.
- Recognize OpenCode context-limit errors across ACP and legacy transports, stop retries that would replay an oversized prompt, and show the underlying reason consistently.
- Use the Rust core to read OpenCode's native usage and model limits before rotating a full session; keep older messages out of the current turn's usage and show the model context in chat. The existing Node code remains a narrow CLI and session bridge until the Rust host owns those interfaces.
- Update the mobile app to 2.41.3 (build 189).

## v2.15.3 — Honest quota bars, sturdier error handling, and faster computer switching (2026-11-03)

- Keep an API error out of a finished answer. When one or more "API Error: ..." envelopes are glued onto the end of a reply, including chains produced by repeated background wake-ups, the transcript now keeps only the real answer, and the resident Claude lane's synthetic API error message is dropped when the turn already has output. The retry notice also recognizes a status-only envelope as an upstream interruption.
- Give every lane the same error treatment. CodeBuddy, Kimi, Qoder, and the ZCode bridge now report a terminal failure with its HTTP status, so a 429 or a quota wall is classified like the other lanes, and a 429 that only the CLI reports afterwards still parks the account so Auto stops choosing it. A background wake-up that fails now releases the held turn as a failure instead of hiding behind the held answer, while a later successful wake still wins.
- Release the quota guard for one revalidated turn when its blocking reading is older than a configurable age (30 minutes by default), and kick a quota re-read so the cache supplies the verdict. An account that was upgraded or topped up no longer stays blocked until the window resets, and the guard settings now take a maximum reading age. Codex quota reads now refresh an expired token once and retry.
- Mark inferred quota percentages. When a window's reset time passed after the last measurement, bars across Claude, Codex, OpenCode, Qoder, Kimi, Zhipu, and Ark show it as full with a leading tilde and a tooltip note, instead of recycling the dead window's number as if it were a fresh reading.
- Keep the token-rate chip calm while the turn is alive. A fresh server heartbeat or a running background task (including rows in the live panel) reads as "task running", and the amber and red fuses are measured in minutes rather than seconds. The background activity line also holds a task through a short grace period when the server snapshot misses it, so the row no longer blinks out.
- Show the route attribution while the answer is still streaming. When auto routing picks a lane, the "produced by lane - provider - model" line is attached to the streaming bubble as soon as the route event lands and is replaced in place by the final attribution at turn end, so a mid-turn failover never adds a second line.
- Make switching computers faster in Air. Directory lists are cached and warmed in the background, the Rust proxy keeps pooled connections per computer with a retry that re-resolves on a connect failure, and a stale directory grid stays visible with a warning when that computer is unreachable. With several computers paired, the new-task composer gains a computer pill that chooses where the task is created, lists that computer's own directories and CLIs, and opens the task there afterwards.
- Treat the old handwritten opencodego line id and the built-in opencode-go id as the same lane on web and mobile, rewriting stored model prefixes when a model list is refreshed so an old session no longer looks empty.
- Stop a turn rule from announcing a task as goal achieved. A rule verdict now carries no sub-state and leaves the task phase alone; only a manual mark or the later model attribution sets the badge. The local-resource guidance now says to copy an image to the durable assist folder before linking it, and @anthropic-ai/claude-agent-sdk is updated to 0.3.317.
- Update the mobile app to 2.41.2 (build 188).

## v2.15.2 — Live relay model lists, visible background activity, and a quieter debug prompt (2026-11-03)

The v2.15.0 and v2.15.1 candidates stopped before a Release was created:
the remote-debugging prompt dismisser in the CDP gateway first missed a
rustfmt pass and then left its macOS-only timing constants ungated, so the
cross-platform source check failed on Linux and Windows and the desktop
packaging job never ran. Both tags are preserved; v2.15.2 carries the same
changes with the formatting and platform gates fixed.

- Fetch relay providers' model lists live. GET /api/providers/:id/models asks the provider's own stored gateway for its models endpoint (the browser never supplies a URL), the picker shows the static list first and rebuilds when the live catalog lands, failures keep the static list, and a codex relay's refresh-models action no longer fails with an account-lane error.
- Show what the background is doing while a turn streams without new text. A live status line under the breathing dot names the oldest running background task, walks its elapsed time, and shows its latest output; the line goes away when the turn ends.
- Auto-dismiss the Chrome "Allow remote debugging" prompt on macOS. The CDP gateway clicks Allow through the accessibility API during the handshake window when it has permission; when it does not, nothing changes and the manual path with backoff stays exactly as it was.
- Put the Air sidebar's recent tasks on one rule for web and mobile alike: order by the most recent message time, with no opened-first or current-directory weighting.
- Fold the Air brand into the directory card so the header shows a single space switcher, with the CLI update badge beside it.
- Update the mobile app to 2.41.1 (build 187).

## v2.14.1 — A per-device send key, unified computer cards, and the WorkBuddy desktop CLI (2026-11-03)

- Add a per-device send-key preference. Keep the classic mode where Enter sends and Shift + Enter inserts a newline, or switch so Enter inserts a newline and Cmd/Ctrl + Enter sends. The toggle lives in Settings on the Air page, the chat page and the Air chat frame read the same stored value, the composer placeholder names the key that sends, and a change made in one tab applies in the others.
- Restyle the computer directory cards in Air to reuse the console card grid, so card widths no longer drift with the length of a directory name.
- Detect the WorkBuddy CLI embedded in the macOS desktop app, so the codebuddy lane works on a Mac even without a PATH installation.

## v2.14.0 — Manage multiple computers from one console (2026-11-02)

- Add multi-computer management to the web console and mobile app. Connect computers you manage, switch between their task directories, and open each computer's settings without leaving the console. Each remote page shows which computer receives your actions and saved settings.
- Isolate remote requests, live connections, drafts, task caches, files, annotations, and handoff packages by computer. An offline computer or revoked authorization produces an explicit error instead of sending an action to the entry computer. Keep credentials and vaults on their respective computers.
- Pair computers using individually revocable grants. The Rust core owns computer identities, private grant storage, address validation, remote HTTP transport, and event streams. Existing Express and WebSocket SDK adapters remain as the host bridge until the Rust host supports the same tested interfaces; they do not implement the new authorization or registry rules. Both computers must run this release and be reachable at their configured addresses.
- Move task-board rules, task storage, and card construction into the Rust core, retain the task board in memory, and synchronize changes by revision. Upgrade task data to schema v2 with layered context records; first startup displays migration progress and allows more time for the upgrade. Existing Node SDK and external-operation orchestration remains during migration and can be removed after its transaction and recovery contracts move to Rust.
- Synchronize a hibernated workspace with its local base when it wakes. Rust checks checkout ownership, preserves a recovery ref before rebasing unique work, and keeps the original checkout when synchronization cannot proceed safely. The existing Node hibernation and repository-lease adapter remains until that lifecycle moves to Rust.
- Improve context details in web and mobile chat, distinguishing the current context from cumulative usage and exposing the sources used for a turn.
- Repair Windows host terminal and CLI discovery, refresh installed-tool paths without restarting the server, and preserve the user's command precedence. Retain the Node-specific process environment and terminal adapters for the current host until equivalent Rust host integration is verified. Update proxy-addr to 2.0.8 and exclude relay-key files from version control.
- Update the mobile app to 2.41.0 (build 186).

## v2.13.2 — Reliable remote dragging and unified input controls (2026-11-01)

- Unify web remote input across H.264, RFB, and compatibility views. A single finger clicks or drags, a stationary long press opens the context menu, and two fingers zoom and pan locally. Dragging near a zoomed view's edge pans the picture while keeping the remote pointer under the finger. Desktop input supports left, middle, and right buttons, both wheel axes, physical modifier keys, and composed text.
- Add one-shot and locked modifier controls to web and mobile remote screens. Tap a modifier for the next action, double-tap to keep it held, and release held buttons and modifiers when leaving control mode, losing focus, disconnecting, or switching the view. The mobile trackpad keeps a drag active briefly between finger movements and brings its pointer back into the visible area after panning.
- Make pointer presses, movement, release, and heartbeat handling consistent across streamed and HTTP input. The macOS Agent advances to build 9, releases stale input after an idle timeout, respects control leases and emergency stops, and shares its pointer state handling with compatibility requests. The Rust remote service validates viewer identities and normalizes modifier names and horizontal scroll input.
- Retain the existing Node remote-input adapter only as the compatibility bridge for hosts still using the legacy remote backend. It forwards the same bounded protocol fields as Rust; remove this bridge when the Rust backend covers those hosts and cross-platform parity is verified. No new backend business service is introduced in Node.
- Update the mobile app to 2.40.1 (build 185).

## v2.13.1 — Notification channel plugins, an audited secret vault, and a remote scroll rail (2026-11-01)

The v2.13.0 candidate stopped at the release notes check, because its notes
used arrow symbols outside the allowed English punctuation, and was not
published. Its tag is preserved; v2.13.1 carries the same changes.

- Add notification channel plugins (plugin API 2). A plugin that declares `engine.resident` is started as `<binary> serve` and kept running: it restarts after 1 s, 5 s, 30 s, then every 5 minutes, is rescanned every 30 seconds, stops when it is removed, and is replaced when its version changes. A resident plugin that also declares `channel` becomes a delivery channel: Push settings gain a "Plugin channels" section whose new subscriptions start with only "error" and "waiting for your answer" selected, and hooks gain a "send to channel" action that checks its recipient on save. A plugin's own alerts reach web push, FCM, Bark, and webhooks once per incident and at most 10 per plugin per hour, MultiCC reports `plugin-down` when a plugin process stays stopped for a minute, Air shows a banner, and trigger cards that point at a removed recipient are marked. Turns interrupted by a service restart are not delivered to channels, and none of this UI appears until a channel plugin is installed. Plugins that require plugin API 2, such as the WeChat desktop notifier, can be installed from the catalog starting with this release.
- Audit every access to the secret vault. Listing, reading a value, adding, updating, renaming, deleting, injecting secrets into a process environment, and the MCP secret tools each append one line to `logs/secret-audit.jsonl` (mode `0600`) in the Rust core, recording the name, caller, session, and outcome but never the value, command, or URL. When the audit line cannot be written the access is refused with `503 secret_audit_unavailable`, and the native module self-check now requires the audit entry point, so a stale cached module is rebuilt instead of reused.
- Scroll the remote screen from a rail next to the picture on touch devices: drag it for continuous scrolling, or tap and hold its up and down arrows to step. The mobile app replaces its toolbar scroll buttons with the rail, and a second scroll step in the same direction is no longer swallowed. The macOS Agent gains a `lease` command that holds input control without sending input, for plugins, and moves to build 5.
- Apply each CLI family's default subagent route when a session is created or switched to another CLI, without replacing a route the user picked. The web and mobile run-configuration panels keep "follow the default" when saving instead of turning it into a per-session choice.
- Tag error push notifications with their error category, and reposition both READMEs and `docs/super-agent.md` around MultiCC as a Super Agent workspace that carries a goal through to delivery.
- Update the mobile app to 2.40.0 (build 184).

## v2.12.1 — Ship the CDP gateway, in-app desktop updates, and one-click plugins (2026-10-30)

- Ship `multicc-cdpd` in every desktop and standalone package. v2.12.0 introduced the gateway but its packages left the binary out: staging copied only the native module and `multicc-remote`, and no release check looked for the gateway, so packaged installs could not reach the main Chrome through it. Staging now copies the gateway next to the native module with its executable bit, packaging fails when the gateway crate exists but its binary is missing, a release build fails when the gateway does not compile, and CI plus both release workflows check that the gateway is present, executable, signed on signed macOS builds, and reports the current protocol from `--version`. Source checkouts were not affected.
- Upgrade Chrome Proxy Launcher to 1.7.0: isolated browsers now register a private full-control channel with the Rust Agent CDP gateway at startup, including launches with fingerprinting disabled. The browser skill can click, type, and capture screenshots in the existing isolated profile and proxy egress without opening a Chrome TCP debugging port. Preserve the restricted read-only API, reconnect after gateway restarts, isolate identically named profiles across plugins, and require a manual restart for older browser instances and gateways. Windows retains its existing launch support boundaries. The gateway (0.3.0) accepts this private local socket after checking its type, owner, and `0600` permissions, and routes it through the same session and tab-lease rules as Chrome WebSockets.
- Update the desktop app in place. After confirming an update, the desktop shell downloads the installer for the running platform with a progress bar and step list, verifies its SHA-256 sidecar, swaps in the new build after the app quits, and relaunches: macOS mounts the DMG and replaces the app bundle, Windows runs the NSIS installer, and Linux replaces the AppImage. Sessions, tasks, and settings stay in the user data folder. Builds that cannot update themselves (development runs and Linux `.deb` installs) keep the release-page fallback, and a v2.12.0 desktop install still needs one manual download to reach this release.
- Install, update, uninstall, and roll back plugins from the signed plugin catalog with one click. A package is unpacked only when its size and SHA-256 match the signed list, its `plugin.json` must carry the listed id and version, and the engine binary for the current platform must be present; the replaced version is kept so a roll back can itself be undone. Packages may contain only regular files and keep their executable bits. Uninstalling removes only the program and keeps the plugin's settings and records. These actions are accepted only from MultiCC's own page on this computer; phones and remote pages can view the list but not change it.
- Start a fresh terminal for every login click (`codex login`, `claude auth login`, Command Code, and vendor `/login` flows). A saved login terminal used to be reattached and only replayed the previous run; the previous terminal and its tmux pane are now disposed first, and a finished login terminal no longer survives as a saved session.

## v2.12.0 — One browser approval per session, virtual providers, and quota trends (2026-10-29)

- Add `multicc-cdpd`, a cross-platform CDP gateway daemon written in Rust. Chrome 144+ asks for remote-debugging approval once per WebSocket connection, so a tool that opens a connection per command made the user approve every command. The gateway keeps one approved upstream connection per Chrome and lets local callers share it over a Unix socket, a named pipe, or a loopback WebSocket entry, with per-caller target isolation and backoff after a refused approval. The browser skill now reaches the main Chrome through the gateway and starts it in the background when it is not running.
- Add a read-only page bridge to Chrome Proxy Launcher (1.6.4): the supervising process can return a bounded text snapshot of a page without exposing general CDP access or script execution.
- Add virtual providers. A virtual provider lists the identities of existing providers and fails over between them; credentials stay in their existing store, and validation, eligibility, and failover policy live in the Rust core. Provider credentials, authorization, request building, and storage move into the Rust core as well, and ChatGPT OAuth uses the same native transport as ordinary Responses routes.
- Show a remaining-quota trend on each provider card: a sparkline for the 5-hour, 7-day, monthly, or balance series, and a detail view with axes, a legend, and an estimated time until the quota runs out. Samples are kept in a dedicated SQLite file owned by the Rust core and served downsampled from `GET /api/providers/limit-history`. Subscription billing dates are tracked separately from OAuth expiry and usage resets.
- Read the signed plugin catalog published at `lsjwzh/multicc-plugins`. The list is trusted only when its ed25519 signature verifies against a pinned key, and a list older than the cached one is refused so a stale mirror cannot roll a fix back. Installing from the catalog is not part of this release.
- Give the macOS Agent a build number so a Mac with several MultiCC copies (desktop app, standalone package, source checkout) keeps one Agent: a newer build is shared instead of replaced, an identical build installed by another copy is not swapped automatically, and the installer exits instead of falling back to ad-hoc signing when no valid certificate is available.
- Stop the mobile app from locking its send channel when a delivery confirmation is lost: a message waiting longer than 12 seconds for confirmation no longer blocks the next one, and the pending message is resent once after reconnecting. A provider switch also clears the previous provider's API error. Update the mobile app to 2.39.1 (build 182).
- Keep CI clean on all three platforms: rustfmt and clippy pass again, plugin stdin handles EPIPE, the cdpd version probe is asynchronous, and `turn-engine.js` is back under the 3,000-line budget. The provider router suites join the core release tier.

## v2.11.3 — Rust remote desktop, direct mobile connections, and easier setup (2026-10-27)

The v2.11.0, v2.11.1, and v2.11.2 candidates stopped at release checks and
were not published. Preserve their tags and retain the Rust compatibility,
Unix transport isolation, production WebRTC negotiation budget, and staged
plugin build fixes. Preserve Windows drive and UNC roots when resolving
annotation paths, so recaptures and cropped-coordinate sidecars use the same
file. Make host-profile path assertions platform-aware and refresh the
runtime-directory ownership inventory without weakening its checks.
Align macOS cancellation regressions with the existing one-shot behavior:
cancel stops in-flight dispatch and clears after the operation ends.

- Add prominent desktop downloads to both READMEs, grouped by operating system and CPU architecture, with separate mobile app and standalone server links.
- Run remote desktop capture, input, annotations, wake handling, and video forwarding in a supervised Rust process. Keep the existing Node backend as a migration fallback; Node remains responsible for process supervision and Electron or SDK integration until the Rust path is validated across supported release platforms.
- Improve mobile remote control with WebRTC P2P negotiation, local-network host discovery, adaptive video rates, and H.264 frame recovery. Preserve the server connection as a fallback when a direct connection is unavailable.
- Add a host repair terminal and guided environment diagnosis for missing Git, invalid commit identities, and project-directory access failures. Offer a user-space Git installer on macOS without requiring Command Line Tools.
- Simplify provider setup and shared relay connections, including protocol selection, readable share codes, and grouped copy actions.
- Build and stage Chrome Proxy Launcher binaries for supported desktop release targets, and improve browser sessions and location-aware proxy settings. Show profile-specific badges on macOS Chrome Dock icons.
- Add a recognizable macOS agent icon and an explicit privacy-settings entry point, and include its icon resources in desktop and standalone bundles.
- Clarify task separation controls and preserve code-delivery evidence across follow-up turns.
- Update the mobile app to 2.39.0 (build 181).

## v2.11.2 — Rust remote desktop, direct mobile connections, and easier setup (2026-10-27)

The v2.11.0 and v2.11.1 candidates stopped at Rust release checks and were not
published. This release preserves both tags, keeps the atomic update compatible
with older and current Rust toolchains, and compiles Unix socket helpers only
on supported hosts. Update the Windows fallback test to use its shared input
type and give the real WebRTC timeout-and-retry test the production 10-second
negotiation budget. Preserve the timeout, failed-open, and successful-retry
assertions while avoiding a CI-sensitive 1.5-second connection deadline.
Build platform plugin binaries before the real staged-bundle parity checks.

- Add prominent desktop downloads to both READMEs, grouped by operating system and CPU architecture, with separate mobile app and standalone server links.
- Run remote desktop capture, input, annotations, wake handling, and video forwarding in a supervised Rust process. Keep the existing Node backend as a migration fallback; Node remains responsible for process supervision and Electron or SDK integration until the Rust path is validated across supported release platforms.
- Improve mobile remote control with WebRTC P2P negotiation, local-network host discovery, adaptive video rates, and H.264 frame recovery. Preserve the server connection as a fallback when a direct connection is unavailable.
- Add a host repair terminal and guided environment diagnosis for missing Git, invalid commit identities, and project-directory access failures. Offer a user-space Git installer on macOS without requiring Command Line Tools.
- Simplify provider setup and shared relay connections, including protocol selection, readable share codes, and grouped copy actions.
- Build and stage Chrome Proxy Launcher binaries for supported desktop release targets, and improve browser sessions and location-aware proxy settings. Show profile-specific badges on macOS Chrome Dock icons.
- Clarify task separation controls and preserve code-delivery evidence across follow-up turns.
- Update the mobile app to 2.39.0 (build 181).

## v2.11.1 — Rust remote desktop, direct mobile connections, and easier setup (2026-10-27)

The v2.11.0 candidate stopped at the Rust compatibility gate and was not
published. This release preserves its tag and replaces a deprecated atomic
update with an equivalent compare-and-exchange loop, retaining compatibility
with older Rust toolchains and strict checks on the latest stable compiler.
Compile Unix-only transport helpers and socket tests only on supported hosts,
verify explicit Windows fallbacks, and refresh provider test dependencies.

- Add prominent desktop downloads to both READMEs, grouped by operating system and CPU architecture, with separate mobile app and standalone server links.
- Run remote desktop capture, input, annotations, wake handling, and video forwarding in a supervised Rust process. Keep the existing Node backend as a migration fallback; Node remains responsible for process supervision and Electron or SDK integration until the Rust path is validated across supported release platforms.
- Improve mobile remote control with WebRTC P2P negotiation, local-network host discovery, adaptive video rates, and H.264 frame recovery. Preserve the server connection as a fallback when a direct connection is unavailable.
- Add a host repair terminal and guided environment diagnosis for missing Git, invalid commit identities, and project-directory access failures. Offer a user-space Git installer on macOS without requiring Command Line Tools.
- Simplify provider setup and shared relay connections, including protocol selection, readable share codes, and grouped copy actions.
- Build and stage Chrome Proxy Launcher binaries for supported desktop release targets, and improve browser sessions and location-aware proxy settings.
- Clarify task separation controls and preserve code-delivery evidence across follow-up turns.
- Update the mobile app to 2.39.0 (build 181).

## v2.11.0 — Rust remote desktop, direct mobile connections, and easier setup (2026-10-27)

- Add prominent desktop downloads to both READMEs, grouped by operating system and CPU architecture, with separate mobile app and standalone server links.
- Run remote desktop capture, input, annotations, wake handling, and video forwarding in a supervised Rust process. Keep the existing Node backend as a migration fallback; Node remains responsible for process supervision and Electron or SDK integration until the Rust path is validated across supported release platforms.
- Improve mobile remote control with WebRTC P2P negotiation, local-network host discovery, adaptive video rates, and H.264 frame recovery. Preserve the server connection as a fallback when a direct connection is unavailable.
- Add a host repair terminal and guided environment diagnosis for missing Git, invalid commit identities, and project-directory access failures. Offer a user-space Git installer on macOS without requiring Command Line Tools.
- Simplify provider setup and shared relay connections, including protocol selection, readable share codes, and grouped copy actions.
- Build and stage Chrome Proxy Launcher binaries for supported desktop release targets, and improve browser sessions and location-aware proxy settings.
- Clarify task separation controls and preserve code-delivery evidence across follow-up turns.
- Update the mobile app to 2.39.0 (build 181).

## v2.10.0 — Reliable remote control and precise quota recovery (2026-10-25)

- Add a per-user Linux X11 desktop-agent installer and login autostart. Serialize input, interrupt active operations with Escape, release held keys on cancellation, and report unsupported Wayland sessions clearly.
- Improve mobile remote-screen frame updates, H.264 recovery, RFB framebuffer handling, and touch-to-pointer delivery. Show frame age and clearer display and agent errors.
- Read Claude five-hour and weekly quota windows from conversation response headers without automatic usage-page queries. Keep account data isolated and expire each window at its own reset.
- Classify provider rejections in Rust as temporary throttling, exhausted quota windows, model entitlement limits, or billing failures. Preserve account-wide restrictions while applying model-specific cooldowns and retry deadlines.
- Use Rust task summary reads with atomic asynchronous replay for Air, and refresh the bilingual guides and interface screenshots.
- Audit the exact release core plan at 361 suites and 336 commands, including deterministic passive-quota coverage, while keeping UI and device suites outside the core gate.
- Update the mobile app to 2.38.0 (build 180).

## v2.9.3 — Subagent routing, account sign-in, and remote control (2026-10-23)

The v2.9.0 and v2.9.1 candidates stopped at release checks. The v2.9.2
candidate passed core and clean-install checks, but Apple rejected a compressed
plugin executable during macOS notarization. This release includes the changes
below and expands compressed Mach-O plugin resources before desktop signing so
Developer ID signatures, secure timestamps, and hardened runtime cover them.

- Configure subagent providers and models directly in the run configuration panel on Web and App, with first-use guidance, saved presets, and optional synchronization across matching tasks.
- Sign in to official Claude and Codex accounts from the management interface, including pasted callback support; discover Codex models per account and keep account credentials and model catalogs isolated.
- Improve Claude credential refresh recovery and account-specific network egress, and add the Chrome Proxy Launcher plugin for managed browser and proxy profiles.
- Add an opt-in Rust provider-router backend with comparison tools while retaining the default Node backend; move task-context access, subagent defaults, publication policy, and model-catalog decisions into Rust.
- Update provider presets and model selection, and prevent transient upstream failures from exhausting the chat host retry budget.
- Reduce remote-control drag latency, keep pointer transitions ordered, resolve pinch and drag gesture conflicts, and display the latest frame after asynchronous decoding.
- Standardize new commit identity and validate English commit messages and release notes; keep core and clean-install checks running alongside release builds.
- Update the mobile app to 2.37.0 (build 173). Publish desktop and standalone packages first, then mobile OTA, with App Store submission last.

## v2.9.2 — Subagent routing, account sign-in, and remote control (2026-10-23)

The v2.9.0 and v2.9.1 candidates stopped at release checks and were not
published. This release includes the changes below with Rust formatting
corrected and Git identities configured for clean-install and isolated tests,
including the temporary home used by dispatch integration tests.

- Configure subagent providers and models directly in the run configuration panel on Web and App, with first-use guidance, saved presets, and optional synchronization across matching tasks.
- Sign in to official Claude and Codex accounts from the management interface, including pasted callback support; discover Codex models per account and keep account credentials and model catalogs isolated.
- Improve Claude credential refresh recovery and account-specific network egress, and add the Chrome Proxy Launcher plugin for managed browser and proxy profiles.
- Add an opt-in Rust provider-router backend with comparison tools while retaining the default Node backend; move task-context access, subagent defaults, publication policy, and model-catalog decisions into Rust.
- Update provider presets and model selection, and prevent transient upstream failures from exhausting the chat host retry budget.
- Reduce remote-control drag latency, keep pointer transitions ordered, resolve pinch and drag gesture conflicts, and display the latest frame after asynchronous decoding.
- Standardize new commit identity and validate English commit messages and release notes; keep core and clean-install checks running alongside release builds.
- Update the mobile app to 2.37.0 (build 173). Publish desktop and standalone packages first, then mobile OTA, with App Store submission last.

## v2.9.1 — Subagent routing, account sign-in, and remote control (2026-10-23)

The v2.9.0 candidate stopped at release checks and was not published. This
release includes the changes below with Rust formatting corrected and the
clean-install and isolated test environments configured from the repository
Git identity policy.

- Configure subagent providers and models directly in the run configuration panel on Web and App, with first-use guidance, saved presets, and optional synchronization across matching tasks.
- Sign in to official Claude and Codex accounts from the management interface, including pasted callback support; discover Codex models per account and keep account credentials and model catalogs isolated.
- Improve Claude credential refresh recovery and account-specific network egress, and add the Chrome Proxy Launcher plugin for managed browser and proxy profiles.
- Add an opt-in Rust provider-router backend with comparison tools while retaining the default Node backend; move task-context access, subagent defaults, publication policy, and model-catalog decisions into Rust.
- Update provider presets and model selection, and prevent transient upstream failures from exhausting the chat host retry budget.
- Reduce remote-control drag latency, keep pointer transitions ordered, resolve pinch and drag gesture conflicts, and display the latest frame after asynchronous decoding.
- Standardize new commit identity and validate English commit messages and release notes; keep core and clean-install checks running alongside release builds.
- Update the mobile app to 2.37.0 (build 173). Publish desktop and standalone packages first, then mobile OTA, with App Store submission last.


## v2.9.0 — Subagent routing, account sign-in, and remote control (2026-10-23)

- Configure subagent providers and models directly in the run configuration panel on Web and App, with first-use guidance, saved presets, and optional synchronization across matching tasks.
- Sign in to official Claude and Codex accounts from the management interface, including pasted callback support; discover Codex models per account and keep account credentials and model catalogs isolated.
- Improve Claude credential refresh recovery and account-specific network egress, and add the Chrome Proxy Launcher plugin for managed browser and proxy profiles.
- Add an opt-in Rust provider-router backend with comparison tools while retaining the default Node backend; move task-context access, subagent defaults, publication policy, and model-catalog decisions into Rust.
- Update provider presets and model selection, and prevent transient upstream failures from exhausting the chat host retry budget.
- Reduce remote-control drag latency, keep pointer transitions ordered, resolve pinch and drag gesture conflicts, and display the latest frame after asynchronous decoding.
- Standardize new commit identity and validate English commit messages and release notes; keep core and clean-install checks running alongside release builds.
- Update the mobile app to 2.37.0 (build 173). Publish desktop and standalone packages first, then mobile OTA, with App Store submission last.

## v2.8.5 — Restore desktop release startup (2026-10-22)

This release carries the v2.8.4 changes below. The v2.8.4 desktop workflow was
rejected before any build could start because job-level environment variables
referenced the unavailable runner context; its tag remains unchanged.

- Initialize Rust build directories in a step after runner allocation, for both desktop and standalone packages.
- Add a regression check for the workflow context boundary and validate the release workflows with actionlint.
- Keep core and clean-install gates running alongside builds; publish only after the required jobs succeed.
- Keep the mobile app at 2.36.3 (build 172), which has not been distributed through the v2.8.4 release.

## v2.8.4 — Rust runtime, safer installation, and account visibility (2026-10-22)

- Ship Rust SQLite as the default database backend, with explicit Node emergency compatibility mode; add native task-search and token-usage kernels with parity coverage.
- Build and verify target-specific Rust modules for desktop and standalone packages. Source-checkout startup builds missing modules and reuses a cache tied to the source and build configuration.
- Harden installer and packaged-runtime checks, and improve desktop port selection and stale-process handling.
- Add workspace deletion from the directory home on Web and App, and clarify external access when sharing links.
- Show official-account subscription information with refresh and billing-page links on Web and App; improve relay model catalogs and route compatibility.
- Improve Codex proxy diagnostics, chat error persistence, and Claude Agent SDK routing.
- Start release gates and builds in parallel; publish only after core, clean-install, and required artifact checks pass.
- Update the mobile app to 2.36.3 (build 172). Publish desktop and standalone assets first, then mobile OTA, with App Store submission last.

## v2.8.3 — 桌面优先发布、安装更新与网络可靠性修复（2026-10-21）

- standalone 与桌面安装包先发布到 GitHub Release，官方签名 Android APK 随后追加，移动端不再阻塞桌面发布。
- 改进 standalone 安装与更新、桌面运行环境，以及工作区休眠和任务清理时的 Git 安全检查。
- HTTP、WebSocket、额度查询及语音子进程统一使用出站代理策略，修复 HTTP/2 请求被误判为连接超时。
- 持久化聊天错误信息，改善 CLI 切换、账号选择与额度显示。
- 改善网页与 App 的移动导航、任务列表和批量清理；App 删除请求允许较长的服务端处理时间。
- 事件触发器支持仅执行一次：成功完成后自动停用，编辑规则时保留已触发状态，显式重新启用后可再次执行。
- App 版本更新为 2.36.2（构建 171）；App Store 发布安排在桌面与 OTA 验收之后。

## v2.8.2 — The v2.8.1 changes, recut with the three red CI checks fixed (2026-10-21)

`v2.8.1` published its release assets, but the tag's CI run was red on three
checks that had already been failing before it was cut. `v2.8.2` carries exactly
the `v2.8.1` changes below, plus the three fixes:

- **A runtime root without a declared source** — `scripts/asr-compare/server.js`
  derives its model directory from `~/.multicc/asr-models`, and the write
  inventory had no source anchor for it. The entry now points at the line that
  builds `MODEL_ROOT`.
- **A Swift file over the line budget without a declared ceiling** —
  `scripts/macos-agent/MultiCCAgent.swift` had grown to 3015 lines during the
  remote-access round. It is registered as migration debt at its measured
  ceiling, with the intended split (screen capture / input injection /
  permission probing) written next to it, and the pinned debt list in the budget
  test follows.
- **A directory delete that raced task attribution** —
  `tests/test-session-bundle-api.js` deleted the fixture directory once, after its
  last empty sweep; adoption is asynchronous, so a card could land between the
  sweep and the delete and history disposal would then refuse with
  `TASK_HISTORY_REFERENCED`. The test force-deletes exactly the tasks the refusal
  names and retries, instead of failing on a timing window.

## v2.8.1 — The v2.8.0 changes, cut again with a gate that stops exiting early (2026-10-21)

`v2.8.0` published its tag but never produced release assets: the shared core
gate failed on the same assertion twice, so there was nothing to install behind
the tag. `v2.8.1` carries exactly the v2.8.0 changes below, plus the two gate
fixes that made it fail — both are about waiting on the wrong thing:

- **A timeout the caller is awaiting no longer lets the process walk away** —
  the delegated-refresh wait in `src/claude-auth/account-credentials.js` created
  its 8s `setTimeout` with `unref()`. An unref'd timer is not event-loop work, so
  when that wait was the only thing pending the process exited before the timer
  could fire and the read never settled; `node --test` reports it as "Promise
  resolution is still pending but the event loop has already resolved". It now
  stays referenced — a read that is genuinely in flight may keep the process
  alive for at most `refreshWaitMs`, which is what the caller asked for.
- **A stderr assertion waits for the line instead of reading once** — the
  resident-bridge test awaited `turn/completed` on stdout and then read stderr
  immediately; the two pipes have no ordering between them, so a fast runner
  could see an empty string. It now gives the warning a bounded window.

## v2.8.0 — A quota gate that refuses first, a refresh ladder that stops, and the dsh lane back (2026-10-21)

### Highlights

- **Official accounts get a quota guard in front of them** — `authorizeProxyRequest` now checks the account before it spends a request: when any of the 5h / weekly / monthly windows is at or past its threshold the call is refused with the reason, and Auto's candidate pool skips the same accounts. It is on by default at 98%, scoped by default to `*-official` accounts, treats a stale reading as its lower bound, and never blocks a window that publishes no reset time (`src/quota/quota-guard.js`, `src/routes/quota-guard.js`). Every threshold is yours to set: `quota-guard.json` under the data directory (5s mtime cache, hot reload), `MULTICC_QUOTA_GUARD*` environment overrides, and `GET`/`PUT /api/quota/guard`. The Provider page grows a 额度保护 card (switch, three thresholds, scope) that saves as you edit, mirrored in the App's provider sheet.
- **A refresh ladder that backs off instead of knocking forever** — one account had been retried every twelve minutes for thirteen days, and a three-day window produced 413 identical `claude -p ok` turns. Failures now back off exponentially to a six-hour ceiling, a run of failures — or a single explicit server-side rejection — parks the credential until the credential itself changes, and one expired token gets a small fixed budget of "is it due yet" questions and at most two real turns (`src/claude-auth/oauth-refresh.js`). Failures are classified (rejected / network / unknown) from redacted CLI output instead of being judged by exit code, and the ladder's state is readable through `refresh-health.js`. Claude usage now refreshes only when you ask it to.
- **The dsh lane works again** — dsh-base removed the synchronous `session.events` read, so the vendored runner threw "not iterable" *after* the answer had already streamed, turning every dsh turn into an error. The runner feature-detects `session.snapshotEvents(fromSeq)` and falls back to `ownEvents()`/`events`, and profiles re-provision themselves (`DSH_PROFILE_VERSION` 3). The web client no longer re-filters the server's `compatibleClis` through a stale whitelist, so dsh and grok keep their line dropdowns and no longer show "no usable route".
- **Chinese can be typed into the Air console search** — every keystroke rebuilt the whole console page, which silently ended the input-method composition, so pinyin never became characters. Rebuilds are now deferred while a composition is open and replayed once on `compositionend`, on the overview, the all-tasks and the mobile recent lists alike.
- **Smaller things** — the 服务与文档 group headers collapse and expand (with expand/collapse-all), and the App's remote screen gains a touch controller with direct and trackpad modes (slip-tolerant left-button drag, two-finger scroll, two-finger tap for right click, hold-then-drag in trackpad mode).

### Release tier

- Core grew to 337 entries. The new gates are the quota guard pair (`tests/test-quota-guard.js`, `tests/test-quota-guard-routes.js`), `tests/test-claude-refresh-park.js` (a fake CLI in a temp dir, no network), `tests/test-official-egress-per-account.js` and the App's `remote_touch_controller_test.dart`; none of them touches a real account or device.

## v2.7.1 — The v2.7.0 changes, cut again with a green release gate (2026-10-20)

`v2.7.0` published its tag but never produced release assets: the shared core
gate caught `tests/test-cli-switch-api.js` still assuming a fork stays a plain
fleet session, and that job blocks asset creation, so there is nothing to
install behind the tag. `v2.7.1` carries exactly the v2.7.0 changes below, with
the release gates fixed:

- **A fork is a task-bound room now** — task-first adopts every chat record onto
  the board, so the CLI-switch integration asserts the human-shaped fleet and
  workspace projections keep the adopted fork out (and their wire bounded),
  then disposes its card before the directory goes.
- **Handoff teardown follows the live board** — the session-bundle integration
  swept a `task_board.json` snapshot that can lag the Air producer, so a card
  adopted mid-teardown blocked the directory delete; it now sweeps
  `/api/air` until nothing is left to release.
- **The Air sync push test waits for its frames** — the delta/reset assertions
  read the socket immediately after `flush()`; they now give the pushed frame a
  bounded window instead of assuming one event-loop turn is enough.

## v2.7.0 — Air keeps one source of truth, and every request follows your proxy (2026-10-20)

### Highlights

- **Air has one producer and an incremental sync channel** — the `/api/air` snapshot used to be rebuilt per request from the task board, Git and ownership queries, and roughly seven of ten rounds still ended in a 304 after all that work. A single runtime now owns the data, publishes per-card deltas over a revisioned read index (`src/workspace/air-sync-runtime.js`, `src/workspace/air-read-index.js`, `src/workspace/air-card-cache.js`), and reconciles periodically as a safety net. Web and the App subscribe to the same event stream instead of polling the whole snapshot: the web gains `public/air-sync.js`, and the App's console, directories and task lists all read from a shared `AirSyncService`/`AirSyncStore`.
- **Every outbound request goes through your proxy** — MultiCC now installs a process-wide proxy from the explicit environment first and the macOS system settings otherwise (`src/network/global-proxy.js`, over Node's own `http.setGlobalProxyFromEnv`), so provider calls, updates and downloads stop bypassing a proxy the user configured; loopback addresses and the system exceptions list stay direct, keeping local CLI traffic on the machine.
- **Model requests get a real budget, and stalls recover instead of hanging** — the timeout only starts once an upstream inference request is admitted (never counting tool execution or queue waits), connection establishment and stream progress are watched separately via Node diagnostics channels, and a stalled or timed-out turn is recovered from the current attempt's evidence without being mislabelled as a user cancel (`src/chat/model-request-policy.js`, `src/providers/model-connect-watch.js`, `src/providers/model-stream-progress.js`, `src/chat/model-timeout-recovery.js`).
- **A new `pi` CLI lane** — `src/cli-adapters/pi.js` drives pi through a bundled router extension, with thinking levels and the same completion/error contracts as the other lanes.

## v2.6.4 — Uncommitted files are readable from the phone, and H.264 taps land where you aim (2026-10-19)

### Highlights

- **The uncommitted files of a main checkout open as a diff sheet on the phone** — tapping a dirty file in the Air workspace card shows that file's working-tree diff against HEAD (an untracked file reads as one whole addition), which is the mobile counterpart of the web directory page's "tap a filename to see the change". The list and the diff come from the same two endpoints the web uses (`/api/git/directory-status`, `/api/git/directory-file-diff`), and session worktrees stay filtered out server-side (`app/lib/widgets/air/air_dirty_files_sheet.dart`, `app/lib/services/session_service.dart`).
- **Remote-screen taps land where you aim on the H.264 channel** — the native decoder caps the decoded width at 1280 (1470×956 becomes 1280×832) while the agent reads pointer coordinates in encoded/logical points, so every click used to drift up-left; the App now scales the coordinate back into the encoded domain before sending it (`app/lib/services/remote_screen_h264.dart`).

### Internal

- `server.js` is back inside the 3000-line budget after the secret-tools wiring pushed it to 3002; the release gate that caught it (`test-source-line-budget`) is green again.

## v2.6.3 — A vault that reaches live sessions, a voice that learns its words (2026-10-18)

### Highlights

- **A secret added mid-session reaches the running CLI at the next turn** — a resident process fixes its environment at spawn, so the chat stream, the Claude Agent SDK lane and the codex app-server now recycle at the turn boundary when a vault entry changed (resuming the conversation), while never restarting when nothing changed and never refusing a turn that a background task is still holding. Vault names are now required to be real env identifiers (`[A-Za-z_][A-Za-z0-9_]*`) so an entry can actually be injected, with the old laxer names kept loadable/lookup-able so legacy entries can still be deleted or renamed instead of silently dropped (`src/secrets-vault.js`, `src/chat/chat-stream*.js`, `src/voice/host.js`).
- **Tool requests can carry a secret without ever printing it** — `{{secret:NAME}}` placeholders are resolved inside the request and the value is redacted from anything written back, so an API call can be described in a task without the key entering the transcript (`src/secret-tools.js`).
- **Voice learns the words it keeps getting wrong** — every correction (raw transcript → what the user actually sent) is diffed, and distinctive identifiers from the user's own messages become candidates; a fix only becomes an active hotword after being seen twice, and a pair is vetoed outright when it would rewrite normal prose (`src/voice/hotword-miner.js`, `hotword-learner.js`, `hotword-corrector.js`). The App gains a voice setup panel and composer that follow the same readiness report as the web.
- **A task can suggest its own directory, and the user still decides** — the attribution decision now carries a `directoryHint` suggestion; the client shows a card and only a tap calls the task-level relocate, never an automatic move (`src/task-shell/attribution-decisions.js`, `app/lib/services/task_directory_hint.dart`, `app/lib/widgets/task_directory_hint_prompt.dart`).
- **The Air console is rebuilt around ordering and to-dos** — manual task order, ignored "to-do" entries and the richer per-task cards land in the console on both web and App (`public/air.js`, `app/lib/widgets/air/air_console.dart`, `src/workspace/todo-ignores.js`).

### Release tier

- Core grew to 328 entries (279 deterministic, 26 isolated, 23 non-UI Flutter). Four vault tests were previously unclassified and are now pinned: three drive the turn-boundary recycle by injection (no spawn, no server) and one starts a real SDK child against a fake upstream; `tests/test-secret-tools.js` only uses an in-process 127.0.0.1:0 server and `.example.com` strings.

## v2.6.2 — Live model lists, a talking liveness pill, and HD remote screens (2026-10-18)

### Highlights

- **Model pickers read the CLI's own catalogue instead of a hardcoded table** — Command Code and Grok now list whatever `--list-models` / `models` reports, so a model that disappears upstream disappears from the picker, and a new one shows up without a release. Command Code's vendor grouping is carried through, the surrounding non-model chatter is ignored, and the headless-only section is dropped; an unauthenticated Grok list is served but never cached (`src/routes/commandcode-models.js`, `src/routes/grok-models.js`, `app/lib/services/live_model_catalog.dart`, `public/shared/models.js`). Both the run-config sheet and the App's session dialog share the same searchable menu (`app/lib/widgets/model_menu.dart`).
- **The liveness pill says what the turn is doing** — the per-lane turn timeline now exposes a stage (requesting / thinking / output / running tool) plus how long it has been silent, so the pill distinguishes "waiting on the model" from "stuck" instead of showing one opaque "Working". Lanes that never stream partials (codex-style) mark the stage imprecise rather than claiming a pure network wait (`src/chat/turn-timeline.js`, `src/liveness/runtime.js`, `app/lib/utils/session_status_helpers.dart`).
- **A deleted task stops pretending to reconnect** — when the session behind a task is gone, the App stops its reconnect loop and shows a "this task was deleted" notice instead of spinning on "Connecting…" forever (`app/lib/services/chat_service.dart`, `app/lib/widgets/chat_session_gone_banner.dart`).
- **Remote screen gets an HD/Smooth switch** — the phone can pick the H.264 live stream (sharper, lighter) or the compatibility RFB path with a local cursor, and the macOS agent's H.264 encoder was adjusted to match (`public/chat-remote-screen-h264.js`, `app/lib/services/platform_h264_decoder.dart`, `scripts/macos-agent/MultiCCAgentH264.swift`).
- **Session creation and the Air console fill in** — the create-session dialog picks up the live catalogues for CodeBuddy / Command Code / Grok with a filter, and the Air workspace card, task actions and mobile navigation gained the remaining detail views (`app/lib/widgets/create_session_dialog.dart`, `app/lib/widgets/air/air_workspace_card.dart`, `app/lib/widgets/air/air_task_actions.dart`).

### Release tier

- The reviewed core set grew to 318 entries (271 deterministic, 25 isolated, 22 non-UI Flutter) with `tests/test-commandcode-grok-models-route.js`: pure parsing of a captured `--list-models` output plus fake-CLI catalogues in a temp dir, no network and no real account.

## v2.6.1 — A to-do lens on tasks, the mobile directory tab, and hook fixes (2026-10-17)

### Highlights

- **The task list grows a "to do" lens** — a task can be marked as to-do by hand and filtered to that state, on the web task list and in the App's Air console alike; the same three state chips drive both surfaces, so a task marked on the phone reads the same on the desktop (`public/air-admin.js`, `app/lib/widgets/air_task_details.dart`, `app/lib/widgets/air_tasks_view.dart`).
- **Phones get the directory tab back** — the mobile bottom bar restores 工作目录 as its fourth entry and the directory home highlights it, instead of leaving "recent tasks" as the only way back to a project (`app/lib/widgets/air/air_mobile_shell.dart`, `public/air-mobile.js`).
- **A brand-new task no longer hides from the mobile recent list** — the mobile workspace request now carries the same recency ordering the desktop list uses, so a task created a second ago appears at the top instead of being pushed out by older ones (`src/workspace/air-routes.js`).
- **Hooks fired into a task session are no longer dropped silently** — an event action targeting a task now injects into that task's shell session (the shell runtime accepts the same injection the chat host does), and the chat header's hook button can open the rule it fired for editing (`src/events/actions.js`, `src/task-shell/runtime.js`, `public/chat-hooks.js`).
- **Artifacts stay attached to the turn that produced them** — retention now keeps a turn's artifact links together instead of letting a later cleanup orphan them, and the docs/task pages group them accordingly (`src/artifact-retention.js`, `public/task-artifacts.js`).
- **The Claude Agent SDK is pinned to 0.3.301** — the dependency is pinned rather than floated so a release build cannot pick up an upstream SDK revision that changed streaming behaviour (`package.json`).

## v2.6.0 — API-key accounts, per-plan Codex quota windows, and one-shot Esc (2026-10-16)

### Highlights

- **Keep several API keys per CLI and pick one per session** — CLIs that authenticate with a plain key rather than an OAuth login (Command Code, and OpenCode's own `opencode.ai` Zen/Go lines) can now hold a named list of accounts, and each session picks one per lane (`session.cliAccounts`). The key reaches only the spawned child — never the CLI's global files — so a session without a pick keeps the CLI's own login exactly as before (`src/cli-key-accounts.js`, `src/routes/cli-key-accounts.js`).
- **The Codex quota bar reads the real windows, not the slot names** — `chatgpt.com`'s usage endpoint names its windows `primary`/`secondary`, but which cycle each holds is plan-dependent (Plus puts the 5h window in primary; prolite has only a weekly one). The windows are now classified by their actual length into 5h / 1wk / 1m, and the same classifier drives both the turn-boundary poller and the click-to-refresh route so the passive and clicked bars can never disagree (`src/codex/rate-limit-windows.js`, `src/quota/quota-bar-view.js`).
- **A Claude OAuth 401 recovers without replaying the turn** — the host now stages the first authentication rejection, refreshes the credential, and re-runs the original handler; a successful stream is never cached, so neither the turn nor its tool calls replay (`src/claude-auth/proxy-recovery.js`).
- **Event triggers can spawn a fresh session** — a rule action gains `newSession` (dir / CLI / title) to create a new chat session per firing instead of reusing one, and the App's trigger screen follows (`src/events/rules.js`).
- **One Esc is one cancel, not a latched halt** — the macOS agent used to latch a halt that blocked every later computer-use call until a manual resume; a halt now clears when the interrupted operation ends (or at the next dispatch if nothing was in flight) (`scripts/macos-agent/MultiCCAgent.swift`).
- **The App's background-task board and hook editor grow up** — the task board renders richer per-task state, and the trigger/hook editor gains full create/edit/test coverage with matching tests (`app/lib/models/background_task_board.dart`, `app/lib/widgets/hook_list_view.dart`).

## v2.5.2 — Event triggers, a clearer re-login path, and a human-handoff README (2026-10-14)

### Highlights

- **Event triggers (hooks) turn "when X happens, do Y" into a rule** — a new events engine (`src/events/`) watches catalogued events (turn finished, task transition, schedule, push, …), evaluates rules against a fixed envelope, and runs actions (notify, dispatch, run a session turn). One shared form drives both entry points — the 🪝 button in a chat header (scoped to that session) and the **Triggers** tab in the schedule center (global or a specific session) — so the form, validation and "test" flow can't drift (`public/hook-editor.js`, `public/air-trigger-center.js`, `public/chat-hooks.js`).
- **The same triggers live in the App** — the schedule screen gains a **Trigger tasks** tab that mirrors the web trigger center: list global + per-session rules, create/edit in a bottom sheet, and test them (`app/lib/widgets/hook_list_view.dart`, `app/lib/services/event_trigger_service.dart`).
- **A 401 now tells you where to fix it** — an authentication failure points at the **model lines** panel to sign in again, and the panel grows a re-login button for official lines that were logged in from the terminal (`claude-official` / `codex-official`) and previously had no re-login entry at all (`0534b70b`, `24a1cc95`).
- **The macOS agent stops mistaking its own events for a human** — events the agent posts itself no longer count as human input, so an automation no longer pauses against itself during a drag or key hold (`scripts/macos-agent/MultiCCAgent.swift`).
- **README leads with the human-handoff workflow** — the intro and a new "Step in, then let the agent continue" section explain the assign → help-request → take-over → continue loop (with the platform support matrix), instead of burying it below the feature list (`README.md`, `README.zh.md`).
- **App icons are regenerated from the branding SVG** — the icon generator's background-strip regex still matched the old 1024 background rect and threw against the current 512-viewBox SVG, so it could not run at all; it now matches any `fill=url(#bg)` rect and every iOS/Android launcher slot is rasterised from the single agent-chips source again (`scripts/generate-app-icons.js`).

## v2.5.1 — Session doctor, faster chat search, and a run-config cleanup (2026-10-13)

### Highlights

- **The Session Doctor diagnoses a stuck chat for you** — a "diagnose" action spins up a small tool-using model agent (independent of any CLI session, running through the Aux HTTP target) that snapshots a misbehaving session, forms hypotheses, and confirms each with real evidence (`session_info`, `chat_tail`, log tails, `git status/log`, `ps/lsof`) before believing it. Read-only by default; an autofix mode makes the smallest reversible fix and re-checks. A confirmed-but-unsolvable case drafts a GitHub issue for you to submit — nothing is posted automatically (`src/doctor/*`, `public/chat-doctor.js`).
- **Chat search gets a slice runner and a bigger corpus** — the message corpus is rebuilt to index far more history, search runs in bounded slices instead of one full pass, and the runtime streams results so a large workspace stays responsive (`src/search/message-corpus.js`, `src/search/slice-runner.js`, `src/search/runtime.js`).
- **Run-config presets show their names** — the auto-route pill now prints the preset name it came from (matched against machine-saved presets by exact route-pool identity), and the picker keeps scroll position, accepts Enter inline for the preset name, and gains per-preset delete; IME submissions no longer misfire (`public/run-config.js`, `public/run-config.css`).
- **Egress-IP routing refines** — the egress allowlist policy is reworked to cover more provider shapes with clearer diagnostics (`src/providers/egress-ip.js`).
- **The openrouter-usage demo service is removed** — the MacroMicro-token demo page and its daily fetch job no longer ship; `.gitignore` and `whisper_vocab.json` housekeeping follow.

## v2.5.0 — Visible Codex sub-agents, native background progress, and mobile fleet control (2026-10-12)

### Highlights

- **Codex sub-agents show up as real tools** — `collabAgentToolCall` items are no longer invisible: the timeline now renders agent orchestration steps (spawn/wait/send-input/close-agent/follow-up) as `tool_start` … `tool_result` entries with per-agent states, so a turn that forks into sub-agents reads like the Bash/tool calls next to it (`src/cli-adapters/codex-exp.js`).
- **Native Codex background tasks report live progress** — a native background thread now streams its tool labels, running status and completion back instead of staying a black box; the CLI's own result delivery wakes the main Agent once, avoiding duplicate wake-ups (`src/cli-adapters/codex-background-events.cjs`, `src/chat/native-background-tasks.js`).
- **CLI switching stops recycling dead native sessions** — before reusing a remembered stream/cli session id, MultiCC probes the target CLI's real store (claude/claude-exp/opencode/composio layout), and a definitely-gone id is dropped on the spot. Reusing a pruned id used to make the CLI silently start a new session that the turn engine then rejected as `cli_resume_mismatch` (`src/cli/native-session-exists.js`, `src/cli-switch.js`).
- **The macOS agent lets you watch the room** — typed input from the human automatically suspends an ongoing automation with a visible countdown HUD, then resumes once you stop; automation now also supports drag gestures on one private event source (`scripts/macos-agent/MultiCCAgent.swift`).
- **Mobile fleet management lands in the App** — the Air task list grows a *switch server* entry that flips the whole App to another remembered host (reconnecting the shell, leaving server-side tasks untouched), and settings are reorganised into named panels with a back affordance; a new mobile Air shell/workspace renders the fleet for phones (`app/lib/widgets/air/air_mobile_shell.dart`, `app/lib/widgets/server_switch_dialog.dart`, `app/lib/screens/air_settings_screen.dart`).
- **Air gets a mobile layout and a setup nudge** — the web dashboard gains a phone-first navigation layout and a 3-step onboarding card (provider → account → project) that dismisses only when real work is configured (`public/air-mobile.js`, `public/air-navigation.js`, `public/air-onboarding.js`).
- **Desktop packages are verified before shipping** — a new after-pack hook (and a CI re-check after packaging) resolves every packaged server dependency inside the built Resources tree, so a staging that skipped `node_modules` no longer slips into the installer silently (`scripts/desktop-verify-resources.js`, `desktop/after-pack.js`).

## v2.4.3 — Compressed snapshots and fewer dead ends (2026-10-11)

### Highlights

- **API responses are gzipped** — `/api/*` JSON now honors `Accept-Encoding`, shrinking the payloads that hurt most on a tunneled phone connection: an `/api/air` snapshot drops from ~900KB to ~115KB and `/api/providers` from ~33KB to ~6KB, so one snapshot no longer saturates the tunnel while the run-config read/save queues behind it (`src/http/json-compression.js`). Streaming, SSE and already-encoded pass-throughs are untouched.
- **Local images with non-ASCII names render again** — markdown image paths are percent-encoded twice (renderer + query string), which made `![](/Users/…/中文.png)` 404. The download route now retries once with the escapes decoded when the literal path misses (`src/routes/file-transfer.js`), and the bundled `multicc-local-resource` skill documents the workaround for older servers.
- **Old Codex threads stop failing on strict upstreams** — a `web_search_call` recorded before the `queries` field existed made every replayed turn fail with a deterministic 422 ("missing field `queries`") on strict third-party Responses upstreams such as DeepSeek. The converter now fills `queries` from the recorded single query (`src/model-history-converter.js`).
- **Cached quota bars keep counting down** — a bar persisted by a server that predates the `|<window>` countdown half used to stick on the bare word "已重置" after its deadline passed; the renderer now reads the window back out of the label the token follows, and the same fix ships in the App with a frozen golden fixture (`public/quota-bar-view.js`, `app/lib/models/quota_bar_view.dart`).
- **The App's run-config sheet opens faster** — when the lane is already known, the session-runtime and provider-pool requests run in parallel instead of serially, halving the round trips a tunneled open used to pay (`app/lib/widgets/run_config/run_config_sheet.dart`).
- **CI stops tripping over its own scripts** — the Linux-agent workflow invokes `verify.sh` via `bash` so a lost exec bit can't red a release again (7db80b08), and the service-routes skeleton shimmer now animates `transform` instead of `background-position`, keeping every perpetual animation on compositor-only properties (`public/service-routes.css`).

## v2.4.2 — A Linux agent and quieter permissions (2026-10-09)

### Highlights

- **Remote control reaches Linux** — a first Linux desktop agent (`scripts/linux-agent`, a small C program over X11/XTest) drives the same human-assist remote screen on Linux hosts, with an Xvfb conformance suite in CI that runs whenever the agent source changes. The cross-platform contract is now written down in `docs/desktop-agent-protocol.md`.
- **Login terminals no longer need a git-friendly directory** — the interactive `codex login` / `claude auth login` terminal used to create a git worktree inside your session directory, which failed outright when that directory lives in a macOS protected location (Desktop/Documents/Downloads/iCloud) with a confusing "git cannot access this directory" error. Login terminals are now gitless and work under MultiCC's own `~/.multicc/login-workspaces/`, independent of where your sessions live.
- **Input monitoring is no longer a required permission** — the macOS agent no longer requests "Input Monitoring" (it only ever served the optional Esc halt; typing goes through Accessibility). Stopping local automation now uses the chat's existing ■ stop button, and Esc remains available as a bonus when you had already granted it.
- **Revoked official credentials stop burning retries** — when an official Claude account's credentials are revoked, the lane no longer retries the 401 forever; it parks the alias onto the specific dead account so the failure is visible and other accounts keep serving (f20888c6).
- **Remote-screen links open in place** — `#rs=control` links in chat no longer navigate away from the conversation (a `<base href="/">` quirk); they open the remote screen overlay in place, with right-click/⌘-click as the escape hatch to a real tab (`public/chat-remote-links.js`).
- **Battery and host power, visible in Air** — lid state, power source and battery telemetry from the host land in a dedicated Air panel (`public/air-battery.js`, `src/host-battery.js`), alongside the service-routes management page gaining its own UI.

## v2.4.1 — A crash fix and a sharper remote screen (2026-10-06)

### Highlights

- **Voice PCM alignment crash fixed** — a frame that was not a whole number of samples could crash the voice path; frames are now aligned before processing (5465d88e).
- **Region zoom stays sharp on the remote screen** — a box-zoomed area is now cropped from the source capture before compression instead of enlarging the already-compressed stream, so the enlarged region keeps its original detail (`src/remote-screen-rfb-bridge.js`, agent-side capture changes).
- **#rs deep links land in the App** — human-assist remote-screen links now route natively in the App (skill v1.3.0), and the browser keeps running in the background while reusing the account profile you already signed into.
- **iOS keeps moving toward the store** — a new demo mode (an in-process loopback server with demo data) lets the App pass review without any real host, and the App Store workflow produces an unsigned archive when signing secrets are not configured.

## v2.4.0 — Local speech recognition that installs itself (2026-10-05)

### Highlights

- **One-click local ASR models** — the voice settings panel grows a "Local model" group with a live progress bar: one click downloads the SenseVoice weights (~229MB) and the silero VAD, so on-device dictation no longer requires a shell. Progress and failures ride on `GET /api/settings/voice`, and a stuck download can be cancelled or retried in place (`POST /api/settings/voice/asr-model`).
- **First-boot background download** — on a machine that has never held the weights, the server fetches them in the background eight seconds after boot (unref'd, re-checking every gate), so local ASR is simply ready the first time you reach for the microphone. Set `ASR_LOCAL_AUTO_DOWNLOAD=off` to opt out.
- **Machines that cannot load the addon are told so up front** — the panel now probes whether the sherpa-onnx native addon can actually load before offering anything; unsupported machines show a plain explanation instead of a download button that would fetch 229MB of weights the process could never use, and the boot hook skips them too.
- **The offline script ships in the box** — `scripts/setup-local-asr.sh` is now staged into the standalone bundle (`app-server/scripts/`), with a sanity-gate assertion in the bundle builder, so an air-gapped install can still pull the models through a mirror of your choosing.

## v2.3.2 — Quieter turns, one place for notifications (2026-10-04)

### Highlights

- **One "Notifications & announcements" panel** — voice announcements, task reminders and system push used to live in three different places (an Air boolean, the chat frame's own read-aloud toggle, and the console push page); they are now configured from a single panel on the brand row, and the standalone chat page got a proper task-notification controller to match.
- **A per-turn model timeline** — chat frames can now show the spans of a turn that are not tool execution (request in flight, thinking, streaming) instead of a flat "running" state, so you can see what the model is actually doing.
- **Consistent status presentation across surfaces** — the App's dashboard cards, chat header, tool cards and Air task rows now share one status/presentation layer (with decluttering of the dashboard), instead of each widget hard-coding its own wording and colors.
- **Housekeeping** — notify-preferences, session-git routes, status presentation and turn-timeline all gained their own tests; the human-assist and secrets skills were updated in-tree.

## v2.3.1 — A smoother remote screen (2026-10-04)

### Highlights

- **Smooth mode uses ~30× less bandwidth** — the RFB stream now captures at half resolution and trims each frame to a 32px column band, so cursor-move frames drop from ~247KB to ~3KB; the perceived stutter that looked like a stalled stream was really the old frames saturating the link.
- **Region zoom instead of squinting** — a new ⛶ button on the remote screen switches to box-select zoom (pick a rectangle to enlarge) on both the chat page and the App, instead of only pinch/full-image scaling.
- **The "right-click" button works in smooth mode** — it used to be a dead button whenever the RFB stream was live; now the capture layer routes the next tap as a right click, and the App maps a long press to right-click as well.
- **Zoom taps land where you aimed** — taps in the enlarged view were offset because the HTTP path speaks CSS points while the zoom tap sent framebuffer pixels (2× apart after the half-resolution switch); the tap is now normalized against the logical screen width. The bundled noVNC client also gets its view-only and viewport-scaling flags set the way it actually reads them, so portrait phones no longer show a cropped, input-forwarding "view-only" stream.

## v2.3.0 — See and drive the Mac from the chat (2026-10-04)

### Highlights

- **Remote screen in the chat page and the App** — a new 🖥 Screen overlay shows the Mac's main display and lets you click, drag, scroll and type on it without leaving the conversation. It needs no VNC or RustDesk install: it rides on the screen-capture and input permissions the MultiCC Agent already holds (`src/remote-screen.js`). A JPEG polling path always works, and a smooth mode streams through a minimal RFB server embedded in the Agent plus the bundled noVNC client (`public/vendor/novnc`), falling back to polling if the stream drops. The Flutter App has its own native RFB client with pinch-to-zoom.
- **Annotate a frozen frame to act on it** — freeze one frame of the remote screen into the annotator and every mark becomes an action the moment you draw it: a point clicks, a box clicks its centre, an arrow drags, and "re-capture" refreshes the picture in place. The same realtime relay (`/api/annotation-live`) can forward marks on any screenshot to a local webhook configured in `~/.multicc/annotation-live.json`, so new automation targets plug in with one config line.
- **Android push via FCM, iOS push via Bark devices** — the Android App can register for Firebase Cloud Messaging (optional: builds without Firebase config simply skip it), with task notifications rendered natively. Bark devices can be managed from the Air settings panel and the App. FCM credentials stay on the server, and missing credentials disable only FCM, never the other push channels.
- **Several official accounts per vendor, kept fresh** — signed-in Claude accounts now refresh their OAuth tokens through the claude CLI itself, each with its own config dir, so accounts no longer log each other out. The accounts panel notices the login your CLI already holds and offers to sign in here too, without copying the single-use refresh token. When a vendor has two or more accounts, a slow sweeper records each account's usage windows so Auto can tell which one still has headroom.
- **Resume guard for every resume-capable CLI lane** — zcode, kimi, codebuddy, qoder and dsh native sessions that grow past 10MB are moved to a MultiCC archive (never deleted) before a resume, the same contract the codex rollout guard already enforced, so an oversized native history can no longer stall startup. Auto Provider also stops resetting a session's current route when a handoff merely clones an unchanged policy.

## v2.2.3 — One run-config dialog instead of three (2026-10-01)

### Highlights

- **A single "run config" capsule replaces the three separate CLI / model / effort buttons** — picking a lane, CLI and model used to take two passes (choose the CLI in the task bar, then choose it again inside the Auto Provider editor); the new `public/run-config.js` dialog shows both the fixed-lane and auto-pick-pool modes in one place and reuses the provider catalog and AI-config logic as pure functions instead of duplicating them. The old `air-task-settings.js` three-step form is gone.
- **Voice input is a shared composer module** — streaming dictation (with the floating refine HUD) and the legacy one-shot recording path were extracted out of `chat-composer.js` into `public/voice-composer.js`, so the Chat page and the Air directory's quick-task composer now share one implementation instead of two copies drifting apart.
- **Codex per-turn usage accounting** — `src/codex/usage.js` gained a `perTurn` mode for the app-server adapter, which already sums request-level usage updates itself; only `codex exec`'s cumulative thread snapshot still needs the old baseline-diffing path.
- **Chat history framing and finalize-plan fixes** — `src/chat/history-frame-budget.js`, `finalize-plan.js` and `finalize-host.js` picked up edge-case fixes alongside broader i18n coverage in `public/i18n.js` and `public/i18n-catalog.js`.

## v2.2.2 — Auto Provider knows what each model costs (2026-10-01)

### Highlights

- **A built-in per-model price table** — the Auto Provider router can now compare candidate lanes by cost before picking one. The table follows the public models.dev catalog (~225 providers, ~8300 models) and answers synchronously from local copies: a refreshed cache first, an OpenCode cache if one is already on disk, and a shipped first-party seed as the offline fallback — never a network round trip inside a turn.
- **`/api/pricing/*` read endpoints** — status, bulk lookup (up to 50 model ids), an awaited refresh, and search, so the chat and manage UIs can show why one lane is cheaper than another.
- **The Auto Provider editor shows pricing** — the web editor and the App's AI configuration sheet display per-model input/output (and cache) prices next to the candidates, and the router's cost reasoning is visible instead of implicit.
- **Classify, composer and notification copy updates** — the classify state machine and vocab, the message composer and the push notification copy were tightened alongside, with the App's admission notes, classify bar and session status helpers following the same contracts.

## v2.2.1 — English by default outside Chinese locales (2026-09-30)

### Highlights

- **The Web UI and desktop shell now default to English outside Chinese locales** — interface language resolves in three stages: your explicit choice wins, otherwise the system locale decides, falling back to English when it is not Chinese. Chinese locales keep Chinese as before, and every page gained a language switcher so the choice is always one click away. The terminal page and the task board were fully wired into i18n along the way. (The Flutter app still defaults to Chinese; its switch is tracked separately.)
- **The session dashboard is gone** — the standalone dashboard web page, the App screen and its API were removed entirely; the Air view and the task board remain the way to watch sessions. If you linked to the old dashboard, those links now lead nowhere by design.
- **macOS lid-closed mode keeps the desktop alive with the backlights off** — the Agent can keep working on a lid-closed Mac without waking the displays, and enabling lid mode now walks you through the desktop permissions it needs instead of failing silently. Installer source hashing no longer depends on the Perl locale.

## v2.2.0 — Auto-commit that fires even when no page is watching (2026-09-29)

### Highlights

- **Auto-commit moved server-side** — a finished turn now commits and merges back to the base branch from the server's turn engine, so turns that end while no chat page is connected (closed laptop, evicted Air frame, app in the background) are merged too instead of piling up in the worktree until the next online turn. Results land in the conversation as transient system messages.
- **The per-turn auto-commit checkbox is gone** — the little checkbox under the last user message could never cover offline turns by design, so the session-level header toggle is now the single control (Web header and App menu alike), defaulting to on as before.
- **Planned tasks can be deleted again** — a task whose workspace was never materialized (no turn ever ran) refused deletion with `task_workspace_unverifiable`, which also blocked deleting its directory. A never-created branch now reads as "nothing to lose"; a missing checkout with a surviving branch keeps the old conservative refusal.

## v2.1.6 — A settings drawer that stays tidy, and unlock checks that do not nag (2026-09-28)

### Highlights

- **The settings drawer is a two-level cascade** — the Air settings panel groups related options under sections instead of one long flat list, so host power, tunnel, update and account settings are each one click away instead of a scroll away.
- **The uncommitted-files pill opens its list** — the main checkout's "N uncommitted files" capsule is now clickable and shows the actual file list with a diff on demand, instead of being a static count.
- **Unlock access is probed instead of assumed** — the macOS Agent auto-unlock gained a bounded readiness probe (an explicit check, or saving a password, may show the system sheet while the screen is unlocked). The old `privileged-helper` was removed and its routes were folded into the host power surface, with a probe that never returns credentials and stays inside the web client's request timeout.
- **The main repo's shared `data/` is ignored** — root `data/` is local shared data and no longer a candidate for the git watch.

### Release integrity

- The paint budget now registers the admin-stats marquee keyframe (it only runs while the label overflows, pauses on hover/focus and drops under reduced-motion), keeping the CI gate green.

## v2.1.5 — Task runs folded into the board, and reminders that know you're away (2026-09-27)

### Highlights

- **Task runs live under the task board now** — the separate `task-run` module (store, host, recovery, cleanup, provider bridge, production) was folded into the board's ownership, deleting thousands of lines of duplicated lifecycle. The public surface you rely on — running a task, watching its progress, cancelling it — is unchanged, but there is one place that owns task state instead of two.
- **The directory card got a Git history browser** — a shared `git-manager` component shows commit history right in the Air directory card, with patches fetched only on demand and repository text always inserted as text.
- **Reminders know whether anyone is looking** — a shared user-presence probe (page visible and touched within the last five minutes) is the single answer both the task reminders and the chat notifications read, so they never disagree about whether to narrate. Several reminders stack into a fan-out deck with a count badge (errors first), each card with its own open/dismiss.
- **A directory's schedules are one click away** — the directory overview gains a "schedules for this directory" entry that filters the global cron rules by the directory you are looking at, as a page-internal dialog (bottom sheet on phones).
- **The Sakura Frp tunnel installer is gone** — the tunnel surface ships without the bundled Sakura installer; the tunnel API is unchanged and manual/third-party installers keep working.

### Release integrity

- The runtime write inventory was trimmed to the surviving write roots, keeping the governance assertion green in CI's deterministic stage.

## v2.1.4 — One-click upgrades from the web, and a Mac that stays awake when asked (2026-09-27)

### Highlights

- **The upgrade button now runs the real installer** — the web UI's update path stops pointing at an in-package re-pack; it fetches `install.sh` from the target tag and runs it against the existing install directory, so an upgrade is byte-for-byte the same flow as a first install (stop, back up, replace, carry port/token across, start). A git checkout still uses `./multicc update`.
- **Keep the machine awake while a task runs** — an opt-in runtime switch (global settings) holds a `caffeinate` assertion so the display and the lock screen do not come up mid-task; the assertion is released automatically when the server exits, so no orphan process keeps the screen on forever.
- **The unlock password stays in the login keychain** — the optional auto-unlock password for the MultiCC Agent is written to the macOS login keychain only, never through the vault and never through an LLM.
- **A directory's artifacts got their own page** — the directory overview's artifact list now opens as a dedicated page (same data as the overview grid), with its own refresh, its own pinned and permanent toggles, and an App counterpart.
- **The macOS Agent grew a native companion** — the MultiCCAgent framework now carries its own keep-awake and unlock-password plumbing, so the desktop client can keep the screen on and unlock without shelling out through a fragile path.

### Release integrity

- The runtime write inventory is complete again — the human-assist screenshot root was registered as ephemeral, which clears the governance assertion that had been red in CI's deterministic stage since 2026-09-25. The release core gate itself was never affected (it does not run that tier), which is why the release went out while CI was red.

## v2.1.3 — Terminals you can actually work in, and screenshots you can point at (2026-09-26)

### Highlights

- **Point at a screenshot instead of describing it** — a remote assist screenshot can be annotated in the web lightbox or in the App's annotation page: points, boxes and arrows with notes, serialized into a text block the agent reads. The block is byte-identical across the web editor, the App and the agent-side contract, so an annotation made on either end arrives with the same meaning. Screenshots are swept after 7 days per file, emptied session directories are dropped, and symlinks are left alone.
- **The terminal page became a workspace** — an info bar names the cwd, worktree, branch and the provider·model the terminal runs on, with switching between terminals in the same directory. Sessions gain find, font zoom and shortcuts, and a reconnect or a return to the page replays the screen instead of doubling the scrollback.
- **Every terminal row says whether it is still usable** — a status dot, how long it has been idle, rename and copy id, plus two repairs: delete (behind a second confirmation) and restart, which also heals a terminal whose managed route has died.
- **New terminals are configured the way chat is** — pick the CLI first, then Provider and model, in the same dialog the chat composer uses.
- **Entering a terminal no longer returns 409** — the managed route for a terminal session now carries the capability token.
- **The CLI catalog is two layers** — family × scenario, with derived lanes. `claude-exp` is Claude and `codex-exp` is Codex again, and one-shot lanes left the chat picker.
- **Deleting a referenced provider shows what references it** — a structured list of the sessions and configurations involved, with an explicit force delete, instead of a refusal with nothing to act on.
- **The Air directory overview is five operational stat cards** — each one a quick filter. Active counts what is actually running rather than the unarchived backlog.
- **The pending-answer bubble can be dragged**, and there is a rebase button next to merge.

### Release integrity

- The reviewed core set was re-audited and the tier manifest is complete again: the three human-assist annotation tests are registered as core, and the release core assertion — red on main since `tests/test-global-lane-tier-alias.js` was registered without moving it — is back in step with the manifest.
- The monitor-admission core tests no longer race the CLI child they spawn: three of them probed the background hold with a fixed 500ms window, which a loaded machine misses while the child is still starting, so they failed a turn that was in fact held correctly. They now wait for the child's own output before asking whether the turn settled. The file was red on main — 5 of 17 failing on a clean checkout — before this release.

## v2.1.2 — Upgrading from an installation the installer cannot see (2026-09-26)

### Highlights

- **An older installation that is not at the install path is found instead of ignored** — installers from before the standalone package put MultiCC wherever they were run from (`$PWD/MultiCC`), while this release installs to a fixed `~/MultiCC`, so the installation holding a user's history is routinely somewhere else entirely. The installer now looks where that installation can be evidenced — the directory the login service starts MultiCC from, and the directory this run was started in — and reports it.
- **`--adopt-data <path>` brings the old data across** — sessions, chat history, task databases, memories and provider settings are copied into the new per-user data directory, and the old installation is left exactly as it was: not stopped, not renamed, not upgraded, its own token and port untouched.
- **Nothing is copied from a directory the user did not name without an answer** — an installation the installer found on its own is reported and left alone; the copy happens only when the user names the path, confirms the question, or passes `--yes`. Where there is no terminal to ask on, the answer is the one that changes nothing, on both platforms.
- **Windows has the same two paths** — `-AdoptData` and the same "found it, left it alone" report, with the copy verified against a real PowerShell run.

### Installer

- In-place upgrades of a pre-standalone installation (data root inside the package root) are unchanged: the old directory is stopped and kept as a backup, and its data is brought across.
- The Windows data list and the POSIX one are still identical name-for-name, and both installers derive the destination from `multicc config path` rather than a hard-coded per-user path.

## Unreleased

### Improvements and fixes

- **A half-installed macOS Agent now repairs itself** — the installer staged the prebuilt agent through `mktemp` (0600) and `cp`, which keeps an existing destination's mode, so a machine that used the packaged binary got the agent installed *without its executable bit*: launchd could never start it, every request failed, and automatic unlock reported "check access" no matter how often the user clicked. Installing now sets the mode explicitly and accepts a prebuilt whose mode was lost in transit (instead of falling back to a local build that needs the Xcode command line tools), the startup provisioning step treats a non-executable binary or a missing client symlink as "install it again" rather than "up to date", and after installing it pings the agent and warns when it is not answering. The unlock probe now separates "no executable bit" / "not installed" / "agent too old" from a plain failed check, so the panel says to restart MultiCC — which repairs it — instead of offering a button that cannot help.

## v2.1.0 — Smarter routing, full-history search, and one unified Air console (2026-09-25)

### Highlights

- **Difficulty-aware Auto Provider routing** — Auto pools can keep a fixed failover order or route each message by difficulty. Jev evaluates the request before admission and sends simple work to economical models while reserving stronger models for complex work. Vercel AI Gateway, OpenRouter, TypeSafe, and custom HTTPS endpoints are supported. Keys remain in the local secrets vault, route decisions are visible in chat, and unavailable or uncertain evaluations follow a configurable safe fallback.
- **Search the conversation, not just the task title** — Air can search task metadata and the full text of chat history, with ranked and highlighted snippets. A derived FTS index warms incrementally without blocking startup, updates after live turns, and also gives automatic task attribution stronger retrieval evidence.
- **The Control Center is now fully native in Air** — provider management, official-account switching, relay sharing, ZCode/Kimi native login, workspace hibernation, orphan reconciliation, ignored-file audit, schedules, memory, voice, secrets, and host operations now live in the Air shell. Existing `/manage` and `/manage.html` bookmarks redirect to the corresponding Air view.
- **Faster, safer long-running sessions** — Codex app-server sessions join Claude in a bounded resident-process pool, preserving native continuity while avoiding unbounded idle processes. Workspace leases serialize writers, restore hibernated worktrees before delivery, and keep active or queued turns from being reclaimed.
- **Durable task-first dispatch** — `route_task` and `dispatch_master` can create an independent task and its execution session atomically through `new_task`, with idempotent creation and delivery receipts. Existing dispatch-to-session calls remain supported.

### Air, Web, and App improvements

- Added full-history versus task-only search scopes, quick directory switching, drag-to-reorder directories, and server-persisted ordering.
- Missing coding CLIs can now be installed directly from the CLI update panel; model pickers refresh their Claude and Codex catalogs more reliably.
- Task rows now show when a worktree has uncommitted changes or commits still waiting to merge.
- Auto Provider editors on Web and App now suggest local Claude models for provider lines without their own catalog, while retaining a custom-model escape hatch.
- Provider quota and balance bars now behave consistently across Web and App, including relayed and experimental CLI families, cached last-known-good readings, provider switches, and expired reset windows.
- Per-message token usage now presents main and separately routed sub-agent usage consistently on Web and App.
- Task deletion failures now name the tasks retaining a conversation and no longer leave cards stuck in a permanent “deleting” state.
- English README screenshots are generated from a deterministic mocked fixture.

### Reliability and orchestration

- Release qualification is now explicit and auditable: every test file is classified as core, flow-impacting, or other; stable releases require the exact core manifest plus a pristine standalone installation test, while broader UI, live, CDP, and optional-flow suites remain available without blocking a release.
- Resident background and sub-agent work may finish after the main reply without being rejected as stale proxy traffic.
- Monitor admission, process-close handling, watchdog recovery, queued-delivery reporting, and workspace backpressure were tightened so long-running work is not mistaken for completion.
- A terminal turn ledger now runs in shadow mode, recording Claude/Codex hook evidence for diagnostics without taking over lifecycle decisions.
- Provider routing rejects mismatched or stale capabilities more precisely and preserves retryable backpressure without consuming delivery budgets.
- Task-history retention, stale task-run recovery, and worktree capacity reclamation received additional safeguards.
- **Upgrade-time cleanup of cron fan-out residue** — `./multicc update` archives the per-firing duplicate tasks that releases ≤ 2.0.2 left on the board. The cleanup runs once per data directory, reports its count, and never blocks readiness.
- Updated the bundled Claude Agent SDK from 0.3.278 to 0.3.280.

### macOS onboarding

- **`computer-use` → `multicc-computer-use`** — the bundled GUI-automation skill now drives the optional MultiCC Agent through one shared Accessibility and Screen Recording grant across every CLI, provider, and `-p` session. It adds element-level see/click/set/press actions, an Esc emergency stop, a one-session lease, locked-screen refusal, automatic install/update, and a fallback path when the agent is absent.
- The installer now verifies that Git actually works. It distinguishes the `/usr/bin/git` Command Line Tools shim from a real Homebrew, MacPorts, Xcode, or git-scm installation.
- When Git is unavailable, Air can open the macOS Command Line Tools installer directly.
- Full Disk Access errors now offer a one-click jump to the correct System Settings pane and identify the exact app or executable that needs permission.
- The optional lid-sleep helper is narrowly scoped to `pmset -a disablesleep`, validates its sudoers entry before installation, and still falls back to the normal administrator prompt.
- Desktop builds now enable the hardened runtime, include the Electron/Node entitlements it requires, and declare usage descriptions for Desktop, Documents, Downloads, removable volumes, and network volumes.

### Compatibility

- **No intended REST API or persisted task/provider format break.** Existing ordered Auto Provider pools continue to work unchanged; difficulty routing is opt-in.
- The old `/manage` document and its private frontend modules were removed. `/manage` and `/manage.html?view=…` bookmarks redirect to Air, but custom tooling that imported legacy `public/manage-*.js` assets must move to supported APIs or Air panels.
- MultiCC still ships its own Node runtime, but **a working Git installation is required at runtime** because every coding session owns a Git worktree. The installer continues when Git is missing and prints the exact remediation.
- Full-history search creates a rebuildable derived SQLite index; chat history remains authoritative and no manual migration is required.
- Jev makes an external evaluation request only when difficulty routing is enabled. Its API key stays in the local vault, and evaluation failure never drops the user message.
- The Flutter app advances to `2.29.15+133`. Node.js remains `>=22.16`; existing desktop and standalone platform floors are unchanged.

## v2.0.1 — Task attribution you can see and steer (2026-09-19)

### Highlights

- **Task attribution ladder** — every incoming message is matched to a task through an escalating chain of evidence, and each decision is written to a durable journal you can audit. When a message references another task's history, the rejection now names the task it pointed at.
- **Attribution controls in chat** — accept or reject the AI Assistant's suggestion inline, re-attribute a whole turn by hand, or split it into a durable independent continuation that keeps its own task.
- **Input target** — the full-history index shows and switches which task your next message will land in (the ◎ marker); in-flight turns stay durably queued instead of being dropped.
- **Air task pins** — pin up to five tasks for one-tap access: the header tab row on desktop, the sidebar top on mobile and in the app.

### Improvements and fixes

- **Battery guard** — a new in-process guard can sleep the host when running on battery below a threshold, opt-in alongside the lid-closed-running setting, and stays latched until AC power or a manual rearm.
- **Bundled computer-use skills** — `computer-use` and `computer-use-permissions` ship as preset skills. Bundled skill install no longer wipes a same-named, unversioned user skill.
- **Task graph** — batch ranges, explicit relations, and visible source edges make the relationship network easier to read.
- **Air console polish** — sidebar boxed groups in two columns with a foldable 常用设置; the line capsule shows the provider name with a marquee; "谁在等我" now lists only actionable tasks; the directory Git card offers one-click push for unpushed commits.
- **Performance and durability** — ETag/304 conditional polling, `cursorVersion`-gated conditional writes, a receipt-index rowid watermark, and `sessionId`→task / `taskId`→link indexes reduce redundant work and keep state consistent across reconnects.

### Compatibility

- No API or data-format changes. Existing provider configurations, relay shares and imported Fleets keep working without migration. The Android and iOS packages advance to `2.29.14+127` so they upgrade the previous stable build in place.

## v2.0.0 — The Air release (2026-09-16)

### Highlights

- **The Air console is the main interface** — `/` and `/manage` now both redirect to `/air`, making the task-first surface the single entry point. Tasks, not roles, are the unit of work.
- **First-run setup guidance** — new users land on `/air` and are walked through a setup card: prepare a model (import a provider or use a CLI's own login), then configure the AI Assistant. The AI Assistant is a core service — a lightweight flash-tier model is enough.
- **AI Assistant (aux) console page** — model settings and run records for the intent-classification / task-attribution / auto-advance service, in the Air console under Settings › AI & execution.
- **Native task graph and memory graph** — `view=taskgraph` renders the task relationship network (parent/child, grouping, merges, shell links); `view=memory` renders the cross-task memory network.
- **The new-task composer remembers your last runtime** — the most recently used CLI, line, and model (`lastRuntime`) are pre-filled on the next task.
- **Provider switches broadcast instantly** — the chat page's quota bar updates as soon as the line changes, no reload needed.
- **Scheduled tasks bind to fixed Air tasks** — cron-style recurring work keeps its task, session, and context across runs; task delivery is sectioned and drag-orderable.

### Improvements and fixes

- **SakuraFrp tunnel monitoring** — launcher detection, diagnostics, and `frpc` fallback join Tailscale Funnel and 花生壳 as the third built-in public-tunnel option.
- **Share links open the chat page directly** — recipients of a password-protected snapshot land in the conversation, not an index page.
- **README fully revised for 2.0** — task-first Quick Start, the Air console section, eight-CLI feature list, and operational screenshots captured in the docker test environment.
- **Desktop releases stay in lock-step with the main tag** — the desktop packaging flow was hardened so the five desktop artifacts publish automatically with the main release.

### Compatibility

- No API or data-format changes. Existing provider configurations, relay shares and imported Fleets keep working without migration.

## v1.7.0 — The Air console, and a light native client

### Highlights

- **The Air console replaces the old control pages** — `/air` is one light surface for directories, tasks, sessions, schedules and host operations, on a pale blue-white canvas with hairline borders and a single ice-blue accent. The console opens as an overlay, the task band switches scope, `⌘K` searches both directories and tasks, and the manage sidebar's host-ops region is available without leaving the page.
- **The Flutter client is re-skinned onto the same palette** — the native Android/iOS app now reads from one `AppColors` token set that mirrors `public/air.css`, including the light launch screens, the dashboard accents, and a drawer that carries the Air sidebar's blue-white wash instead of the old dark surface.
- **Tasks, not roles, are the unit of work** — the fixed-role session UI is retired. Tasks are created against a directory, draw a durable workspace admission before any CLI starts, carry task-scoped artifacts in the chat sidebar, and expose provider routing metadata without exposing credentials.
- **A tighter mobile header** — on phones the page header is a title area rather than a second navigation bar: the breadcrumb moves into the drawer, the state summary reads on the title's line (falling back to its own line rather than truncating the title), and the refresh control returns to the tool row.

### Fixes

- **Provider identity is unified** — official providers and global account switching go through one routing path, relay (borrowed) providers report pass-through usage, and context provenance is visible in the usage details.
- **AI configuration changes are deferred** until they can be applied, and the conversation width is adjustable, so editing configuration no longer interrupts a running turn.
- **Task cleanup is complete** — every task type can be archived and permanently deleted, and the manage task panel is now a module-grouped list with status filter chips and a quick-create composer.

### Compatibility

- No API or data-format changes. Existing provider configurations, relay shares and imported Fleets keep working without migration. The Android package advances to `2.29.13+126` so it can upgrade the previous stable APK in place; the iOS package is `2.29.13+126` as well.

## v1.6.4 — Automatic provider failover and interactive external Fleets

### Highlights

- **Safe automatic provider failover** — when a provider attempt fails on a retryable upstream condition, MultiCC now falls back to the next healthy candidate instead of surfacing the failure. Each failover attempt is bound to its own candidate model, so a retry never inherits the previous candidate's model and lands on a mismatched endpoint.
- **Fenced provider attempts** — every turn resolves a concrete provider attempt behind an explicit fence, giving each attempt its own routing token, home directory and proxy policy. Attribution and quota accounting stay correct across retries and failovers.
- **Fully interactive imported Fleets** — an imported external Fleet is no longer a read-only card. Its sessions can be opened and driven, and the memo and Git views are reused for external Fleets so remote work is inspected with the same surfaces as local work.
- **Installable Android release artifact** — the signed Android package advances to `2.29.10+122`, so it can upgrade the prior stable APK instead of being rejected as the same Android version.

### Fixes

- **Provider-producer and persisted-delivery wedge (P0 x3)** — cancelling a proxied turn could leave the in-memory producer count undrained, wedging every later attempt of that session on `PROVIDER_PRODUCER_NOT_DRAINED` until a server restart, while the outbox retry blindly acknowledged a persisted-but-never-executed message. Cancel now force-releases the session's main producer accounting, an orphaned producer is force-drained past a stale grace with a `provider_producer_force_drained` audit event, and a per-delivery handoff probe keeps "persisted" from being mistaken for "delivered".
- **Active agents self-sync their worktrees** — an agent working in its own worktree can align with the base branch without waiting for an external sync that skips active sessions.
- **Official Android signer validation** — the release pipeline verifies the APK against the pinned official signing key, surfaces the actual signer digest on mismatch, and parses `apksigner` output across build-tools 36 and 37 formats.

### Compatibility

- No API or data-format changes. Existing provider configurations, relay shares and imported Fleets keep working without migration.

## v1.6.3 — Secure LAN access, Official OAuth relay, and cross-instance Fleet sharing

### Highlights

- **Password-gated LAN access by default** — normal installations now listen on the IPv4 LAN automatically when the installer-generated `ACCESS_TOKEN` is present. Direct HTTP and WebSocket peers are limited to private, loopback, and Tailscale networks; public access still goes through Tailscale Funnel or another explicitly configured reverse proxy.
- **Reliable LAN address discovery** — MultiCC prefers physical Wi-Fi/Ethernet addresses, filters VPN, Docker, bridge, and Tailscale virtual adapters, and reports every usable LAN URL instead of advertising the first arbitrary interface.
- **Actionable installation diagnostics** — the installer reports when LAN binding is explicitly disabled or no physical IPv4 adapter is available, and points to host-firewall and Wi-Fi client-isolation checks when the service is listening but another device still cannot connect.
- **Official Codex OAuth relay** — relay sharing can use the host's current ChatGPT/Codex OAuth session without exporting access or refresh tokens. The host owns token refresh, account selection, upstream requests, and fail-closed login-expiry handling.
- **Cross-instance Fleet sharing** — one instance can issue a password-protected, bounded share capability for a Fleet, and another MultiCC instance imports it as a read-only metadata snapshot over loopback or the LAN. Imported Fleets never enter local directories or the Git/worktree lifecycle.
- **Installable Android release artifact** — the signed Android package advances to `2.29.9+121`, so it can upgrade the prior stable APK instead of being rejected as the same Android version.

### Security and compatibility

- Explicit `HOST` / `MULTICC_ALLOW_REMOTE` settings remain authoritative; `HOST=127.0.0.1` or `MULTICC_ALLOW_REMOTE=0` keeps a loopback-only installation.
- Existing API-key and non-official relay providers retain their previous paths and authentication contracts.
- Automatic LAN mode does not create router port forwarding, change the system firewall, or expose a public tunnel.

## v1.6.1 — Task-bound sessions, scheduled messages, and signed APK releases

### Highlights

- **Task board with bound chat sessions** — every task now owns a dedicated 1:1 hidden chat session. Open a task to see its live transcript, send follow-ups, cancel runs, and clean up worktrees. Tasks carry stable short codes (`#CODE`) and archived tasks release their bound sessions.
- **Scheduled messages** — queue messages into a session FIFO and review them in a floating dock before they are sent.
- **Signed APK distribution** — Android APKs are built on demand and attached to GitHub Releases, signed with the project release key. The `/manage` APK area prefers a local `public/multicc.apk` and falls back to the exact release asset for the server's package version.
- **Relay sharing for remote access** — generate provider-scoped relay links and pick addresses from `/manage`; each link has independent credentials, usage records and revocation.
- **Hibernate idle task worktrees** — idle task-bound chat worktrees are automatically hibernated to free system resources.
- **Voice task announcements** — voice mode announces the identity of completed tasks so you can stay hands-free.
- **Dynamic Claude model list** — the Claude model picker is populated from your local Claude CLI bundle and cached for one day.

### Improvements and fixes

- Task-run failures are now visible with bounded automatic retry and clearer wrapper exit / compile-input streams.
- Tool cards show running-state animations; native prompt/confirm/alert dialogs are replaced with in-page dialogs.
- Streaming markdown renders are coalesced on a 50 ms timer for a smoother chat experience.
- Cancel escalation now moves from SIGTERM to SIGKILL after a grace period.
- Codex Agent Wait cards display the wait scope instead of empty agent IDs.
- Claude/Codex login banners are shown only for official providers.
- Server route mounting was refactored into a chained `mountRoutes` pipeline while keeping `server.js` within its 3 000-line migration budget.

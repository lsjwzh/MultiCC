# HTTP & WebSocket API reference

> Every documented endpoint, migrated out of the README.

## Directories

| Method | Endpoint | Description |
|--------|----------|-------------|
| `GET` | `/api/directories` | List directories with session counts and git push status |
| `POST` | `/api/directories` | Register a workspace directory and seed its Agent Commander session |
| `PATCH` | `/api/directories/:id` | Rename / relocate / update role prompt |
| `DELETE` | `/api/directories/:id?force=1` | Delete a directory record, optionally removing owned sessions. Task-bound sessions are referenced by their task (including `archived`/`merged` cards) and `force=1` does not bypass that reference: delete the owning tasks first |
| `POST` | `/api/directories/:id/push` | Push the directory base branch to remote |
| `GET` | `/api/directories/:id/sessions` | List sessions in a directory with worktree and merge state |
| `POST` | `/api/directories/:id/sessions` | Create a Claude/Codex terminal or chat session (`{ cli, kind, label?, model?, provider?, role? }`) |
| `GET` | `/api/directories/:id/workspace` | Live workspace board snapshot |
| `GET` / `PUT` | `/api/directories/:id/memo` | Read / write the directory memo (`<memoryStore>/<dirId>/memo.md`) |
| `POST` | `/api/directories/:id/memo/send` | Send memo text to a chat session |
| `GET` | `/api/directories/:id/events` | Directory event log (merges, dispatches, notes, provider changes) |

## Sessions

| Method | Endpoint | Description |
|--------|----------|-------------|
| `GET` | `/api/sessions` | List all sessions |
| `GET` | `/api/sessions/:id` | Get session details |
| `PATCH` | `/api/sessions/:id` | Update label, model, role prompt, memory, streaming, auto-continue, provider |
| `POST` | `/api/sessions/:id/switch-cli` | Switch a chat CLI (`{ cli, fresh? }`), preserving per-CLI native state and staging a one-shot semantic handoff |
| `DELETE` | `/api/sessions/:id` | Kill and delete a session. A task-bound hidden room (its task's resume file and the only copy of that task's chat evidence) is refused with `400 { code: "task_bound_session", taskId }`; the supported disposal is `DELETE /api/task-board/tasks/:taskId`. `?force=1` only clears this guard for an ORPHANED binding (the owning task is already gone) — while the task still archives the room, task-history retention still answers `409 TASK_HISTORY_REFERENCED`. The refusal body names the pinning tasks so the UI can point at them: `{ code, blocked: true, reasons: ["task_history_referenced"], tasks: [{ id, title }], taskIds: [...], error: "会话历史仍被任务引用…「<title>」…" }` |
| `POST` | `/api/sessions/:id/relocate` | Change session's working directory |
| `POST` | `/api/sessions/:id/restart` | Restart a dead terminal session in place |
| `GET` | `/api/sessions/:id/merge-status` | Inspect worktree ahead/behind/conflict state |
| `POST` | `/api/sessions/:id/sync` | Merge the directory base branch into this session's worktree |
| `POST` | `/api/sessions/:id/merge` | Merge this session branch back into the directory base branch |
| `POST` | `/api/sessions/:id/notes` | Leave a passive note for another agent in the same directory |
| `GET` | `/api/sessions/:id/unattended` | Unattended-mode state (`{ ok, unattended, limits }`; `unattended` is `null` when never armed; `limits = { maxDurationMinutesDefault: 120, maxDurationMinutesMin: 5, maxDurationMinutesMax: 1440 }`; state carries `evaluating`, `pausedBy`, `stall.consecutiveFaults`, `maxDurationMinutes`, `startedAt`, `deadlineAt`; `rounds` is informational, there is no round budget) |
| `POST` | `/api/sessions/:id/unattended` | Arm/update/stop/resume unattended mode (`{ action: "start" \| "update" \| "stop" \| "resume", goal?, criteria?, maxDurationMinutes?, evaluateNow? }`; legacy `maxRounds`/`goalLimits.maxRounds` are accepted and ignored; `stop` sets `pausedBy:"user"`, `resume` re-arms the clock (optional `maxDurationMinutes`) and defers evaluation while a turn/delivery is live; contract in `docs/unattended-mode.md`) |
| `GET` | `/api/agent-resources/skills` | List installed Claude and Codex skills |
| `GET` | `/api/agent-resources/claude-sessions` | List Claude Code history sessions |
| `DELETE` | `/api/agent-resources/claude-sessions/:project/:id` | Delete one unlinked Claude history session |
| `DELETE` | `/api/agent-resources/claude-sessions?olderThanDays=N` | Delete unlinked Claude history older than N days |

## Providers

| Method | Endpoint | Description |
|--------|----------|-------------|
| `GET` | `/api/providers?appType=claude\|codex` | List providers with secrets masked, plus defaults |
| `GET` | `/api/providers/limit-history?range=24h\|7d\|30d&points=2..240&appType=&id=` | Downsampled remaining-quota series that drive the provider-card trend charts; answers `available:false` when the Rust history kernel is missing |
| `POST` | `/api/providers/import` | Import / refresh providers from `cc-switch` |
| `GET` | `/api/providers/local-cli` | Which provider the user's own terminal currently uses (`{ claude: { configPath, providerId, state, baseUrl? }, codex: {...} }`, `state` is `official`/`provider`/`unknown`; never returns secrets) |
| `POST` | `/api/providers/:appType/:id/sync-local` | Write that provider into `~/.claude/settings.json` or `~/.codex/config.toml` (`CLAUDE_CONFIG_DIR`/`CODEX_HOME` honoured) so a plain CLI uses it. Backs up the target to `<data>/local-cli-sync-backups/` and writes atomically; `claude-official`/`codex-official` restore the terminal's own login. OAuth account lines are rejected with 422 |
| `POST` | `/api/providers` | Create a local provider (`{ appType, name, baseUrl?, authToken?, model?, modelOptions?, settingsConfig? }`) |
| `PATCH` | `/api/providers/:appType/:id` | Update provider metadata or settings |
| `DELETE` | `/api/providers/:appType/:id` | Delete a local provider and clear matching defaults |
| `GET` / `PUT` | `/api/provider-defaults` | Read / set default provider per CLI |
| `GET` | `/api/subagent-defaults` | Read the sub-agent default per CLI family (`{ claude, codex }`, each `{ providerId, model }` or `null`) |
| `POST` | `/api/subagent-defaults/sync` | Set the CLI family's global sub-agent default and apply it to that family's chat tasks without their own sub-agent setup (`{ cli, subagent, dryRun? }`). Applied routes carry `inherited: true`; tasks with their own route are counted as `kept` and left alone. `subagent: null` clears the default and returns inherited tasks to the main line. Busy tasks pick it up on their next turn |
| `GET` | `/api/run-config/presets` | Read the server-side run-config (Auto pool) preset library shared by the web app and mobile app |
| `PUT` | `/api/run-config/presets` | Replace the preset library with `{ presets: [...] }` (validated and normalized by the Rust kernel) |
| `POST` | `/api/run-config/presets/merge` | Merge the caller's local presets into the stored library (`{ presets: [...] }`) and return the merged list — the migration path a client uses when it opens the sheet |

## Orchestration

| Method | Endpoint | Description |
|--------|----------|-------------|
| `POST` | `/api/sessions/:id/wait` | Register a durable poll, callback, or delay wait |
| `POST` | `/api/wait/:wid/resolve?token=<token>` | Resolve a callback wait from an external system |
| `GET` | `/api/sessions/:id/waits` | List waits for one session |
| `DELETE` | `/api/wait/:wid` | 取消等待，或撤回已入队但尚未被领取的提醒 |
| `POST` | `/api/sessions/:id/run-detached` | Launch a server-owned background command and auto-register completion polling |
| `GET` | `/api/sessions/:id/detached` | List detached tasks known to the server |
| `GET` | `/api/detached/:taskId` | Inspect one detached task status and log tail |
| `GET` | `/api/sessions/:id/triggers` | List post-turn, file-change, and schedule triggers |
| `POST` | `/api/sessions/:id/triggers` | Add a trigger (`{ type, prompt?, cooldownMs?, paths?, cron? }`) |
| `PUT` | `/api/sessions/:id/triggers/:tid` | Update one trigger |
| `DELETE` | `/api/sessions/:id/triggers/:tid` | Delete one trigger |
| `POST` | `/api/sessions/:id/triggers/:tid/test` | Fire a trigger immediately for manual testing |

### 脚本何时需要唤醒会话

`run-detached` 自带完成通知。处理最终结果后，用 `detached_result` 返回的同一 `operation_id` 和 `result_version`（作为 `acknowledge_version`）确认收件。确认也会撤回绑定到该后台作业的未领取轮询。平台可从直接探测的 `/api/detached/d_…` 地址识别作业。对于只把作业编号打印到输出里的脚本，需要按等待编号单独撤回。

只为仍需会话接手的外部变化登记提醒。固定的 `echo READY` 第一次检查就会命中。`git rev-parse HEAD` 等于已知提交号只能证明工作树基线正确。下游已接手时，保存交接回执。启动失败、超时未确认或需要判断时，再唤醒会话。

- 会话内优先使用 `wait_for_external_result` 登记回调或延时等待，保存返回的 `wait_id`。用 `get_external_wait` 查询，用 `cancel_external_wait` 撤回这个会话通过该工具登记的等待。这组工具只作用于当前会话，回调地址仅在首次创建时返回。宿主命令、URL 轮询和自定义投递文本由 HTTP 接口提供。
- 只有宿主需要运行命令或探测 URL 时才用 HTTP 轮询。把返回的 `id` 保存在对应作业的回执里。若主会话先处理了结果，或已核实下游接手，由确认方调用 `DELETE /api/wait/:wid`。该接口既可取消尚未触发的等待，也可撤回已命中、仍在 FIFO 排队的提醒。若投递已开始或已完成，接收方按作业编号和结果版本核对已处理回执，避免重复执行。
- 同一会话再次登记同一用途的等待时，复用稳定的 `dedupeKey`，新等待会取代尚未被领取的旧提醒。独立作业或需要分别处理的事件使用不同的键。若登记和确认可能并发，保存等待编号后再检查一次处理回执，避免确认方错过刚登记的提醒。

例如，以下脚本监控某次构建的复核请求。每次构建有独立的 `job_id` 和 `job_dir`，构建程序在需要复核时写入包含 `needs-review` 的 `status` 文件。

```bash
set -eu
wait_api="$MULTICC_BASE_URL/api/sessions/$MULTICC_SESSION_ID/wait"
spec=$(jq -n --arg cwd "$job_dir" --arg key "build-review/$job_id" \
  '{mode:"poll", cwd:$cwd, dedupeKey:$key, pollCmd:"test ! -f status || cat status",
    untilContains:"needs-review", intervalSec:15, maxChecks:40}')
reply=$(curl -fsS "$wait_api" -H 'Content-Type: application/json' -d "$spec")
wait_id=$(jq -er '.id' <<< "$reply")
wait_file=$(mktemp "$job_dir/review-wait.XXXXXX")
printf '%s\n' "$wait_id" > "$wait_file"
mv "$wait_file" "$job_dir/review-wait.id"
if test -f "$job_dir/review-handled"; then
  curl -fsS -X DELETE "$MULTICC_BASE_URL/api/wait/$wait_id"
fi
```

确认方处理完该作业后先写入 `review-handled`，再读取等待编号。若此时编号尚未落盘，上面的登记方会在保存编号后检查该标记。

```bash
touch "$job_dir/review-handled"
if test -f "$job_dir/review-wait.id"; then
  wait_id=$(cat "$job_dir/review-wait.id")
  curl -fsS -X DELETE "$MULTICC_BASE_URL/api/wait/$wait_id"
fi
```

Example detached task:
```bash
curl -s "$MULTICC_BASE_URL/api/sessions/$MULTICC_SESSION_ID/run-detached" \
  -H 'Content-Type: application/json' \
  -d '{"command":"npm test","label":"test suite","intervalSec":10,"maxChecks":120}'
```

## Task Board

Task-board work resumes through a task-bound hidden chat session, while the task-run
ledger retains durable execution and usage records. The unified chat view
(`chat.html?task=<id>`) renders a task exactly like a chat session.

| Method | Endpoint | Description |
|--------|----------|-------------|
| `GET` | `/api/task-board` | Board DTO: `{ schemaVersion, revision, modules, tasks, sessionLabels, backfill }`. `recordType:"planned"` rows include the planning fields below; historical/session rows are `observed` |
| `POST` | `/api/task-board/tasks` | Save a planned card without starting an Agent: `{ title?, description?, dirId, workflowStage?, priority?, dueAt?, acceptanceCriteria?, sourceTaskId? }` → `{ ok, task, revision }`. `sourceTaskId` copies an observed card while preserving the historical source |
| `POST` | `/api/task-board/tasks/:taskId/update` | Edit a planned card with optimistic concurrency: `{ title?, description?, dirId?, priority?, dueAt?, acceptanceCriteria?, workflowStage?, expectedRevision }`; the revision is the card's `planningRevision` |
| `POST` | `/api/task-board/tasks/:taskId/title` | Manually rename any planned or observed task: `{ title }` (1–40 characters after trimming). Manual titles are preserved from later automatic classification; task-bound chat labels are synchronized for native clients |
| `POST` | `/api/task-board/tasks/:taskId/planning` | Compatibility alias for `/update` |
| `POST` | `/api/task-board/tasks/:taskId/move` | Atomically move/reorder a planned card: `{ workflowStage, beforeTaskId?, afterTaskId?, expectedRevision }`. Ranks are scoped to one directory/Fleet and are rebalanced server-side when necessary |
| `GET` | `/api/task-board/tasks/:taskId` | Single-task bootstrap slice of the board DTO (used by `chat.html?task=`) |
| `GET` | `/api/task-board/tasks/:taskId/messages` | Paginated transcript. Query `?before=<id>&around=<id>&limit=N` (limit clamped 1..100, default 5). Returns `{ messages, hasMore }` (+ `found`/`hasNewer` with `around`), plus legacy `items`/`text`/`runs` fields for old clients. Message DTO matches the session history page (`id, role, content, ts` + optional `tools/usage/cost/durationMs/clientMsgId/kind/taskRunId/partial`) — see `tests/test-chat-dto-golden.js` |
| `POST` | `/api/task-board/tasks/:taskId/send` | Queue the next run (`{ text, goal?, clientMsgId?, goalLimits?, expectedRevision? }`; `message` aliases `text`). Planned callers may bind start to `planningRevision` (stale → 409) before any Chat is created or message sent. A never-started planned card lazily creates its task-bound chat and advances to `doing`; runtime success never auto-completes it. With `userInputRequestId` the body is delegated to the answer ingress instead |
| `POST` | `/api/task-board/tasks/:taskId/answer` | Answer the run's pending question (`{ requestId, text, clientMsgId }`); same lease/idempotency checks as the send-side delegation. Kept for native clients (App) |
| `POST` | `/api/task-board/tasks/:taskId/status` | Set lifecycle `{ status: active \| done \| archived, expectedRevision? }`. Planned callers should send `expectedRevision=planningRevision` (stale → 409); observed/legacy callers remain compatible. `done` aligns the workflow stage to `done`, while reopening a done card returns it to `ready` |
| `POST` | `/api/task-board/tasks/:taskId/cancel-run` | Stop the open run **without** touching the lifecycle (the chat view's stop button; marking done stays with `/status`). Shares the status path's cancellation and 409 surface. Idempotent: no open run → `{ ok, cancelled:false }`; success → `{ ok, cancelled:true, runId }` |
| `POST` | `/api/task-board/tasks/:taskId/reclassify` | Re-queue AI classification for a still-pending card. A card with no recoverable user context is archived and returns `{ ok:true, queued:false, archived:true, reason:"missing_context" }` (409 once a module is assigned, 503 when Aux or the context store is unavailable) |
| `POST` | `/api/task-board/reclassify-pending` | Re-queue pending cards, optionally scoped by `{ dirId }`; returns `{ ok, queued, archived, skipped }`. Missing-context cards are archived instead of occupying the pending module; `skipped` counts cards already running or temporarily unavailable |
| `GET` | `/api/task-board/tasks/:taskId/diff/files` | List changed files in the task's worktree vs the base branch |
| `GET` | `/api/task-board/tasks/:taskId/diff/file` | One file's diff content (same params as the session diff route) |
| `POST` | `/api/task-board/tasks/:taskId/merge` | Merge the task worktree back into the base branch — same `gitMergeBack` path as the session merge (conflicts → 409, other failures → 400) |
| `POST` | `/api/task-board/tasks/:taskId/cleanup-worktree` | Merge + delete the per-task worktree and clear the ledger fields (refuses while a run is active → 409) |
| `DELETE` | `/api/task-board/tasks/:taskId` | Dispose the task and everything it 1:1-owns: its task-bound chat room, worktree and chat evidence (`{ ok, deleted, taskIds }`). This is the supported teardown for a task-bound session, which `DELETE /api/sessions/:id` refuses; it releases the history reference so the directory cascade can then proceed. Idempotent — a replayed delete of an already-disposed id returns `{ ok: true, deleted: true }` |

New pending cards start module AI classification after intent attribution settles on
their final task id. Automatic model failures are retried once on a later turn; the
single-card and bulk endpoints remain the explicit recovery path after that.

Planned task fields are `recordType`, `dirId`, `description`, `workflowStage`
(`inbox|ready|doing|review|done`), numeric `rank`, `priority`
(`urgent|high|medium|low|null`), RFC3339 `dueAt|null`, `acceptanceCriteria`, and
`planningRevision`. They deliberately coexist with lifecycle `status` and runtime
`runState`: only an explicit user planning/lifecycle action marks work done.

A task's pending question surfaces three ways, all one semantic: the chat view's question card (answered through `/send` + `userInputRequestId`), the `user_input_required` / `user_input_resolved` slot events forwarded on the directory socket (see [Task run streaming](#websocket-protocol)), and the run DTO's `pendingQuestion` projection in `/messages` (answered through `/answer`).

## Cron Jobs

Two task kinds are supported. `kind: 'agent'` (default) owns a fixed Air task and
dispatches the prompt to it on every firing; `kind: 'script'` runs a local command
in the rule's working directory and records the exit code + output tail — no LLM
session is spawned, so simple periodic jobs (e.g. a python watchdog) don't need a
constant model session.

| Method | Endpoint | Description |
|--------|----------|-------------|
| `GET` | `/api/cron` | List scheduled tasks with next-run and last-run status |
| `POST` | `/api/cron` | Create a five-field cron task targeting a directory |
| `PATCH` | `/api/cron/:id` | Update schedule, prompt/command, target directory, CLI, or enabled state |
| `DELETE` | `/api/cron/:id` | Delete a scheduled task |
| `POST` | `/api/cron/:id/run` | Trigger one scheduled task immediately |
| `POST` | `/api/cron/:id/rebind` | Rebind the fixed Air task (agent kind only) |

Example (agent):
```bash
curl -s "$MULTICC_BASE_URL/api/cron" \
  -H 'Content-Type: application/json' \
  -d '{"name":"Daily review","dirPath":"'"$PWD"'","cli":"claude","cron":"0 9 * * *","prompt":"Review the repo status and summarize risks."}'
```

Example (script — no LLM involved):
```bash
curl -s "$MULTICC_BASE_URL/api/cron" \
  -H 'Content-Type: application/json' \
  -d '{"name":"WeChat alert watchdog","dirPath":"'"$PWD"'","kind":"script","command":"/usr/bin/python3 '"$HOME"'/.multicc/wechat-alert/wechat-alert.py --config '"$HOME"'/.multicc/wechat-alert/config-cron.json","cron":"* * * * *","scriptTimeoutMs":120000}'
```

Script runs carry `exitCode` and a bounded `output` tail in `recentRuns`; the
rule view exposes `kind`, `command`, `lastExitCode` and `lastOutput`. Rebind and
the `cli`/`provider`/`model`/`effort` fields are not applicable to script tasks.

`examples/cron-scripts/wechat-alert.py` is the reference case for this kind:
it reads `GET /api/air`, keeps the tasks whose `runState` is in `watchStates`,
and hands one merged message per round to the relay session via
`POST /api/sessions/<relaySessionId>/scheduled-messages`. It runs once per
invocation — the cron expression is the loop — keeps its dedup/rate-limit state
in a JSON file next to its config, and never re-alerts history on its first run.

## Files

| Method | Endpoint | Description |
|--------|----------|-------------|
| `GET` | `/api/files?path=<dir>&session=<id>` | List directory contents |
| `GET` | `/api/download?path=<file>&inline=<bool>` | Download or preview a file |

## Voice — Classic (STT + Refinement)

| Method | Endpoint | Description |
|--------|----------|-------------|
| `POST` | `/api/voice/stt` | Multipart audio upload → Whisper transcription |
| `POST` | `/api/voice/refine` | `{ raw }` → SSE stream of refined text |
| `POST` | `/api/voice/feedback` | `{ raw, refined, userFinal }` → correction log |
| `GET` | `/api/voice/vocab` | Learned vocabulary terms |
| `DELETE` | `/api/voice/vocab/:term` | Remove a term |
| `GET` / `POST` | `/api/settings/voice` | Get / update voice configuration (hot-reload) |
| `POST` | `/api/settings/voice/asr-model` | Local ASR weights (~229MB): `{ action: "download" \| "cancel" }`; returns at once, progress rides on `asr.status.local.download` in `GET /api/settings/voice` |
| `GET` / `POST` | `/api/settings/power` | Read / update macOS lid-sleep prevention (`available`, `enabled`, `lidGuard`, `unlockPassword`) |
| `POST` | `/api/settings/power/unlock-password` | Store the login password for automatic unlock; replies with the agent's keychain-authorization receipt |
| `POST` | `/api/settings/power/unlock-password/authorize` | Re-run that receipt probe (no password needed — the entry is already stored) |
| `DELETE` | `/api/settings/power/unlock-password` | Delete the stored password (this is what turning the switch off does) |

Both macOS host settings — keep running with the lid closed, and allow automatic
unlock — cost one password prompt when they are first switched on and never
again (an administrator authorization that installs the `powerd` job, and a
keychain write that pre-authorizes the desktop agent).

## Voice — Speech-to-Speech (S2S)

| Method | Endpoint | Description |
|--------|----------|-------------|
| `POST` | `/api/voice/confirm` | S2S: parse raw text into structured requirement items for user confirmation |
| `POST` | `/api/voice/progress-summary` | S2S: generate a spoken progress summary from stream events |
| `GET` / `POST` | `/api/settings/voice` | Get / update voice settings (TTS provider, voice, ASR backend, API keys) |

## Push / Notifications

| Method | Endpoint | Description |
|--------|----------|-------------|
| `GET` | `/api/push/vapid-key` | VAPID public key |
| `POST` / `DELETE` | `/api/push/subscribe` | Register / remove push subscription |
| `POST` | `/api/push/test` | Fire a test push to all subscribers |
| `POST` | `/api/push/notify` | Authenticated/local business WebPush with strict schema and idempotency |
| `POST` | `/api/push/test-bark` | Fire a test Bark push |
| `POST` | `/api/push/test-webhook` | Fire a test webhook |

`POST /api/push/notify` accepts JSON with exactly `title`, `body`, `type`, `tag`,
`url`, and `dedupeKey`. `type` is limited to `strategy-actionable` or
`strategy-test`, and `url` must be `/manage`. A notification is reported as
`delivered: true` only when every current WebPush subscription accepts it;
responses include per-request subscriber, delivery, failure, and stale counts.
Successful event keys are retained as hashed, bounded receipts for 30 days so a
retry can be acknowledged without sending a second notification.

## Session Sharing

| Method | Endpoint | Description |
|--------|----------|-------------|
| `POST` | `/api/sessions/:id/share` | Create a share link (`{ password?, allowOperate? }`) |
| `GET` | `/api/sessions/:id/shares` | List active shares for a session |
| `DELETE` | `/api/sessions/:id/share/:token` | Revoke a share link |
| `POST` | `/api/sessions/:id/share-messages` | Share selected messages as a snapshot |
| `GET` | `/share/:token` | View a shared session (HTML page) |
| `POST` | `/api/share/:token/auth` | Authenticate a password-protected share |
| `GET` | `/api/share/:token/session` | Get shared session data |

## Token Usage

| Method | Endpoint | Description |
|--------|----------|-------------|
| `GET` | `/api/token-usage/global` | Global token usage stats across all sessions |
| `GET` | `/api/token-usage/by-role` | Token usage broken down by agent role (main / aux / subagent) |

## Tunnel (Public Access)

| Method | Endpoint | Description |
|--------|----------|-------------|
| `GET` | `/api/settings/tunnel` | Tailscale Funnel & 花生壳 configuration and status |
| `GET` / `POST` | `/api/tunnel/funnel` | Read / toggle Tailscale Funnel |
| `GET` | `/api/tunnel/ipv6` | IPv6 reachability probe |
| `POST` | `/api/tunnel/restart/:provider` | Restart a tunnel provider process |

## WeChat Bridge

| Method | Endpoint | Description |
|--------|----------|-------------|
| `GET` | `/api/wechat/status` | Bridge running state |
| `GET` / `POST` | `/api/wechat/config` | Get / update bridge config |
| `POST` | `/api/wechat/start` | Start bridge |
| `POST` | `/api/wechat/stop` | Stop bridge |
| `POST` | `/api/wechat/send` | Send message to WeChat (`{ text, target }`) |
| `GET` | `/api/wechat/log` | Message log (`?since=<ms>`) |
| `GET` | `/api/wechat/events` | SSE stream of live log entries |

## Feishu / Lark Bridge

| Method | Endpoint | Description |
|--------|----------|-------------|
| `GET` | `/api/feishu/status` | Bridge running state |
| `GET` / `POST` | `/api/feishu/config` | Get / update App ID, App Secret, domain |
| `GET` / `PUT` / `DELETE` | `/api/feishu/gateway` | Read / create / destroy the gateway session |
| `POST` | `/api/feishu/gateway/reset` | Clear gateway history and reset |
| `POST` | `/api/feishu/start` | Start the long-connection bridge |
| `POST` | `/api/feishu/stop` | Stop the bridge |
| `POST` | `/api/feishu/send` | Send a message to Feishu/Lark |
| `GET` | `/api/feishu/log` | Message log |
| `GET` | `/api/feishu/events` | SSE stream of live log entries |

## Telegram / Discord / Slack Bridges

All three bridges share the same API structure (substitute the platform name):

| Method | Endpoint | Description |
|--------|----------|-------------|
| `GET` | `/api/<platform>/status` | Bridge running state |
| `GET` / `POST` | `/api/<platform>/config` | Get / update bot token and config |
| `GET` / `PUT` / `DELETE` | `/api/<platform>/gateway` | Read / create / destroy the gateway session |
| `POST` | `/api/<platform>/gateway/reset` | Clear gateway history and reset |
| `POST` | `/api/<platform>/start` | Start the bridge |
| `POST` | `/api/<platform>/stop` | Stop the bridge |
| `POST` | `/api/<platform>/send` | Send a message to the IM platform |
| `GET` | `/api/<platform>/log` | Message log |
| `GET` | `/api/<platform>/events` | SSE stream of live log entries |

## Server Info & Update

| Method | Endpoint | Description |
|--------|----------|-------------|
| `GET` | `/api/server-info` | Live bind host, ranked physical LAN IP/URLs (`lanAvailable`, `lanAddresses`, `lanUrls`), port, protocol, primary URL, and whether authentication is required |
| `GET` | `/api/apk-info` | Selected APK source and metadata: local first, then the exact-version GitHub Release |
| `GET` | `/multicc.apk` | Serve the selected local APK or redirect to its verified exact Release Asset |
| `POST` | `/api/update` | Start `./multicc update` detached — body `{ "force": bool }` |
| `GET` | `/api/update/status` | Progress of the running / last update |

`GET /api/apk-info` preserves `exists` for older App clients, but `exists` now
means that a **verified selected download source** is available. `localExists`
reports the separate physical fact that a non-empty regular
`public/multicc.apk` exists:

```jsonc
{
  "exists": true,
  "localExists": false,
  "source": "release",           // local | release | null
  "downloadUrl": "https://github.com/lsjwzh/MultiCC/releases/download/v1.5.3/multicc.apk",
  "releaseTag": "v1.5.3",        // v + current package.json version
  "remoteState": "available",
  "mtime": "2026-08-21T04:20:12.000Z",
  "size": 61865984,
  "versionName": "2.30.0",       // selected source metadata
  "versionCode": 120,
  "targetVersionName": "2.30.0", // current checkout app/pubspec.yaml
  "targetVersionCode": 120,
  "current": true,                // selected source matches the checkout App
  "localCurrent": false           // compares only a local APK and local sidecar
}
```

Selection is strict and local-first. A non-empty local regular file selects
`source: "local"` and `downloadUrl: "/multicc.apk"`; its sidecar determines
`localCurrent`. With no local file, the server queries only the Release tagged
`v<package.json version>` and validates the remote metadata sidecar before it
selects `source: "release"` and the asset's exact `browser_download_url`.
`versionName`, `versionCode`, `size`, and `mtime` always describe the selected
source; `targetVersionName` and `targetVersionCode` describe the checked-out
`app/pubspec.yaml`. `current` compares the selected source with that target,
while `localCurrent` never describes a remote asset. A verified Release also
returns `sha256`, `signerSha256`, `gitCommit`, and `builtAt` audit fields.
`releaseUrl` is the fixed exact-version candidate; `remoteState` and optional
`remoteReason` expose whether the Release lookup was available, missing,
invalid, or transiently unknown. Conditional metadata is omitted when it cannot
be verified.

There is deliberately no fallback to GitHub `latest`, another tag, or an
unverified URL. A missing release, missing asset, sidecar mismatch, or GitHub
error must not report `exists: true`. `GET /multicc.apk` returns the local file
when selected, returns `302` to the verified exact Release Asset when remote is
selected, and returns `404` for a confirmed missing or invalid release. If the
GitHub lookup is only transiently unavailable, this explicit download endpoint
may still redirect to the strictly constructed
`github.com/lsjwzh/MultiCC/releases/download/v<package version>/multicc.apk`
candidate and let GitHub make the final availability decision; `/api/apk-info`
continues reporting `exists: false` until verification succeeds. Redirects use
a fixed host/tag/asset name and never forward the MultiCC access token. Install
and update never build an APK.

`POST /api/update` returns `202 { ok, status: "started", force, activeStreaming }`.
`activeStreaming` is how many sessions were mid-turn — the update ends in a restart, so
those turns get interrupted (partial output is saved). It returns `409` when an update is
already running or the server is shutting down, and `503 { error, code }` when
the update can't be started at all (`code` is one of `UPDATE_MANAGER_MISSING`,
`UPDATE_NOT_A_GIT_CHECKOUT`, `UPDATE_BASH_MISSING`, … or `UPDATE_START_FAILED`).

`GET /api/update/status` derives its answer from `logs/update.log` rather than memory —
the process that starts an update is not the one that reports its outcome:

```jsonc
{
  "state": "running",                   // idle | scheduled | running | succeeded | failed | stale
  "running": true,
  "scheduled": false,                   // true during spawn -> first-log handoff
  "exitCode": null,                     // set once the run finishes
  "force": true,
  "startedAt": "2026-08-03T04:20:00Z",  // from the log's start marker
  "updatedAt": "2026-08-03T04:20:12Z",  // log mtime — the last sign of life
  "silentMs": 1200,                     // running/stale only: time since that write
  "tail": "…last 8 KiB of update output…",
  "logPath": "/path/to/MultiCC/logs/update.log"
}
```

`stale` means the log went quiet for 15 minutes — the updater was probably killed
mid-flight. Poll this endpoint through the restart: the connection failing is expected and
means the server is coming back, not that the update failed. The update API is
`ACCESS_TOKEN`-gated exactly like `/api/restart`.

## WebSocket Protocol

**Terminal mode:** `ws[s]://host/?id=<sessionId>&token=<token>`

```jsonc
// Client → Server
{ "type": "input",  "data": "ls -la\r" }
{ "type": "resize", "cols": 120, "rows": 40 }
{ "type": "upload", "tempId": "up_xxx", "name": "file.txt", "mime": "text/plain", "data": "<base64>" }

// Server → Client
{ "type": "session_id", "id": "a1b2c3d4" }
{ "type": "output",     "data": "..." }
{ "type": "exit",       "data": "..." }
{ "type": "relocate",   "cwd": "/new/path" }
{ "type": "file_saved", "tempId": "up_xxx", "path": "/tmp/multicc_xxx.txt", "name": "file.txt" }
```

**Chat mode:** `ws[s]://host/ws/chat?id=<sessionId>&ticket=<ticket>`

Chat WebSockets authenticate with a short-lived ticket from `POST /api/auth/ws-ticket` rather than the raw access token.

Other WebSocket paths: `/` (terminal), `/ws/voice`, `/ws/tts`, `/ws/workspace`, `/ws/meta`, `/ws/aux`.

```jsonc
// Client → Server
{ "type": "user_message", "text": "refactor server.js", "files": [...] }
{ "type": "cancel" }          // abort the in-flight turn
{ "type": "clear_history" }   // wipe history and start a fresh native session

// Server → Client
{ "type": "system",       "subtype": "init", "is_streaming": false, "session_id": "..." }
{ "type": "stream_event", "event": { /* Claude stream-json event */ } }
{ "type": "turn_end",     "ok": true, "provider_token_stats": {...} }
{ "type": "error",        "error": "..." }
{ "type": "chat_history", "messages": [...], "tokenUsage": {...} }
{ "type": "provider_token_stats", "windows": { "daily": ..., "weekly": ..., "monthly": ..., "allTime": ... } }
```

**Task run streaming:** the directory workspace socket (`/ws/workspace?dirId=<dirId>`) also carries headless task-run activity:

```jsonc
// Server → Client. Slot events ride inside the envelope byte-identical —
// they are never translated. Text deltas coalesce within a 100ms window.
{ "type": "task_run_stream", "taskId": "task-1", "runId": "run-9", "dirId": "dir-a",
  "slotEvent": { /* one slot event, verbatim */ } }
{ "type": "task_run_stream", "taskId": "task-1", "runId": "run-9", "dirId": "dir-a",
  "slotEvents": [ /* coalesced delta batch */ ] }

// A pending question is just another slot event: every non-delta event flushes
// the pending batch first and forwards immediately, so ordering is preserved.
{ "type": "task_run_stream", "taskId": "task-1", "runId": "run-9", "dirId": "dir-a",
  "slotEvent": { "type": "user_input_required", "requestId": "req-1", "taskId": "task-1",
                 "question": "...", "reason": "", "options": ["…"] } }
```

The envelope never carries the execution slot's session id. `chat.html?task=` consumes these envelopes with the same event controller the session view uses; the Flutter app surfaces them as live task-board/detail refreshes.

---

[← Back to the README](../README.md)

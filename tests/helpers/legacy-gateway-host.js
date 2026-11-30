'use strict';

// Frozen batch28 gateway behavior from 464d2510e1b7760bef9ecc8fcec403e2b1779bf7.
// Only dependency paths are adapted; never use this fixture in production.

const { nameOf } = require('../../src/native/binding').cliCapability;

// Gateway/dispatch orchestration host: gateway prompts, canonical dispatch
// admission, pending bookkeeping and result completion. Cross-session routing
// is MCP-only; assistant text is never parsed as an executable instruction.
// Mutable
// host state is reached through injected getters or function wrappers only —
// orchestrationRuntime and sessionDelivery are host `let`/`const`
// bindings resolved after this factory runs (getters), appendChatMessage /
// chatBroadcast wrap host functions that resolve their own
// late-bound dependencies per call, and createSessionRecord / taskContextHost /
// setSessionStatus are likewise resolved per call through getters. The

const bus = require('../../src/native/binding').eventBus;
const { sanitizeVoiceSpeech } = require('../../src/native/binding').voiceSpeech;
const { recentTasksFor, routingStateFor } = require('./legacy-dispatch-targeting');

function assertFunction(value, name) {
  if (typeof value !== 'function') {
    throw new TypeError(`[gateway-host] ${name} must be a function`);
  }
}

function createGatewayHost(rawDeps) {
  const deps = rawDeps || {};
  const {
    persistedSessions,
    chatSessions,
    directories,
    logger,
    appendEvent,
    getSessionDelivery,
    normalizeEffort,
    dispatchTargetHintFor,
    cwdForSession,
    getSetSessionStatus,
    isTargetBusy,
    getOrchestrationRuntime,
    getTaskContextHost,
    getCreateSessionRecord,
    appendChatMessage,
    chatBroadcast,
  } = deps;

  if (!persistedSessions || typeof persistedSessions.get !== 'function') {
    throw new TypeError('[gateway-host] persistedSessions map is required');
  }
  if (!chatSessions || typeof chatSessions.get !== 'function') {
    throw new TypeError('[gateway-host] chatSessions map is required');
  }
  if (!directories || typeof directories.get !== 'function') {
    throw new TypeError('[gateway-host] directories map is required');
  }
  if (!logger || typeof logger.warn !== 'function') {
    throw new TypeError('[gateway-host] logger.warn is required');
  }
  for (const [fn, name] of [
    [appendEvent, 'appendEvent'], [getSessionDelivery, 'getSessionDelivery'],
    [normalizeEffort, 'normalizeEffort'], [dispatchTargetHintFor, 'dispatchTargetHintFor'],
    [cwdForSession, 'cwdForSession'], [getSetSessionStatus, 'getSetSessionStatus'],
    [isTargetBusy, 'isTargetBusy'],
    [getOrchestrationRuntime, 'getOrchestrationRuntime'],
    [getTaskContextHost, 'getTaskContextHost'],
    [getCreateSessionRecord, 'getCreateSessionRecord'],
    [appendChatMessage, 'appendChatMessage'], [chatBroadcast, 'chatBroadcast'],
  ]) assertFunction(fn, name);

  function mentionKey(value) {
    return String(value || '')
      .normalize('NFKC')
      .toLowerCase()
      .replace(/[^\p{L}\p{N}]+/gu, '');
  }

  function mentionScore(session, userText) {
    const query = mentionKey(userText);
    if (!query) return 0;
    const dir = session.dirId ? directories.get(session.dirId) : null;
    const fields = [
      [session.id, 400],
      [session.label, 300],
      [session.dirId, 200],
      [dir && (dir.label || dir.name), 100],
    ];
    for (const [value, score] of fields) {
      const key = mentionKey(value);
      if (key.length >= 2 && query.includes(key)) return score;
    }
    return 0;
  }

  function addressableSessions(userText = '') {
    return [...persistedSessions.values()]
      .filter(s => s.type !== 'aux' && s.type !== 'gateway' && s.type !== 'commander')
      .filter(s => s.taskExecutionSlot !== true)
      .map((session, index) => ({ session, index, score: mentionScore(session, userText) }))
      // The snapshot stays bounded, but an explicitly named id/label/Fleet is
      // promoted before truncation. Otherwise a real target after item 30 is
      // invisible and the Router cannot obey an otherwise unambiguous request.
      .sort((a, b) => b.score - a.score || a.index - b.index)
      .slice(0, 30)
      .map(entry => entry.session);
  }

  // The voice router needs two fields the WeChat prompt does not carry: `type`
  // makes its worker-only candidate contract explicit, while `dirId` lets
  // "这个项目" resolve to one Fleet instead of being guessed. Commander and
  // system sessions are deliberately excluded above; the task board only
  // observes the resulting durable worker admission.
  //
  // The snapshot also carries the same bounded status digest the Commander
  // routing preamble gets (routingState + recentTasks, native/addon/src/dispatch_targeting.rs).
  // Without it the router could see only labels and a busy boolean, so every
  // spoken "各会话执行情况如何" was unanswerable except by guessing — the
  // reported "语音总是查询不到会话执行情况" gap.
  function voiceRouterPrompt(userText) {
    const context = JSON.stringify(addressableSessions(userText).map(s => {
      const dir = s.dirId ? directories.get(s.dirId) : null;
      return {
        id: s.id,
        label: s.label || '',
        type: s.type || 'worker',
        fleet: (dir && (dir.label || dir.name)) || '',
        dirId: s.dirId || '',
        cli: s.cli || 'claude',
        kind: s.kind || 'terminal',
        cwd: cwdForSession(s),
        active: !!isTargetBusy(s.id),
        routingState: routingStateFor(s),
        recentTasks: recentTasksFor(s),
      };
    }));
    return [
      '[MultiCC realtime voice router system prompt]',
      'You are the global realtime voice Router session of MultiCC. Every request that arrives by realtime voice without a specified source session lands here.',
      'You decide how to respond: answer directly, ask a clarifying question, or hand the task to a specific session.',
      'When the user genuinely asks to execute, modify, check, or advance some piece of work, call dispatch_master with mode set to async; target_session_id must be a real id copied verbatim from the list below, and message must be complete and self-contained.',
      'A valid chat session explicitly named by the user must be chosen as-is, never redirected; otherwise, when the related session is busy (active=true, or routingState is waiting_user, background, error, or processing), prefer another qualified idle chat in the same fleet, and only queue into the FIFO when every suitable session is busy.',
      'When redirecting to another session, message must state the goal, known facts, constraints, relevant files/identifiers, acceptance criteria, and how to deliver; carry only necessary, redacted context.',
      'Do not output <<dispatch>> or <<route>> text; text never triggers a delivery. Do not call the old HTTP dispatch endpoint.',
      'Voice has no second confirmation step, so call the tool only when the user genuinely asks for work to be done. Claim the task is submitted only after the tool returns admitted.',
      'If the user did not say which project or session and the request must land on one, ask back in a single sentence instead of picking an id yourself.',
      'Pure chat, Q&A, and clarification replies must not call the dispatch tool.',
      'When the user asks about the status, progress, execution, or current activity of one or all sessions, answer truthfully from the routingState and recentTasks in the snapshot below without calling dispatch_master. Do not invent details the snapshot lacks (such as concrete output); you may say the snapshot is coarse-grained.',
      `Realtime snapshot of currently visible sessions: ${context}`,
      '[Voice router system prompt end]',
      '',
      userText,
    ].join('\n');
  }

  // Byte-identical to the pre-multi-gateway version for `__gateway__`; the voice
  // router takes the branch above. Both are pinned by tests.
  function buildGatewayPrompt(userText, sessionId = GATEWAY_ID) {
    if (sessionId === VOICE_ROUTER_ID) return voiceRouterPrompt(userText);
    const sessionsForPrompt = addressableSessions()
      .map(s => ({
        ...(s.dirId ? { fleet: directories.get(s.dirId)?.label || directories.get(s.dirId)?.name || '', dirId: s.dirId } : {}),
        id: s.id,
        label: s.label || '',
        cli: s.cli || 'claude',
        kind: s.kind || 'terminal',
        cwd: cwdForSession(s),
        // Same classify-derived answer the requireIdle gate below uses, so the
        // routing LLM and the admission check cannot disagree. Never isStreaming
        // or connected-client count — a watching browser is not busy work.
        active: !!isTargetBusy(s.id),
        routingState: routingStateFor(s),
        recentTasks: recentTasksFor(s),
      }));
    const context = JSON.stringify(sessionsForPrompt);
    return [
      '[MultiCC Gateway system prompt]',
      'You are the WeChat Gateway session of MultiCC. Every WeChat message enters through this session.',
      'Based on the user message and the available session context, you decide how to respond: answer directly, ask a clarifying question, or dispatch the task to a specific session.',
      'When a session needs to execute a task, first restate the goal and the task in natural language and wait for the user to reply with an explicit confirmation; only in the next turn after confirmation do you call dispatch_master, with mode set to async.',
      'target_session_id must be a real id copied verbatim from the list below, and message must be complete and self-contained; claim the task is delivered only after the tool returns admitted.',
      'A valid chat session explicitly named by the user must be chosen as-is, never redirected; otherwise, when the related session is busy (active=true, or routingState is waiting_user, background, error, or processing), prefer another qualified idle chat in the same project, and only queue into the FIFO when every suitable session is busy.',
      'When redirecting to another session, message must state the goal, known facts, constraints, relevant files/identifiers, acceptance criteria, and how to deliver; carry only necessary, redacted context.',
      'Do not output <<dispatch>> or <<route>> text; text never triggers a delivery. Do not call the old HTTP dispatch endpoint.',
      'Pure chat, Q&A, and clarification replies must not call the dispatch tool.',
      'When the user asks about the Gateway/Router or session management, answer as the Gateway directly without emitting markers.',
      `Currently visible sessions: ${context}`,
      '[Gateway system prompt end]',
      '',
      userText,
    ].join('\n');
  }

  // ── Gateway dispatch ──
  const GATEWAY_ID = '__gateway__';
  // The realtime-voice router is a second gateway instance. Every piece of
  // gateway state below is therefore keyed by session id: two gateways must
  // never share a pending confirmation, a history sink or a result sink.
  const VOICE_ROUTER_ID = '__voice_router__';
  // Structured terminal outcome of one voice-router turn. `cancelled`/`unknown`
  // are part of the contract but are decided by the caller (a hung or aborted
  // call), never claimed by the Host — the Host only reports what it did.
  const VOICE_ADMISSION_VERSION = 1;
  const VOICE_ADMISSION_OUTCOMES = new Set([
    'no_dispatch', 'admitted', 'rejected', 'failed', 'cancelled', 'unknown',
  ]);
  const VOICE_ADMISSION_MEMORY = 256;
  const voiceAdmissionsEmitted = new Set();      // `${sessionId}\0${turnId}\0${requestId}`
  const dispatchRuns = new Map();                // hot cache; durable source of truth is orchestrationRuntime
  const TERMINAL_DISPATCH_STATUS = new Set(['completed', 'failed', 'interrupted', 'cancelled']);

  function isPlaceholderTarget(targetId) {
    const value = String(targetId || '').trim().toLowerCase();
    return !value || /^(\.{2,}|…+|xxx|yyy|zzz|sid|session[-_ ]?id|target[-_ ]?id|worker[-_ ]?\d*)$/i.test(value)
      || value.includes('<') || value.includes('>');
  }


  // Push a server-originated assistant message into the gateway chat. Web clients
  // render it; the WeChat bridge (a gateway WS client) forwards it on `result`.
  function pushToGateway(text, { persist = true, sessionId = GATEWAY_ID } = {}) {
    if (!text) return;
    // The durable write is asynchronous; the live broadcast must not wait for
    // it, but its rejection still has to be observed.
    if (persist) {
      try {
        const pending = appendChatMessage(sessionId, { role: 'assistant', content: text, ts: Date.now() });
        if (pending && typeof pending.then === 'function') {
          pending.then(saved => {
            if (saved === false) logger.warn('gateway_chat_message_not_persisted', { sessionId });
          }, error => logger.warn('gateway_chat_message_persist_failed', {
            sessionId,
            message: error && error.message ? error.message : String(error),
          }));
        }
      } catch (error) {
        // Best-effort: the gateway broadcast below still runs, but the reason
        // the durable write could not start must not vanish.
        logger.warn('gateway_chat_message_persist_failed', {
          sessionId,
          message: error && error.message ? error.message : String(error),
        });
      }
    }
    chatBroadcast(sessionId, { type: 'assistant', message: { content: [{ type: 'text', text }] } });
    chatBroadcast(sessionId, { type: 'result', total_cost_usd: null });
  }

  // A dispatch target must be a real, non-system session.
  function validateDispatchTarget(targetId, fromSessionId = null, allowCommander = false) {
    const hint = fromSessionId ? `; ${dispatchTargetHintFor(fromSessionId)}` : '';
    if (isPlaceholderTarget(targetId)) {
      return { ok: false, error: `"${targetId}" is a placeholder, not a real session id; pick a real id from the available target sessions${hint}` };
    }
    const rec = persistedSessions.get(targetId);
    if (!rec) return { ok: false, error: `Target session "${targetId}" does not exist${hint}` };
    if (rec.type === 'aux' || rec.type === 'gateway') return { ok: false, error: `Cannot dispatch a task to the system session "${targetId}"` };
    if (rec.type === 'commander' && !allowCommander) return { ok: false, error: `Cannot dispatch a task to the Commander session "${targetId}"; only task-board auto-routing may enter the command queue` };
    return { ok: true, rec };
  }

  // Exactly one structured terminal frame per voice-router turn.
  //
  // A live call cannot infer durable admission from assistant prose. The Host
  // therefore states the MCP admission outcome out of band, exactly once.
  //
  // The payload is deliberately narrow. It carries the outcome, admission's
  // proof and the speakable text — never the dispatched instruction, the
  // gateway prompt, a token, a cwd, a target label or a target session id.
  function emitVoiceAdmission(sessionId, turnId, requestId, fields = {}) {
    const key = `${sessionId}\0${turnId}\0${requestId}`;
    if (voiceAdmissionsEmitted.has(key)) return;
    if (voiceAdmissionsEmitted.size >= VOICE_ADMISSION_MEMORY) {
      voiceAdmissionsEmitted.delete(voiceAdmissionsEmitted.values().next().value);
    }
    voiceAdmissionsEmitted.add(key);
    let outcome = VOICE_ADMISSION_OUTCOMES.has(fields.outcome) ? fields.outcome : 'unknown';
    let publicError = fields.error || null;
    if (outcome === 'admitted' && !String(fields.operationId || '').trim()) {
      outcome = 'failed';
      publicError = {
        code: 'operation_id_missing',
        retryable: true,
        publicMessage: '任务提交结果不完整，请稍后重试。',
      };
    }
    const privateValues = [
      sessionId,
      turnId,
      requestId,
      ...(Array.isArray(fields.privateValues) ? fields.privateValues : []),
    ];
    const speechText = sanitizeVoiceSpeech(fields.speechText, { privateValues });
    const error = publicError && typeof publicError === 'object'
      ? {
          code: String(publicError.code || 'voice_admission_failed'),
          retryable: publicError.retryable === true,
          publicMessage: sanitizeVoiceSpeech(publicError.publicMessage, { privateValues })
            || '这条语音任务没有提交成功。',
        }
      : null;
    // An operation id is what "admitted" means. Nothing else may carry one, and
    // an admission without one is not an admission.
    const admitted = outcome === 'admitted';
    chatBroadcast(sessionId, {
      type: 'voice_admission',
      version: VOICE_ADMISSION_VERSION,
      requestId: String(requestId || ''),
      turnId: String(turnId || ''),
      outcome,
      operationId: admitted ? String(fields.operationId || '') || null : null,
      // A deduped replay landed on the same durable operation. That is still an
      // admission — the work is submitted exactly once, not lost.
      duplicate: fields.duplicate === true,
      queueStatus: admitted ? String(fields.queueStatus || '') || null : null,
      speechText,
      error,
    });
  }

  // MCP admission is authoritative. The voice bridge still needs one narrow,
  // structured terminal frame; emit it when the router tool has durably admitted
  // work, never by inspecting assistant prose.
  //
  // The receipt is addressed to the turn that made the call. That turn travels
  // with the admission itself (`callerTurnId`/`callerRequestId`, captured by the
  // router tool runtime at call time) because `_activeTurn` is mutable: an
  // observer that re-reads it after a fast turn switch would answer the wrong
  // call. Callers that predate the metadata still work — they fall back to the
  // live turn — but a voice admission that names a turn is bound to that turn,
  // and one that names an unusable turn is dropped rather than misaddressed.
  function recordRouterAdmission(admission = {}) {
    if (admission.callerSessionId !== VOICE_ROUTER_ID) return;
    const hasExplicitTurn = admission.callerTurnId !== undefined
      || admission.callerRequestId !== undefined;
    const turn = hasExplicitTurn
      ? { turnId: String(admission.callerTurnId || ''), requestId: String(admission.callerRequestId || '') }
      : chatSessions.get(VOICE_ROUTER_ID)?._activeTurn;
    if (!turn?.turnId || !turn?.requestId) {
      if (hasExplicitTurn) {
        logger.warn('voice_admission_correlation_unresolved', {
          operationId: admission.operationId || null,
          hasTurnId: !!turn?.turnId,
          hasRequestId: !!turn?.requestId,
        });
      }
      return;
    }
    const target = persistedSessions.get(admission.targetSessionId);
    emitVoiceAdmission(VOICE_ROUTER_ID, turn.turnId, turn.requestId || '', {
      outcome: 'admitted',
      operationId: admission.operationId,
      duplicate: admission.duplicate === true,
      queueStatus: admission.status || 'admitted',
      speechText: '任务已提交，完成后结果会发回这里。',
      privateValues: [
        admission.targetSessionId,
        target ? cwdForSession(target) : '',
      ],
    });
  }

  // A gateway turn that made no MCP admission is explicitly classified as
  // no_dispatch for the voice caller. WeChat needs no out-of-band frame.
  function handleGatewayTurnComplete(finalText, sessionId = GATEWAY_ID, turnId = '', requestId = '') {
    if (sessionId !== VOICE_ROUTER_ID) return;
    const privateValues = [];
    for (const target of addressableSessions()) {
      privateValues.push(target.id, cwdForSession(target));
    }
    emitVoiceAdmission(sessionId, turnId, requestId, {
      outcome: 'no_dispatch',
      speechText: String(finalText || '').trim(),
      privateValues,
    });
  }
  // Gateway domain owns this handler; chat emits after a gateway session's own turn.
  bus.on('chat:gateway-turn-complete', handleGatewayTurnComplete);

  // Confirmation now stays in the Gateway conversation: the model asks first,
  // then calls MCP only after the user's next explicit confirmation.
  function handleGatewayControl() { return false; }

  // Deliver a confirmed dispatch; terminal targets receive an ephemeral chat.
  async function dispatchToSession(targetId, message, opts = {}) {
    let v = validateDispatchTarget(
      targetId,
      opts.replyTo || null,
      opts.allowCommander === true && opts.queueIfBusy === true && opts.requireIdle === false,
    );
    // Create matching *-ultra-NN workers on demand from the dispatcher's config.
    if (!v.ok) {
      const m = targetId.match(/-ultra-(\d{2})$/);
      if (m && opts.replyTo) {
        const dispatcher = persistedSessions.get(opts.replyTo);
        if (dispatcher && (nameOf(dispatcher?.cli || 'claude') === 'claude' && (dispatcher?.claudeWorkflow === true || dispatcher?.effort === 'ultracode'))) {
          const dir = directories.get(dispatcher.dirId);
          if (dir) {
            const created = await getCreateSessionRecord()({
              dir, cli: dispatcher.cli || 'claude', kind: 'chat',
              label: `⚡ Ultra Worker ${String(parseInt(m[1], 10))}`,
              id: targetId, ephemeral: true,
              model: dispatcher.model || null,
              provider: dispatcher.provider || '',
              effort: 'xhigh',
              rolePrompt: 'You are a MultiCC Ultracode worker. Execute only the self-contained subtask dispatched to you: sync the worktree first, then verify, commit, and merge back to the base branch where possible, and finish with a concise structured report of the changes, verification results, and risks.',
              persistence: 'bestEffort', persistenceSource: 'runtime.dispatch-worker-create',
            });
            if (created.ok) {
              v = validateDispatchTarget(
                targetId,
                opts.replyTo || null,
                opts.allowCommander === true && opts.queueIfBusy === true && opts.requireIdle === false,
              );
            }
          }
        }
      }
    }
    if (!v.ok) return {
      ok: false,
      ...(v.code ? { code: v.code } : {}),
      error: v.error,
    };
    const rec = v.rec;
    const taskContext = getTaskContextHost();
    if (rec.kind === 'chat' && taskContext.requiresTaskShell?.(targetId)) {
      if (!opts.taskShellReceiptId) return taskContext.dispatchTaskShell(targetId, message, opts);
      const rejected = taskContext.guardAdmission(targetId, message, opts);
      if (rejected?.ok === false) return { ...rejected, retryable: false };
    }

    let chatId;
    if (rec.kind === 'chat') {
      chatId = targetId;
    } else {
      // terminal-only target → create/reuse an ephemeral chat in the same directory.
      const created = await getCreateSessionRecord()({
        dir: directories.get(rec.dirId),
        cli: rec.cli || 'claude',
        kind: 'chat',
        label: `${rec.label || targetId} (gw)`,
        id: `${targetId}-gw-chat`,
        ephemeral: true,
        persistence: 'bestEffort', persistenceSource: 'runtime.gateway-chat-create',
      });
      if (!created.ok) return { ok: false, error: `创建临时 chat 失败：${created.error}` };
      chatId = created.id;
    }

    if (opts.requireIdle && isTargetBusy(chatId)) {
      return { ok: false, error: 'target_busy', code: 'target_busy', chatId };
    }
    const ownerSessionId = opts.ownerSessionId || opts.replyTo || GATEWAY_ID;
    const runtime = getOrchestrationRuntime();
    const admitted = await getOrchestrationRuntime().admitDispatch({
      ownerSessionId,
      resultSessionId: ownerSessionId,
      idempotencyKey: opts.idempotencyKey || null,
      // Caller-precomputed id (async dispatches print it into the task text so
      // the worker can receipt by id from any turn). Undefined -> the store
      // generates one; null would defeat the default parameter, hence `||`.
      operationId: opts.operationId || undefined,
      spec: {
        targetId,
        targetLabel: rec.label || '',
        chatId,
        message,
        replyTo: opts.replyTo || null,
        gateway: !opts.replyTo && !opts.oneWay && !opts.remoteMaster,
        oneWay: !!opts.oneWay,
        ...(opts.remoteMaster ? {
          remoteMasterMachineId: opts.remoteMaster.machineId,
          remoteMasterGrantId: opts.remoteMaster.grantId,
          remoteMasterName: opts.remoteMaster.name || '',
          remoteMasterSessionId: opts.remoteMaster.ownerSessionId || '',
        } : {}),
        ...getTaskContextHost().dispatchSpec(opts),
      },
    });
    const dispatchId = admitted.id;
    dispatchRuns.set(dispatchId, {
      targetId,
      chatSessionId: chatId,
      replyTo: opts.replyTo || null,
      ownerSessionId,
      createdAt: admitted.createdAt,
    });
    // Only a synchronous master is actually blocked on the worker. Async mode
    // deliberately releases the master to finish independent work and end its
    // turn; its eventual dispatch.result is the new message that wakes it.
    if (opts.replyTo && opts.resultMode === 'sync'
        && !TERMINAL_DISPATCH_STATUS.has(admitted.status)) {
      addPendingDispatch(opts.replyTo, dispatchId, targetId);
    }
    // Dispatch admission owns its wake-up just like direct chat admission does.
    // Await one canonical scheduler pass so a never-opened chat is claimed and
    // lazily initialized/spawned before route_task reports success. Busy targets
    // remain durably queued; no process is pre-spawned and no parallel turn starts.
    //
    // The admission is already durable by this point. A scheduler pass that
    // throws costs the immediate wake-up and nothing else — the operation stays
    // queued and the next tick claims it — so the failure rides along with the
    // admission rather than replacing it. Reporting failure here would be a
    // false negative: the caller would resubmit work that is already committed
    // and the user would get it twice.
    let wakeupError = admitted.wakeupError || null;
    try {
      await runtime.tick();
    } catch (error) {
      wakeupError = error?.message || String(error);
    }
    if (wakeupError) {
      logger.warn('dispatch_wakeup_deferred', { operationId: dispatchId, targetId, error: wakeupError });
    }
    // Tell the dispatcher WHERE its task landed: sitting in the target's FIFO
    // (and at which position) or already running. A master that learns "queued
    // behind three other tasks" can deliberately re-route; one told only
    // "queued/operation_id" cannot, and re-dispatching blind duplicates work.
    let queue = { state: 'unknown' };
    try {
      const schedule = await getOrchestrationRuntime().sessionScheduler.status(chatId);
      const entryId = `operation:${dispatchId}:request`;
      const queuedEntry = (schedule?.queued || []).find(item => item.entryId === entryId);
      if (queuedEntry) {
        queue = {
          state: 'queued',
          position: queuedEntry.position,
          length: schedule.queued.length,
        };
      } else if (schedule?.active
          && (schedule.active.entryId === entryId || schedule.active.deliveryId === entryId)) {
        queue = { state: 'started' };
      }
    } catch (_) { /* the admission is durable; the hint is best-effort */ }
    let status = admitted.status;
    try {
      status = (await runtime.operations?.get?.(dispatchId))?.status || status;
      if (TERMINAL_DISPATCH_STATUS.has(status)) queue = { state: 'terminal' };
    } catch (_) { /* admission remains durable if the status read fails */ }
    return {
      ok: true,
      chatId,
      taskId: opts.taskId || null,
      operationId: dispatchId,
      status,
      duplicate: !!admitted.idempotent,
      queue,
      ...(wakeupError ? { wakeupError } : {}),
    };
  }

  // A cancelled dispatch must not keep its bookkeeping alive: the run entry
  // would leak (finalizeDispatch never fires for a task that never ran) and
  // the dispatcher's pending list would pin its phase at awaiting_workers for
  // a worker that will never report back.
  function cancelDispatchRun(dispatchId) {
    const run = dispatchRuns.get(dispatchId);
    if (!run) return false;
    dispatchRuns.delete(dispatchId);
    if (run.replyTo) removePendingDispatch(run.replyTo, dispatchId);
    return true;
  }

  // ── Dispatch ↔ currentTask bridge (step 2, idle fix) ──────────────────────────
  // A sync dispatcher is blocked inside dispatch_master, so expose that narrow
  // dependency on its current task. Async dispatches never enter this list:
  // they finish the current master turn and are later woken by a result message.
  function addPendingDispatch(dispatcherId, dispatchId, targetId) {
    if (!dispatcherId) return;
    const cs = chatSessions.get(dispatcherId);
    if (!cs || !cs.currentTask) return;
    cs.currentTask.pendingDispatches = cs.currentTask.pendingDispatches || [];
    if (cs.currentTask.pendingDispatches.some(entry => entry.dispatchId === dispatchId)) return;
    cs.currentTask.pendingDispatches.push({ dispatchId, targetId, sentAt: Date.now() });
    // Phase: still working, but now blocked on workers. Surface as waiting.
    if (cs.currentTask.phase !== 'done') cs.currentTask.phase = 'awaiting_workers';
    // Nudge the dispatcher's status to waiting right away (its own turn may have
    // just ended → it would otherwise flicker to idle before the next status tick).
    // setSessionStatus arrives late in the host (const, after this factory runs),
    // so resolve it through the getter exactly like orchestrationRuntime.
    getSetSessionStatus()(dispatcherId, { status: 'waiting' });
  }
  function removePendingDispatch(dispatcherId, dispatchId) {
    if (!dispatcherId) return 0;
    const cs = chatSessions.get(dispatcherId);
    if (!cs || !cs.currentTask || !cs.currentTask.pendingDispatches) return 0;
    const before = cs.currentTask.pendingDispatches.length;
    cs.currentTask.pendingDispatches = cs.currentTask.pendingDispatches
      .filter(p => p.dispatchId !== dispatchId);
    const remaining = cs.currentTask.pendingDispatches.length;
    // All workers回流 → phase moves on (next turn will re-classify). Don't touch
    // status here; the incoming回流 turn will drive status naturally.
    if (remaining === 0 && cs.currentTask.phase === 'awaiting_workers') {
      cs.currentTask.phase = 'implementing';
    }
    return before - remaining;
  }

  // A dispatched turn finished. Sync and one-way operations complete from the
  // worker's final output. Async success is authoritative only when the worker
  // called dispatch_slave; a normal final response without that tool is a
  // protocol failure, never an implicit success/backflow.
  async function finalizeDispatch(dispatchId, sessionName, finalText) {
    const run = dispatchRuns.get(dispatchId);
    dispatchRuns.delete(dispatchId);
    const operation = await getOrchestrationRuntime().operations.get(dispatchId);
    const targetId = operation?.spec?.targetId || (run ? run.targetId : sessionName);
    const replyTo = operation?.spec?.replyTo || (run && run.replyTo);
    // A worker finished → drop it from the dispatcher's pending list (so the
    // dispatcher's status can leave the background wait once all workers回流).
    if (replyTo) removePendingDispatch(replyTo, dispatchId);
    if (operation && TERMINAL_DISPATCH_STATUS.has(operation.status)) return;
    const resultMode = operation?.spec?.resultMode || null;
    if (resultMode === 'async') {
      await getOrchestrationRuntime().completeDispatch(dispatchId, {
        status: 'failed',
        sessionName,
        text: 'The worker finished without calling dispatch_slave to submit the async receipt.',
        error: 'The worker finished without calling dispatch_slave to submit the async receipt.',
        source: 'missing_dispatch_slave',
      });
      return;
    }
    const completed = await getOrchestrationRuntime().completeDispatch(dispatchId, {
      status: 'completed',
      sessionName,
      text: (finalText || '').trim() || '(this run produced no text output)',
      source: resultMode === 'sync' ? 'sync_final_output' : 'turn_final_output',
    });
    // Compatibility fallback for a dispatch that began before this deployment
    // and therefore has no durable operation record.
    if (!completed.ok && completed.code === 'not_found') {
      const text = (finalText || '').trim() || '(this run produced no text output)';
      if (replyTo && persistedSessions.get(replyTo)) {
        getSessionDelivery().deliverContinuation(replyTo, `[Reply from ${targetId}]\n${text}`);
      } else {
        // Route the legacy fallback back to whichever gateway owns this
        // dispatch, so a voice result never surfaces in the WeChat thread.
        pushToGateway(`[Reply from ${targetId}]\n${text}`, { sessionId: operation?.resultSessionId || GATEWAY_ID });
      }
    }
  }
  // Gateway domain owns this handler; chat emits when a dispatched turn finishes.
  bus.on('chat:dispatch-complete', (dispatchId, sessionName, finalText) => {
    finalizeDispatch(dispatchId, sessionName, finalText)
      .catch(error => console.error(`[multicc/dispatch] finalize ${dispatchId} failed: ${error.message}`));
  });

  return {
    GATEWAY_ID,
    VOICE_ROUTER_ID,
    buildGatewayPrompt,
    pushToGateway,
    validateDispatchTarget,
    handleGatewayTurnComplete,
    handleGatewayControl,
    recordRouterAdmission,
    dispatchToSession,
    cancelDispatchRun,
    finalizeDispatch,
  };
}

module.exports = { createGatewayHost };

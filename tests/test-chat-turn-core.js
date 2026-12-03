'use strict';

const assert = require('node:assert/strict');
const fs = require('fs');
const path = require('path');
const test = require('node:test');

const {
  TurnRequestError,
  normalizeTurnRequest,
  planTurnAdmission,
  createDurableMessageProof,
  createProviderRouteProof,
  evaluateSpawnGuard,
  decideRetry,
  routePostTurn,
  createDeliveryProof,
  acknowledgeDeliveredEffect,
  createTurnRuntimeStore,
  createTurnLifecycle,
  bindTurnUsageAttribution,
  bindRunnerUsageAttribution,
  createRunnerOwnership,
  ownsCurrentRunner,
  assignKillReason,
  recordResultEvent,
  recordCloseResult,
  recordPartialCheckpoint,
  hasMatchingPartialCheckpoint,
  claimDurableUsage,
  evaluatePostTurn,
  claimPostTurn,
} = require('../src/native/binding').chatApi;
const { createProviderBinding } = require('../src/native/binding').providerBinding;
const { redactProviderRouteCapability } = require('../src/native/binding').observability;
const {
  adapterReasoningProgressEvent,
  appendAdapterAssistantText,
  markReplaySafeAssistantEnvelope,
  reconcileBoundaryErrorEnvelope,
  normalizeClaudeAssistantSnapshot,
  normalizeClaudeToolResultContent,
  recoverDispatchFromHistory,
  deriveCloseTurnFacts,
} = require('../src/native/binding').chatTurnEngine;
const { createProviderAttemptRuntime, ProviderAttemptError } = require('../src/native/binding').providerAttemptRuntime;

test('host CLI availability reads the current summary and preserves truthiness', () => {
  const { hostCliAvailable } = require('../src/native/binding').getNative();
  let summary = { codex: { available: 1 }, claude: null };
  const isCliAvailable = hostCliAvailable(() => summary);
  assert.equal(isCliAvailable('codex'), true);
  assert.equal(isCliAvailable('claude'), false);
  assert.equal(isCliAvailable('missing'), false);
  summary = { codex: { available: false }, claude: { available: true } };
  assert.equal(isCliAvailable('codex'), false);
  assert.equal(isCliAvailable('claude'), true);
});

test('the provider attempt error retains its defaults and can be subclassed', () => {
  class DerivedError extends ProviderAttemptError {}
  const error = new DerivedError('invalid attempt', '');
  assert.ok(error instanceof ProviderAttemptError && error instanceof Error && error instanceof DerivedError);
  assert.equal(error.name, 'ProviderAttemptError');
  assert.equal(error.message, 'invalid attempt');
  assert.equal(error.code, 'PROVIDER_ATTEMPT_INVALID');
  assert.throws(() => ProviderAttemptError('invalid'), TypeError);
});

test('the turn request error extends TypeError and retains its code', () => {
  class DerivedError extends TurnRequestError {}
  const error = new DerivedError('proof_missing', 'missing proof');
  assert.ok(error instanceof TypeError && error instanceof TurnRequestError && error instanceof DerivedError);
  assert.equal(error.name, 'TurnRequestError');
  assert.equal(error.message, 'missing proof');
  assert.equal(error.code, 'proof_missing');
});

function runtimeRouteProof(sessionId, turnId) {
  return Object.freeze({
    kind: 'provider-route', resolved: true, sessionId, turnId,
    route: Object.freeze({
      runtimeEpoch: 'epoch-1', decisionId: `decision-${turnId}`,
      routeAttemptId: `attempt-${turnId}`, routeGeneration: 1, attemptNo: 1,
      providerId: 'provider-a', protocol: 'anthropic', model: 'model-a',
      providerRevision: 'revision-a',
    }),
  });
}

test('adapter assistant snapshots preserve every OpenCode text part canonically', () => {
  assert.equal(appendAdapterAssistantText('', 'first'), 'first');
  assert.equal(appendAdapterAssistantText('first', 'second'), 'first\n\nsecond');
});

test('adapter reasoning publishes only normalized display text for sync progress', () => {
  assert.deepEqual(adapterReasoningProgressEvent({
    id: 'reason-1', text: 'inspect protocol', signature: 'must-not-cross', raw: { secret: true },
  }), {
    type: 'reasoning', id: 'reason-1', text: 'inspect protocol', snapshot: true,
  });
  assert.equal(adapterReasoningProgressEvent({ text: { secret: true } }), null);
  assert.equal(adapterReasoningProgressEvent({ text: '' }), null);
});

test('dispatch recovery uses the latest lineage-owned turn after a superseded attempt', () => {
  const operation = { id: 'op-1', requestOutboxId: 'operation:op-1:request' };
  const recovered = recoverDispatchFromHistory([
    {
      role: 'user', content: 'original', turnId: 'turn-1',
      deliveryId: 'operation:op-1:request', originDispatchId: 'op-1',
    },
    {
      role: 'assistant', content: 'partial old output', turnId: 'turn-1',
      partial: true, cancelled: true,
    },
    {
      role: 'user', content: 'replacement', turnId: 'turn-2',
      originDispatchId: 'op-1',
    },
    { role: 'assistant', content: 'replacement completed', turnId: 'turn-2' },
  ], operation);
  assert.deepEqual(recovered, { completed: true, text: 'replacement completed' });
});

test('dispatch recovery fails closed when the latest lineage-owned turn is incomplete', () => {
  const operation = { id: 'op-2', requestOutboxId: 'operation:op-2:request' };
  const recovered = recoverDispatchFromHistory([
    {
      role: 'user', content: 'original', turnId: 'turn-a',
      clientMsgId: 'operation:op-2:request',
    },
    { role: 'assistant', content: 'old success', turnId: 'turn-a' },
    { role: 'user', content: 'replacement', turnId: 'turn-b', originDispatchId: 'op-2' },
    { role: 'assistant', content: 'still partial', turnId: 'turn-b', partial: true },
  ], operation);
  assert.deepEqual(recovered, { completed: false, lastOutput: 'still partial' });
  assert.equal(recoverDispatchFromHistory([
    { role: 'user', content: 'unrelated' },
    { role: 'assistant', content: 'done' },
  ], operation), null);
});

test('历史恢复保留稀疏记录、后续轮次边界及 UTF-16 尾部', () => {
  const request = {};
  const history = Array(500);
  const summary = '🙂' + '甲'.repeat(3999);
  history[20] = { role: 'user', clientMsgId: request, turnId: 9 };
  history[40] = { role: 'assistant', partial: true, content: { toString: () => summary } };
  history[400] = { role: 'user', turnId: '9' };
  history[401] = { role: 'assistant', content: '另一次回复' };
  assert.deepEqual(recoverDispatchFromHistory(history, { id: '调度', requestOutboxId: request }),
    { completed: false, lastOutput: summary.slice(-4000) });
});

test('退出诊断保留持久化结果、信号优先级和宿主对象身份', () => {
  const outcome = {};
  const cs = { cli: 'codex', _resultSaved: true, currentAssistantText: '🙂', currentToolCalls: [], clients: new Set([1]) };
  const options = { code: null, pendingStreamError: '断开', completionOutcome: outcome,
    pendingTransportError: '甲'.repeat(199) + '🙂', isRetry: 1 };
  const facts = deriveCloseTurnFacts(cs, { resultDurable: false }, options);
  assert.equal(facts.kind, 'normal');
  assert.equal(facts.recoveredCodexDisconnect, true);
  assert.equal(facts.diag.resultSaved, false);
  assert.equal(facts.diag.completion, outcome);
  assert.equal(facts.diag.gotText, 2);
  assert.equal(facts.diag.pendingTransportError, options.pendingTransportError.slice(0, 200));
  assert.equal(deriveCloseTurnFacts(cs, {}, { ...options, signal: 'SIGTERM', killReason: '取消' }).kind, 'killed(取消)');
  assert.equal(deriveCloseTurnFacts(cs, {}, { code: '0' }).kind, 'nonzero_exit');
});

test('Claude-compatible content arrays collapse before capability redaction and forwarding', () => {
  const capability = 'pr1.c2Vzc2lvbi0x.cHJveHktcm91dGUtc2VjcmV0';
  const tool = normalizeClaudeToolResultContent([
    { type: 'text', text: capability.slice(0, 18) },
    { type: 'text', text: capability.slice(18) },
  ]);
  assert.doesNotMatch(JSON.stringify(tool), /pr1\./);
  assert.match(tool.text, /REDACTED_PROVIDER_ROUTE/);
  const assistant = normalizeClaudeAssistantSnapshot({
    type: 'assistant',
    message: { content: [
      { type: 'text', text: capability.slice(0, 18) },
      { type: 'text', text: capability.slice(18) },
      { type: 'tool_use', id: 't1', name: 'Bash', input: {} },
    ] },
  }, redactProviderRouteCapability(capability));
  assert.equal(assistant.message.textSnapshot, true);
  assert.doesNotMatch(JSON.stringify(assistant), /pr1\./);
  assert.equal(assistant.message.content.filter(block => block.type === 'text').length, 1);
});

test('only an exact host-detected DeepSeek error envelope avoids the replay fence', () => {
  let id = 0;
  const runtime = createProviderAttemptRuntime({
    runtimeEpoch: 'error-envelope-runtime', nextId: prefix => `${prefix}-${++id}`,
  });
  const route = (sessionId, turnId) => ({
    sessionId, turnId, cli: 'claude', providerId: 'deepseek-empty',
    providerName: 'DeepSeek Flash', protocol: 'anthropic', model: 'deepseek-v4-flash',
    providerRevision: 'deepseek-revision', attemptNo: 1,
  });
  const first = runtime.beginAttempt(route('deepseek-exact', 'turn-exact'));
  const exact = markReplaySafeAssistantEnvelope({
    type: 'assistant', message: { content: [{
      type: 'text',
      text: 'Failed to authenticate. API Error: 403 用户额度不足, 剩余额度: ＄-2.528834',
    }] },
  }, 'claude');
  runtime.observeEvent(first, exact);
  assert.equal(runtime.snapshot('deepseek-exact').replayFence, 'none');

  const second = runtime.beginAttempt(route('deepseek-trailing', 'turn-trailing'));
  const trailing = markReplaySafeAssistantEnvelope({
    type: 'assistant', message: { content: [{
      type: 'text', text: '已经完成第一步。\nAPI Error: 403 用户额度不足',
    }] },
  }, 'claude');
  runtime.observeEvent(second, trailing);
  assert.equal(runtime.snapshot('deepseek-trailing').replayFence, 'visible_output');
});

test('an authoritative error-only snapshot reconciles earlier streamed error deltas', () => {
  let id = 0;
  const runtime = createProviderAttemptRuntime({
    runtimeEpoch: 'streamed-error-runtime', nextId: prefix => `${prefix}-${++id}`,
  });
  const attempt = runtime.beginAttempt({
    sessionId: 'streamed-error', turnId: 'turn-403', cli: 'claude',
    providerId: 'provider-empty', providerName: 'Empty', protocol: 'anthropic',
    model: 'model-empty', providerRevision: 'revision-empty', attemptNo: 1,
  });
  runtime.observeEvent(attempt, {
    type: 'stream_event', event: {
      type: 'content_block_delta', delta: { type: 'text_delta', text: 'Failed to authenticate.' },
    },
  });
  assert.equal(runtime.snapshot('streamed-error').replayFence, 'visible_output');

  const text = 'Failed to authenticate. API Error: 403 用户额度不足, 剩余额度: ＄-2.528834';
  const envelope = reconcileBoundaryErrorEnvelope(runtime, attempt, 'claude', text);
  assert.equal(envelope.httpStatus, 403);
  assert.equal(envelope.body, null);
  assert.equal(runtime.snapshot('streamed-error').replayFence, 'none');
  assert.equal(runtime.snapshot('streamed-error').visibleOutputObserved, false);
});

test('a trailing envelope found only at the turn boundary never reaches the persisted partial', () => {
  // Text-only lanes (kimi, relayed codex/opencode text) have no result-event
  // strip: the boundary is where "answer + API Error: …" must become the answer.
  const cs = { currentAssistantText: 'Pushed main and the tag.API Error: Request rejected (429) · Please try again later.' };
  const envelope = reconcileBoundaryErrorEnvelope(null, null, 'kimi', cs);
  assert.equal(envelope.httpStatus, 429);
  assert.equal(envelope.body, 'Pushed main and the tag.');
  assert.equal(cs.currentAssistantText, 'Pushed main and the tag.');

  const errorOnly = { currentAssistantText: 'API Error: Request rejected (429) · Please try again later.' };
  assert.equal(reconcileBoundaryErrorEnvelope(null, null, 'kimi', errorOnly).body, null);
  assert.equal(errorOnly.currentAssistantText, 'API Error: Request rejected (429) · Please try again later.',
    'an error-only envelope keeps its text so the failed turn still shows the error bubble');

  const clean = { currentAssistantText: 'All done.' };
  assert.equal(reconcileBoundaryErrorEnvelope(null, null, 'kimi', clean), null);
  assert.equal(clean.currentAssistantText, 'All done.');
});

test('provider-cause evidence outranks the proxy generic status at turn close', () => {
  // The relay records "upstream HTTP 429" generically; the CLI's own envelope or
  // error event names the cause ("You have exceeded the 5-hour usage quota…").
  // Both close paths must hand the specific record to the policy — reading the
  // proxy record first made every quota wall a retryable rate limit.
  const processPlan = fs.readFileSync('native/addon/src/turn_process_close.rs', 'utf8');
  const processSpecific = processPlan.indexOf('else if boundary.truthy()?');
  const processFallback = processPlan.indexOf('either(run.get(c"apiErrorRaw")?', processSpecific);
  assert.ok(processSpecific >= 0 && processFallback > processSpecific);
  assert.ok(processPlan.indexOf('either(proxy,', processFallback) > processFallback);
  const proxyFailure = { source: 'proxy_response', httpStatus: 429 };
  const cliEvent = { source: 'codex_event', message: 'quota exceeded' };
  const boundary = { source: 'codex_event', message: 'quota reached at turn close' };
  const classified = [];
  const stop = new Error('classification observed');
  const stream = require('../src/native/binding').getNative().chatStreamFinishApi({
    turnTimeline: {}, attemptRuntime: { snapshot: () => ({}), proxyFailure: () => proxyFailure },
    turnHasSideEffects: () => false, meaningfulTurnOutput: () => false,
    evaluateTurnApiError({ raw }) { classified.push(raw); throw stop; },
  });
  for (const [envelope, apiErrorRaw] of [[boundary, cliEvent], [null, cliEvent], [null, null]]) {
    assert.throws(() => stream.execute({
      sessionName: 'session', cs: { cli: 'codex', currentToolCalls: [] }, persisted: { cli: 'codex' },
      turn: {}, runner: { apiErrorRaw }, autoTurn: {}, envelope,
    }), error => error === stop);
  }
  assert.deepEqual(classified, [boundary, cliEvent, proxyFailure]);

  // The policy then classifies the specific record: a quota wall is never a
  // short retry, with or without the relay status riding along.
  const { normalizeApiError } = require('../src/native/binding').apiErrorPolicy;
  const quotaText = 'You have exceeded the 5-hour usage quota. It will reset at 2026-09-20 18:11:35 +0800 CST.';
  for (const raw of [
    { source: 'codex_event', provider: 'codex', message: quotaText },
    { source: 'codex_event', provider: 'codex', message: quotaText, httpStatus: 429 },
  ]) {
    assert.equal(normalizeApiError(raw, { source: raw.source, provider: raw.provider }).category, 'billing_quota');
  }
});

test('attempt semantic DLP runs before Claude and adapter state mutation', () => {
  const source = fs.readFileSync(path.join(__dirname, '..', 'native', 'addon', 'src', 'host_bridge_ports', 'turn_engine.rs'), 'utf8');
  const claudeStart = source.indexOf('let apply_claude_event =');
  const claudeEnd = source.indexOf('let apply_adapter_event =', claudeStart);
  const claudeBody = source.slice(claudeStart, claudeEnd);
  assert.ok(claudeStart >= 0 && claudeEnd > claudeStart);
  // The Claude decision body is native: assert the scrub port is wired and
  // that the native reducer scrubs before it mutates transcript/tool state.
  assert.match(source, /"scrub"[\s\S]{0,140}c"scrubAttemptStructure"/,
    'the Claude lane must hand semantic DLP to the native reducer as a port');
  assert.match(claudeBody, /c"chatApplyClaudeEvent"/);
  const nativeSource = fs.readFileSync(
    path.join(__dirname, '..', 'native', 'addon', 'src', 'chat_events.rs'), 'utf8');
  const nativeEntry = nativeSource.slice(nativeSource.indexOf('pub(crate) fn apply_claude_event'));
  assert.ok(nativeEntry.indexOf('c"scrub"') < nativeEntry.indexOf('c"currentAssistantText"'),
    'assistant content must be semantically scrubbed before transcript state changes');
  assert.ok(nativeEntry.indexOf('c"scrub"') < nativeEntry.indexOf('c"currentToolCalls"'),
    'tool input must be semantically scrubbed before tool state changes');

  // The adapter decision body is native too. Its scrub port must run before
  // any tool state mutates, including in the nested claude_event path.
  const adapterStart = nativeSource.indexOf('fn apply_adapter_one');
  const adapterEnd = nativeSource.indexOf('fn apply_adapter_event', adapterStart);
  const adapterBody = nativeSource.slice(adapterStart, adapterEnd);
  assert.ok(adapterStart >= 0 && adapterEnd > adapterStart);
  assert.ok(adapterBody.indexOf('c"scrub"') < adapterBody.indexOf('c"currentToolCalls"'),
    'adapter-normalized tool input must be scrubbed before tool state changes');
  assert.match(source, /c"chatApplyAdapterEvent"/,
    'the adapter lane must hand every event to the native reducer');
});

function request(overrides = {}) {
  return normalizeTurnRequest({
    sessionId: 'session-1',
    text: '  complete the task  ',
    cli: 'claude',
    turnCount: 0,
    hasNativeSession: false,
    ...overrides,
  });
}

test('turn request normalizes identity/origin/history without native ids or secrets', () => {
  const turn = request({ deliveryId: ' delivery-1 ', bgTaskIds: ['a', 'a', 'b'] });
  assert.equal(turn.text, 'complete the task');
  assert.equal(turn.requestId, 'delivery-1');
  assert.deepEqual(turn.identity, { clientMsgId: 'delivery-1', deliveryId: 'delivery-1' });
  assert.deepEqual(turn.background.taskIds, ['a', 'b']);
  assert.deepEqual(turn.origin, { kind: 'user', operationId: null });
  assert.deepEqual(turn.launch, { reason: 'request' });
  assert.deepEqual(turn.execution, {
    transport: 'claude-stream', historyIntent: 'first', isFirstTurn: true,
  });
  const serialized = JSON.stringify(turn);
  assert.equal(serialized.includes('cliSessionId'), false);
  assert.equal(serialized.includes('nativeSessionId'), false);
  assert.equal(serialized.includes('secret'), false);
});

test('Claude Exp resumes native history even before the first successful reply', () => {
  for (const turnCount of [0, 1, 34]) {
    for (const hasNativeSession of [true, false]) {
      const turn = request({ cli: 'claude-exp', turnCount, hasNativeSession });
      assert.deepEqual(turn.execution, {
        transport: 'claude-stream',
        historyIntent: hasNativeSession ? 'resume' : 'first',
        isFirstTurn: !hasNativeSession,
      });
    }
  }
  for (const cli of ['claude', 'codex', 'codex-exp', 'opencode']) {
    assert.equal(request({ cli, turnCount: 0, hasNativeSession: true }).execution.isFirstTurn, true);
  }
});

test('history intent is derived from live state and dispatch metadata fails closed', () => {
  // A resume is a conclusion, not a request: it appears only when this session
  // has already taken a turn AND still holds a native session. Callers pass
  // neither forceFirstTurn nor resume — the fields do not exist.
  const turn = request({
    cli: 'codex', turnCount: 4, hasNativeSession: true,
    forceFirstTurn: false, resume: true,
    originDispatchId: 'operation-9', clientMsgId: 'client-9',
  });
  assert.deepEqual(turn.execution, {
    transport: 'cli-process', historyIntent: 'resume', isFirstTurn: false,
  });
  const rotatedAway = request({ cli: 'codex', turnCount: 4, hasNativeSession: false, resume: true });
  assert.deepEqual(rotatedAway.execution, {
    transport: 'cli-process', historyIntent: 'first', isFirstTurn: true,
  });
  assert.deepEqual(turn.origin, { kind: 'dispatch', operationId: 'operation-9' });

  assert.throws(() => request({ cliSessionId: 'native-secret' }), error => (
    error instanceof TurnRequestError && error.code === 'secret_field_forbidden'
  ));
  const continuedDispatch = request({ originDispatchId: 'd1', originContinue: true });
  assert.deepEqual(continuedDispatch.origin, { kind: 'dispatch', operationId: 'd1' });
  assert.deepEqual(continuedDispatch.launch, { reason: 'continue' });
  const continuedTrigger = request({ originTrigger: true, originContinue: true });
  assert.deepEqual(continuedTrigger.origin, { kind: 'trigger', operationId: null });
  assert.deepEqual(continuedTrigger.launch, { reason: 'continue' });
  assert.throws(() => request({ originDispatchId: 'd1', originTrigger: true }), /mutually exclusive/);
});

test('task context is explicit, trusted, and preserved only for routed task starts', () => {
  const request = normalizeTurnRequest({
    sessionId: 'worker-1',
    text: '【任务：新任务】\n完整正文',
    cli: 'codex',
    turnCount: 0,
    hasNativeSession: false,
    taskId: 'tsk-stable',
    taskStart: true,
    taskSource: 'task-board',
    taskText: '完整正文\n<script>alert(1)</script>',
  });
  assert.deepEqual(request.task, {
    id: 'tsk-stable',
    start: true,
    source: 'task-board',
    text: '完整正文\n<script>alert(1)</script>',
  });
  const routed = normalizeTurnRequest({
    sessionId: 'worker-1',
    text: 'tool-routed task',
    taskId: 'tsk-router',
    taskStart: true,
    taskSource: 'router-tool',
    taskText: 'tool-routed task',
  });
  assert.equal(routed.task.source, 'router-tool');
  const legacyCommanderRoute = normalizeTurnRequest({
    sessionId: 'worker-1',
    text: 'legacy Commander marker task',
    taskId: 'tsk-legacy-router',
    taskStart: true,
    taskSource: 'commander-route',
    taskText: 'legacy Commander marker task',
  });
  assert.equal(legacyCommanderRoute.task.source, 'commander',
    'persisted pre-1.2 Commander outbox items remain deliverable after restart');
  assert.throws(() => normalizeTurnRequest({
    sessionId: 'worker-1', text: 'x', taskStart: true, taskId: 'tsk-x',
  }), /trusted task source/);
  assert.throws(() => normalizeTurnRequest({
    sessionId: 'worker-1', text: 'x', taskText: 'body',
  }), /only valid on a task start/);
  const ordinary = normalizeTurnRequest({ sessionId: 'worker-1', text: '普通聊天' });
  assert.deepEqual(ordinary.task, { id: null, start: false, source: null, text: '' });
  // A system-injected auto-provider handoff after an unsafe replay boundary
  // carries a continuation label plus task attribution. It must normalize —
  // rejection burns its outbox retry into dead-letter — but it still cannot
  // START a task.
  const handoff = normalizeTurnRequest({
    sessionId: 'worker-1',
    text: '🔇Zhipu GLM 因上游限额或接口错误中断。请由 火山Codingplan 继续剩余任务。',
    taskId: 'tsk-stable',
    taskSource: 'auto_provider_handoff',
    originContinue: true,
  });
  assert.deepEqual(handoff.task, {
    id: 'tsk-stable', start: false, source: 'auto_provider_handoff', text: '',
  });
  assert.throws(() => normalizeTurnRequest({
    sessionId: 'worker-1', text: '🔇上游 API 已恢复…', taskSource: 'api_recovery',
  }), /unsupported task source/);
  assert.throws(() => normalizeTurnRequest({
    sessionId: 'worker-1', text: 'x', taskId: 'tsk-x',
    taskStart: true, taskSource: 'auto_provider_handoff',
  }), /trusted task source/);
  assert.throws(() => normalizeTurnRequest({
    sessionId: 'worker-1', text: 'x', taskSource: 'mystery-source',
  }), /unsupported task source/);
});

test('turn lifecycle carries canonical task identity into router tool capabilities', () => {
  const normalized = normalizeTurnRequest({
    sessionId: 'commander',
    text: '任务后续',
    taskId: 'tsk-upstream',
    taskStart: false,
    taskSource: 'task-board',
  });
  const turn = createTurnLifecycle(normalized, { turnId: 'turn-followup' });
  assert.deepEqual(turn.task, {
    id: 'tsk-upstream',
    start: false,
    source: 'task-board',
  });
  assert.equal(Object.isFrozen(turn.task), true);
});

test('task identity and provider attribution stay frozen for the admitted turn', () => {
  const normalized = normalizeTurnRequest({
    sessionId: 'worker-1',
    text: 'run the task',
    cli: 'codex',
    taskId: 'task-1',
    taskSource: 'task-board',
  });
  const turn = createTurnLifecycle(normalized, { turnId: 'turn-task-run' });
  assert.deepEqual(turn.task, {
    id: 'task-1',
    start: false, source: 'task-board',
  });

  const binding = bindTurnUsageAttribution(turn, {
    providerId: 'provider-a', providerName: 'Provider A', cli: 'codex',
    protocol: 'openai-responses', model: 'model-a', roleKind: 'main', routeName: 'main',
  });
  const runner = createRunnerOwnership(turn, { runnerId: 'runner-1', kind: 'process' });
  assert.equal(Object.isFrozen(binding), true);
  assert.equal(runner.usageAttribution, binding);
  assert.throws(() => bindTurnUsageAttribution(turn, {
    providerId: 'provider-b', providerName: 'Provider B', cli: 'codex', model: 'model-b',
  }), /already frozen/);
  assert.equal(runner.usageAttribution.providerId, 'provider-a');

  const attemptBinding = bindRunnerUsageAttribution(runner, {
    ...binding,
    runtimeEpoch: 'epoch-1', decisionId: 'decision-1', routeAttemptId: 'attempt-1',
    routeGeneration: 1, attemptNo: 1, providerRevision: 'revision-1',
  });
  assert.equal(attemptBinding.routeAttemptId, 'attempt-1');
  assert.equal(attemptBinding.routeGeneration, 1);
  assert.throws(() => bindRunnerUsageAttribution(runner, {
    ...binding,
    runtimeEpoch: 'epoch-1', decisionId: 'decision-1', routeAttemptId: 'attempt-2',
    routeGeneration: 2, attemptNo: 2, providerRevision: 'revision-1',
  }), /already frozen/);

  const retryRunner = createRunnerOwnership(turn, { runnerId: 'runner-2', kind: 'process' });
  bindRunnerUsageAttribution(retryRunner, {
    providerId: 'provider-b', providerName: 'Provider B', cli: 'codex',
    protocol: 'openai_responses', model: 'model-b', roleKind: 'main', routeName: 'main',
    runtimeEpoch: 'epoch-1', decisionId: 'decision-1', routeAttemptId: 'attempt-2',
    routeGeneration: 2, attemptNo: 2, providerRevision: 'revision-2',
  });
  assert.equal(retryRunner.usageAttribution.providerId, 'provider-b');
  assert.equal(retryRunner.usageAttribution.routeAttemptId, 'attempt-2');
});

test('runner attempt ownership requires one exact proof and attribution tuple', () => {
  const normalized = request({ cli: 'codex' });
  const turn = createTurnLifecycle(normalized, { turnId: 'turn-attempt' });
  const binding = createProviderBinding({
    sessionId: turn.sessionId, cli: 'codex', providerId: 'provider-a', model: 'model-a',
  });
  const proof = createProviderRouteProof(normalized, {
    resolved: true, binding, providerName: 'Provider A', protocol: 'openai_responses',
    runtimeEpoch: 'epoch-1', turnId: turn.turnId, decisionId: 'decision-1',
    routeAttemptId: 'attempt-1', routeGeneration: 1, attemptNo: 1,
    providerRevision: 'revision-1',
  });
  const attempt = Object.freeze({
    sessionId: turn.sessionId, turnId: turn.turnId,
    cli: 'codex',
    runtimeEpoch: 'epoch-1', decisionId: 'decision-1', routeAttemptId: 'attempt-1',
    routeGeneration: 1, attemptNo: 1, providerId: 'provider-a',
    providerName: 'Provider A', protocol: 'openai_responses', model: 'model-a',
    providerRevision: 'revision-1',
  });
  const usageAttribution = {
    providerId: 'provider-a', providerName: 'Provider A', cli: 'codex',
    protocol: 'openai_responses', model: 'model-a', roleKind: 'main', routeName: 'main',
    runtimeEpoch: 'epoch-1', decisionId: 'decision-1', routeAttemptId: 'attempt-1',
    routeGeneration: 1, attemptNo: 1, providerRevision: 'revision-1',
  };
  const runner = createRunnerOwnership(turn, {
    runnerId: 'runner-attempt', providerAttempt: attempt, routeProof: proof, usageAttribution,
  });
  assert.equal(runner.providerRouteProof, proof);
  assert.equal(Object.getOwnPropertyDescriptor(runner, 'providerAttempt').writable, false);
  assert.throws(() => createRunnerOwnership(turn, {
    runnerId: 'runner-mismatch', providerAttempt: attempt, routeProof: proof,
    usageAttribution: { ...usageAttribution, providerId: 'provider-b' },
  }), /must match/);
});

test('Claude host pre-allocation proof preserves legacy resume intent for existing history', () => {
  const turn = request({ cli: 'claude', turnCount: 3, hasNativeSession: true });
  assert.equal(turn.execution.isFirstTurn, false);
  assert.equal(turn.execution.historyIntent, 'resume');
});

test('duplicate delivery wins and a fresh busy runner rejects without interruption effects', () => {
  const turn = request({ deliveryId: 'delivery-1' });
  const duplicate = planTurnAdmission(turn, {
    duplicateSeen: true,
    duplicatePersisted: true,
    runningTurn: true,
  });
  assert.equal(duplicate.decision, 'duplicate');
  assert.equal(duplicate.accepted, true);
  assert.deepEqual(duplicate.trace, ['duplicate-check']);
  assert.deepEqual(duplicate.effects, []);

  const fresh = planTurnAdmission(turn, { sessionExists: true, runningTurn: true });
  assert.equal(fresh.decision, 'reject');
  assert.equal(fresh.reason, 'session-busy');
  assert.deepEqual(fresh.effects, []);
});

test('a new Claude attempt is rejected before persistence while background work owns the old process', () => {
  const turn = request({ cli: 'claude' });
  const blocked = planTurnAdmission(turn, {
    sessionExists: true,
    backgroundWorkActive: true,
  });
  assert.equal(blocked.decision, 'reject');
  assert.equal(blocked.reason, 'background-work-active');
  assert.deepEqual(blocked.effects, []);
  assert.equal(blocked.trace.includes('persistence-plan'), false);

  const claim = fs.readFileSync('native/addon/src/turn_engine/claim.rs', 'utf8');
  assert.match(claim, /background: proxy[\s\S]{0,180}c"hasProcessBackgroundTasks"/);
  const refused = claim.indexOf('本消息尚未执行');
  const allocate = claim.indexOf('let turn_id =');
  assert.ok(refused >= 0 && claim.indexOf('if decision != Admission::Prepare', refused) < allocate && allocate > refused);
});

test('a prior network failure never gates a later continuation or user request', () => {
  const system = request({ originContinue: true });
  const continued = planTurnAdmission(system, { sessionExists: true, networkUnhealthy: true });
  assert.equal(continued.decision, 'prepare');
  assert.equal(continued.effects[0].type, 'persist-user-message');
  const user = request();
  assert.equal(planTurnAdmission(user, { sessionExists: true, networkUnhealthy: true }).decision, 'prepare');
});

test('spawn requires durable message, provider route and runtime claim proofs', () => {
  const turn = request({ requestId: 'request-1' });
  const runtime = createTurnRuntimeStore({ now: () => 100 });
  assert.equal(runtime.claim(turn.sessionId, 'turn-1', {
    cli: turn.cli, transport: turn.execution.transport,
  }).ok, true);
  const binding = createProviderBinding({
    sessionId: turn.sessionId, cli: turn.cli, providerId: 'provider-a',
    model: 'model-a', roleKind: 'main', routeName: 'main',
  });
  assert.throws(() => createProviderRouteProof(turn, { resolved: true }), /concrete provider route/);
  const routeEvidence = {
    resolved: true,
    binding,
    providerName: 'Provider A',
    protocol: 'anthropic',
    runtimeEpoch: 'epoch-1',
    turnId: 'turn-1',
    decisionId: 'decision-1',
    routeAttemptId: 'attempt-1',
    routeGeneration: 1,
    attemptNo: 1,
    providerRevision: 'revision-1',
  };
  const route = createProviderRouteProof(turn, routeEvidence);
  assert.equal(Object.isFrozen(route), true);
  assert.equal(Object.isFrozen(route.route), true);
  assert.throws(() => createProviderRouteProof(turn, {
    ...routeEvidence, token: 'must-never-cross-the-proof-boundary',
  }), /too broad/);
  assert.throws(() => createProviderRouteProof(turn, {
    ...routeEvidence,
    binding: createProviderBinding({
      sessionId: turn.sessionId, cli: turn.cli, providerId: 'auto:balanced',
      model: 'model-a', roleKind: 'main', routeName: 'main',
    }),
  }), /concrete provider route/);
  const missing = evaluateSpawnGuard(turn, {
    message: createDurableMessageProof(turn, { persisted: false }),
    route,
    runtime: runtime.claimProof(turn.sessionId, 'turn-1'),
  });
  assert.equal(missing.ok, false);
  assert.deepEqual(missing.missing, ['durable-user-message']);

  const ready = evaluateSpawnGuard(turn, {
    message: createDurableMessageProof(turn, { persisted: true }),
    route,
    runtime: runtime.claimProof(turn.sessionId, 'turn-1'),
  });
  assert.equal(ready.ok, true);
  assert.deepEqual(ready.effect, {
    type: 'spawn-turn', sessionId: 'session-1', turnId: 'turn-1', cli: 'claude',
    transport: 'claude-stream', historyIntent: 'first',
    route: {
      runtimeEpoch: 'epoch-1', decisionId: 'decision-1', routeAttemptId: 'attempt-1', routeGeneration: 1,
      attemptNo: 1, providerId: 'provider-a', providerName: 'Provider A',
      protocol: 'anthropic', model: 'model-a', providerRevision: 'revision-1',
    },
  });
  const wrongTurnRoute = createProviderRouteProof(turn, { ...routeEvidence, turnId: 'turn-other' });
  assert.deepEqual(evaluateSpawnGuard(turn, {
    message: createDurableMessageProof(turn, { persisted: true }),
    route: wrongTurnRoute,
    runtime: runtime.claimProof(turn.sessionId, 'turn-1'),
  }).missing, ['provider-route']);
});

test('runtime store blocks double turns and requires legal proof-bearing transitions', () => {
  let clock = 1_000;
  const store = createTurnRuntimeStore({ now: () => clock++ });
  assert.equal(store.claim('s1', 't1', { cli: 'codex', transport: 'cli-process' }).ok, true);
  assert.equal(store.claim('s1', 't2').code, 'turn_in_flight');
  assert.deepEqual(store.start('s1', 't1').missing, ['durable-user-message', 'provider-route']);
  assert.equal(store.markMessageDurable('s1', 't1').ok, true);
  assert.equal(store.markProviderRouteResolved('s1', 't1', {
    resolved: true, proof: runtimeRouteProof('s1', 't1'),
  }).ok, true);
  assert.equal(store.start('s1', 't1').state.phase, 'running');
  assert.equal(store.cleanup('s1', 't1').code, 'invalid_transition');
  assert.equal(store.beginCleanup('s1', 't1', { status: 'completed' }).state.phase, 'finishing');
  assert.equal(store.cleanup('s1', 't1').state.phase, 'idle');

  assert.equal(store.claim('s1', 't2', { cli: 'claude', transport: 'claude-stream' }).ok, true);
  assert.equal(store.cleanup('s1', 't1').code, 'stale_turn');
  assert.equal(store.snapshot('s1').turnId, 't2', 'stale cleanup must not erase the new turn');
});

test('provider route failure returns runtime to idle and never leaves running state', () => {
  const store = createTurnRuntimeStore({ now: () => 55 });
  store.claim('s1', 't1', { cli: 'codex', transport: 'cli-process' });
  store.markMessageDurable('s1', 't1');
  const failed = store.markProviderRouteResolved('s1', 't1', { resolved: false, reason: 'provider unavailable' });
  assert.equal(failed.ok, true);
  assert.equal(failed.state.phase, 'idle');
  assert.equal(failed.state.lastOutcome.status, 'failed');
  assert.equal(store.start('s1', 't1').code, 'stale_turn');

  store.claim('s1', 't2', { cli: 'claude', transport: 'claude-stream' });
  const persistenceFailure = store.abortPreparation('s1', 't2', 'message-not-durable');
  assert.equal(persistenceFailure.state.phase, 'idle');
  assert.equal(persistenceFailure.state.lastOutcome.reason, 'message-not-durable');
});

test('preparation lease settles after runner handoff and releases every failure phase', () => {
  const store = createTurnRuntimeStore({ now: () => 77 });
  assert.equal(store.claim('s1', 'failed-before-spawn').ok, true);
  const failed = store.settle('s1', 'failed-before-spawn', {
    status: 'failed', reason: 'message-not-durable',
  });
  assert.equal(failed.ok, true);
  assert.equal(failed.state.phase, 'idle');
  assert.deepEqual(failed.state.lastOutcome, {
    turnId: 'failed-before-spawn', status: 'failed', reason: 'message-not-durable', at: 77,
  });

  assert.equal(store.claim('s1', 'delegated', { cli: 'codex', transport: 'cli-process' }).ok, true);
  store.markMessageDurable('s1', 'delegated');
  store.markProviderRouteResolved('s1', 'delegated', {
    resolved: true, proof: runtimeRouteProof('s1', 'delegated'),
  });
  assert.equal(store.start('s1', 'delegated').ok, true);
  const delegated = store.settle('s1', 'delegated', {
    status: 'delegated', reason: 'cli-process',
  });
  assert.equal(delegated.ok, true);
  assert.equal(delegated.state.phase, 'idle');
  assert.equal(store.claim('s1', 'next-turn').ok, true,
    'the preparation lease must not replace the established runner lifecycle');
});

test('production cutover keeps duplicate, proof and runner ordering explicit', () => {
  const read = (name) => fs.readFileSync(path.join(__dirname, '../native/addon/src/turn_engine', name + '.rs'), 'utf8');
  function ordered(body, ...markers) {
    let last = -1;
    for (const marker of markers) {
      const index = body.indexOf(marker, last + 1);
      assert.ok(index > last, marker);
      last = index;
    }
  }
  const claim = read('claim');
  ordered(claim, 'duplicate_seen:', 'Admission::Duplicate', 'issueTurnId', 'createTurnLifecycle', 'c"claim"');
  const execution = read('execution');
  ordered(execution, 'task_start::select_task', 'claim::claim', 'preparation::start');
  ordered(execution, 'task_start::prepare', 'durableMessageProof', 'invocation::begin');
  const invocation = read('invocation').split("fn route<'a>")[1];
  ordered(invocation, 'baseUsageAttribution', 'markProviderRouteResolved', 'evaluateSpawnGuard', 'bindTurn', 'c"start"', 'runChatTurnStreaming');
  ordered(execution, 'invocation::route', 'spawnProcessTurn', 'preparation::handed_off');
  const preparing = read('task_start/preparation');
  ordered(preparing, 'randomUUID', 'appendChatMessage', 'createDurableMessageProof');
  assert.match(read('admission_finish'), /hasNativeHistory/);
  const invocationSource = fs.readFileSync(
    path.join(__dirname, '..', 'native', 'addon', 'src', 'provider_invocation.rs'), 'utf8');
  assert.match(invocationSource, /method\(router, c"resolveSpawnEnv", &\[session, overrides\]\)/,
    'every physical attempt must resolve its route instead of reusing captured argv/env');
  assert.match(invocationSource,
    /let route_overrides = object\([\s\S]*?\(c"providerId", binding\.get\(c"providerId"\)\?\)[\s\S]*?\(c"model", selected\)[\s\S]*?\.freeze\(\)\?/,
    'the child env must rebuild from the same provider and raw selected model, not a qualified wire model');
  const process = read('process_runner');
  assert.match(process, /proxy_config_failed/);
});

const frozenRetryPolicy = require('./helpers/frozen-file-batch24/retry-policy');
function retryOutcome(api, make) {
  const events = [], sentinel = new RangeError('retry sentinel');
  try {
    const result = api.decideRetry(...make(events, sentinel));
    assert.ok(Object.isFrozen(result));
    return { result, events };
  } catch (error) { return { name: error.name, message: error.message, identity: error === sentinel, events }; }
}

test('retry facade agrees with frozen policy across classifications, caps and scheduling', () => {
  const current = require('../src/native/binding').chatApi;
  const { exercise } = require('./helpers/retry-policy-fixture');
  for (const event of ['completed', 'api-error', 'interrupted', 'codex-stream-disconnect', 'empty-exit', 'provider-route-failed', 'handoff-resume-failed']) for (const cli of ['claude', 'codex', 'CoDeX']) for (const attempt of [0, 1, 10]) for (const blocked of [false, true]) {
    const input = { event, cli, attempt, blocked };
    assert.deepEqual(exercise(current, input), exercise(frozenRetryPolicy, input));
  }
  for (const name of ['DEFAULT_LIMITS', 'DEFAULT_DELAYS']) {
    assert.ok(Object.isFrozen(current[name]));
    assert.deepEqual(current[name], frozenRetryPolicy[name]);
  }
  assert.equal(current.decideRetry.name, frozenRetryPolicy.decideRetry.name);
  assert.equal(current.decideRetry.length, frozenRetryPolicy.decideRetry.length);
});

test('retry facade preserves live getters, spreads, numeric conversion and clock failures', () => {
  const current = require('../src/native/binding').chatApi;
  const compare = make => assert.deepEqual(retryOutcome(current, make), retryOutcome(frozenRetryPolicy, make));
  for (const value of [undefined, null, false, true, 0, 1n, Symbol('input'), '']) {
    compare(() => [value]);
    compare(() => [undefined, value]);
  }
  for (const event of ['completed', 'interrupted', 'api-error']) compare(events => {
    const watch = (name, value) => new Proxy(value, {
      get(target, key, receiver) { events.push([name, String(key)]); return Reflect.get(target, key, receiver); },
      ownKeys(target) { events.push([name, 'keys']); return Reflect.ownKeys(target); },
      getOwnPropertyDescriptor(target, key) { events.push([name, 'descriptor', String(key)]); return Reflect.getOwnPropertyDescriptor(target, key); },
    });
    const limits = { interruptedResume: 10, apiError: 2, get [Symbol('limit')]() { events.push('symbol limit'); return 3; } };
    const deps = watch('deps', { limits: watch('limits', limits), delays: watch('delays', { interruptedResume: 40 }), jitterMs: 20,
      now() { events.push(['clock', this === deps]); return 1000; }, random() { events.push(['sample', this === undefined]); return 0.75; } });
    return [watch('input', { event, cli: 'codex', attempts: watch('attempts', { interruptedResume: 1, apiError: 0 }),
      error: { httpStatus: 503, source: 'claude_result', provider: 'claude' }, context: watch('context', { source: 'claude_result', provider: 'claude', phase: 'before_first_token' }) }), deps];
  });
  for (const value of [null, 0, -1, 0.75, NaN, Infinity, 1n, Symbol('number')]) compare(events => [{ event: 'interrupted' }, {
    now: () => 1000, random: () => value, jitterMs: 20,
    delays: { interruptedResume: { valueOf() { events.push('delay'); return 40; } } },
  }]);
  for (const port of ['now', 'random']) compare((events, sentinel) => [{ event: 'interrupted' }, {
    jitterMs: 20, now: () => 1, random: () => 0.5,
    [port]() { events.push(port); throw sentinel; },
  }]);
  compare(events => {
    let reads = 0;
    return [{ event: 'interrupted' }, { get now() { events.push('now'); return ++reads === 1 ? () => 1 : null; } }];
  });
  const previous = Date.now;
  try {
    for (const value of ['epoch', undefined, 0, 1n, new Date(0)]) {
      Date.now = () => value;
      compare(() => [{ event: 'interrupted' }, { delays: { interruptedResume: 40 }, jitterMs: 20, random: () => 0.75 }]);
    }
  } finally { Date.now = previous; }
});

test('retry API-error scheduling retains classifier identity and nullable delay overrides', () => {
  function loadPolicy(file, classify) {
    const Module = require('node:module');
    const loaded = new Module(file, module);
    loaded.filename = file;
    const actual = Module.createRequire(file);
    loaded.require = id => id.endsWith('/api-error-policy')
      ? { decideApiErrorPolicy: classify }
      : id.endsWith('/native/binding')
        ? { ...actual(id), apiErrorPolicy: { decideApiErrorPolicy: classify } }
        : actual(id);
    loaded._compile(fs.readFileSync(file, 'utf8'), file);
    return loaded.exports;
  }
  function capture(candidate, action, delay) {
    const events = [];
    const raw = {}, context = { source: 'fixture' };
    const decision = { get action() { events.push('action'); return action; }, get reason() { events.push('reason'); return 'refusal'; },
      get attempt() { events.push('attempt'); return 5; }, get delayMs() { events.push('delay'); return delay; },
      get error() { events.push('error'); return { maxAttempts: 3 }; } };
    const deps = { limits: { apiError: 7 }, delays: { apiError: 40 }, jitterMs: 80,
      now() { events.push(['clock', this === deps]); return 1000; }, random() { throw new Error('API retry schedule must suppress jitter'); } };
    const classify = function (error, value, ports) { events.push(['classify', error === raw, value.attempt, value.maxAttempts, ports === deps, this === undefined]); return decision; };
    const frozen = path.join(__dirname, 'helpers/frozen-file-batch24/retry-policy.js');
    const original = path.join(__dirname, '../src/chat/retry-policy.js');
    const api = candidate && !fs.existsSync(original)
      ? require('../src/native/binding').getNative().retryPolicyApi(require('../src/native/binding').getNative(), classify)
      : loadPolicy(candidate ? original : frozen, classify);
    const result = api.decideRetry({ event: 'api-error', error: raw, context, attempts: { apiError: '2' } }, deps);
    assert.equal(result.decision, decision);
    assert.ok(Object.isFrozen(result));
    const snapshot = { ...result }; delete snapshot.decision;
    return { snapshot, events };
  }
  for (const action of ['retry', 'stop']) for (const delay of [undefined, null, 0, 25]) assert.deepEqual(capture(true, action, delay), capture(false, action, delay));
});

test('retry policy bounds API failures and keeps deterministic scheduling', () => {
  const deps = { now: () => 1_000, random: () => 0 };
  const api = decideRetry({
    event: 'api-error',
    error: { httpStatus: 503, source: 'claude_result', provider: 'claude' },
    context: { source: 'claude_result', provider: 'claude', phase: 'before_first_token' },
    attempts: { apiError: 0 },
  }, deps);
  assert.equal(api.action, 'retry-api');
  assert.equal(api.attempt, 1);
  assert.equal(api.delayMs, 1000);
  assert.equal(api.capped, true);
  const exhausted = decideRetry({
    event: 'api-error',
    error: { httpStatus: 503, source: 'claude_result', provider: 'claude' },
    context: { source: 'claude_result', provider: 'claude', phase: 'before_first_token' },
    attempts: { apiError: 2 },
  }, deps);
  assert.equal(exhausted.action, 'fail');
  assert.equal(exhausted.reason, 'retry_budget_exhausted');
  const interrupted = decideRetry({ event: 'interrupted', attempts: { interruptedResume: 9 } }, { now: () => 0 });
  assert.equal(interrupted.action, 'resume');
  assert.equal(interrupted.attempt, 10);
  assert.equal(decideRetry({ event: 'interrupted', attempts: { interruptedResume: 10 } }).reason, 'resume-cap-reached');
  assert.equal(decideRetry({ event: 'interrupted', userStopped: true }).reason, 'user-stopped');
  assert.equal(decideRetry({ event: 'interrupted', killReason: 'shutdown' }).reason, 'explicit-lifecycle-stop');
  assert.equal(decideRetry({ event: 'interrupted', killReason: 'session_delete' }).action, 'fail');
  assert.equal(decideRetry({ event: 'interrupted', hasExplicitWait: true }).action, 'wait');

  const fresh = decideRetry({ event: 'empty-exit', cli: 'codex', attempts: {} }, { now: () => 5 });
  assert.equal(fresh.action, 'retry-fresh');
  assert.equal(fresh.attempt, 1);
  assert.equal(decideRetry({ event: 'empty-exit', cli: 'codex', isRetry: true }).reason, 'fresh-retry-exhausted');
  assert.equal(decideRetry({ event: 'empty-exit', cli: 'claude' }).reason, 'claude-stream-does-not-fresh-retry');
});

test('Codex disconnect continuation remains distinct from Claude and is capped at two', () => {
  const base = {
    event: 'codex-stream-disconnect', hasOutput: true, resultSaved: false,
    hasNativeSession: true, attempts: { codexDisconnect: 1 },
  };
  const codex = decideRetry({ ...base, cli: 'codex' }, { now: () => 0 });
  assert.equal(codex.action, 'resume');
  assert.equal(codex.attempt, 2);
  assert.equal(decideRetry({ ...base, cli: 'codex', attempts: { codexDisconnect: 2 } }).reason,
    'codex-continuation-cap-reached');
  assert.equal(decideRetry({ ...base, cli: 'claude' }).reason, 'codex-continuation-not-applicable');
});

test('native retry decisions preserve cancellation precedence and host scheduling', () => {
  let clocks = 0;
  let samples = 0;
  const deps = { now: () => { clocks++; return 1_000; }, random: () => { samples++; return 0.75; },
    jitterMs: 20, delays: { interruptedResume: 40 } };
  const stopped = decideRetry({ event: 'interrupted', killReason: 'shutdown', hasExplicitWait: true }, deps);
  assert.equal(stopped.reason, 'explicit-lifecycle-stop');
  assert.equal(clocks, 0);
  assert.equal(samples, 0);
  const resume = decideRetry({ event: 'interrupted', attempts: { interruptedResume: 1 } }, deps);
  assert.deepEqual(resume, { action: 'resume', classification: 'interrupted', attempt: 2,
    delayMs: 55, scheduledAt: 1055, cap: 10 });
  assert.ok(Object.isFrozen(resume));
  assert.equal(clocks, 1);
  assert.equal(samples, 1);
  assert.equal(decideRetry({ event: 'empty-exit', cli: 'codex', guardedHandoff: true }).preserveHandoff, true);
});

const legacyPostTurn = require('./helpers/legacy-post-turn-router');

test('回合路由与冻结实现逐字节一致，所有待投递效果均冻结', () => {
  for (const sessionType of ['normal', 'gateway', 'aux', 'commander', undefined]) {
    for (const originDispatchId of ['', ' d ']) {
      for (const handoff of [null, { status: 'pending', completed: 1 }, { id: ' h ', status: 'pending', completed: true }]) {
        for (let mask = 0; mask < 8; mask++) {
          const keys = ['handoff:h', 'dispatch-return:d', 'gateway-turn:t'];
          const receipts = keys.filter((_, bit) => mask & (1 << bit));
          for (const handoffResumeFailure of [true, false]) {
            const input = { sessionType, originDispatchId, handoff, receipts, handoffResumeFailure,
              turnId: ' t ', sessionId: Symbol('s'), requestId: ' \ud800 ',
              finalText: '\udfff\n<<dispatch target="x">>文字' };
            const routed = routePostTurn(input);
            assert.equal(JSON.stringify(routed), JSON.stringify(legacyPostTurn.routePostTurn(input)));
            assert.ok(Object.isFrozen(routed) && Object.isFrozen(routed.effects));
            assert.ok(routed.effects.every(Object.isFrozen));
          }
        }
      }
    }
  }
});

test('路由兼容入口保留读取顺序、异常身份、回执转换和短路', () => {
  const sentinel = new Error('getter');
  function observe(api, invoke, stop = -1) {
    const reads = [];
    const watch = (name, data) => new Proxy(data, { get(target, key, receiver) {
      reads.push(name + '.' + String(key));
      if (reads.length === stop) throw sentinel;
      return Reflect.get(target, key, receiver);
    } });
    try { return { reads, result: invoke(api, watch) }; }
    catch (error) { assert.equal(error, sentinel); return { reads, threw: true }; }
  }
  const current = { routePostTurn, createDeliveryProof, acknowledgeDeliveredEffect };
  const id = {};
  for (const invoke of [
    ...['gateway', 'commander'].map(sessionType => (api, watch) => api.routePostTurn(watch('input', {
      sessionType, turnId: 't', handoff: watch('handoff', { status: 'pending', completed: true, id: 'h' }),
      receipts: watch('receipts', [, Symbol('ignored')]), requestId: Symbol('correlation'),
    }))),
    (api, watch) => api.createDeliveryProof(watch('proof', { effectId: '\ud800', deliveryId: 0n, durable: 1, delivered: true })),
    (api, watch) => api.acknowledgeDeliveredEffect(watch('effect', { effectId: id, requiresDeliveryProof: true }),
      watch('proof', { kind: 'delivery-proof', effectId: id, deliveryId: id, durable: true, delivered: true })),
  ]) {
    const expected = observe(legacyPostTurn, invoke);
    assert.deepEqual(observe(current, invoke), expected);
    for (let stop = 1; stop <= expected.reads.length; stop++) {
      assert.deepEqual(observe(current, invoke, stop), observe(legacyPostTurn, invoke, stop));
    }
  }
  for (const value of [undefined, null, false, 0, 1n, 'x', Symbol('x')]) {
    for (const fn of ['routePostTurn', 'createDeliveryProof']) {
      if (value === null) {
        assert.throws(() => current[fn](value), { name: 'TypeError', message:
          "Cannot read properties of null (reading '" + (fn === 'routePostTurn' ? 'turnId' : 'effectId') + "')" });
      } else {
        assert.deepEqual(current[fn](value), legacyPostTurn[fn](value));
      }
    }
  }
  const receipts = [];
  receipts.map = stringify => new Set([stringify('gateway-turn:t')]);
  assert.deepEqual(routePostTurn({ receipts, turnId: 't', sessionType: 'gateway' }).effects, []);
  receipts.map = null;
  assert.throws(() => routePostTurn({ receipts }), { name: 'TypeError', message: 'receipts.map is not a function' });
});

test('投递证明只接受严格布尔值，确认回执保留原始标识引用', () => {
  const proof = createDeliveryProof({ effectId: Symbol('job'), deliveryId: ' \ud800 ', durable: 1, delivered: true });
  assert.ok(Object.isFrozen(proof));
  assert.deepEqual(proof, { kind: 'delivery-proof', effectId: 'Symbol(job)', deliveryId: '\ud800', durable: false, delivered: true });
  const id = {};
  const effect = { effectId: id, requiresDeliveryProof: true };
  const receipt = { kind: 'delivery-proof', effectId: id, deliveryId: {}, durable: true, delivered: true };
  const ack = acknowledgeDeliveredEffect(effect, receipt);
  assert.ok(Object.isFrozen(ack) && Object.isFrozen(ack.receipt));
  assert.equal(ack.receipt.effectId, id);
  assert.equal(ack.receipt.deliveryId, receipt.deliveryId);
  const rejected = acknowledgeDeliveredEffect(effect, { ...receipt, effectId: {} });
  assert.deepEqual(rejected, { ok: false, code: 'delivery_proof_required' });
  assert.ok(Object.isFrozen(rejected));
});

test('origin dispatch return wins routing and exactly-once receipt prevents redispatch', () => {
  const first = routePostTurn({
    turnId: 't1', sessionId: 'worker', sessionType: 'normal',
    originDispatchId: 'dispatch-1',
    finalText: 'done\n<<dispatch target="another">must not run</dispatch>',
  });
  assert.equal(first.route, 'dispatch-return');
  assert.deepEqual(first.effects.map(effect => effect.type), ['complete-dispatch']);
  assert.equal(first.effects.some(effect => effect.type === 'inspect-dispatch-markers'), false);
  const repeated = routePostTurn({
    turnId: 't1', sessionId: 'worker', sessionType: 'normal',
    originDispatchId: 'dispatch-1', finalText: 'done',
    receipts: ['dispatch-return:dispatch-1'],
  });
  assert.deepEqual(repeated.effects, []);
});

test('typed Commander cannot fan out through assistant markers', () => {
  // Marker-shaped assistant prose is inert. Cross-session execution is MCP-only.
  const direct = routePostTurn({
    turnId: 'commander-direct', sessionId: 'commander-1', sessionType: 'commander',
    finalText: '<<route target="worker-1">do the work</route>>',
  });
  assert.equal(direct.route, 'commander');
  assert.deepEqual(direct.effects, []);
  const directRepeated = routePostTurn({
    turnId: 'commander-direct', sessionId: 'commander-1', sessionType: 'commander',
    finalText: 'same', receipts: ['commander-turn:commander-direct'],
  });
  assert.deepEqual(directRepeated.effects, []);

  const first = routePostTurn({
    turnId: 'commander-turn', sessionId: 'commander-1', sessionType: 'commander',
    originDispatchId: 'taskboard-dispatch-1',
    finalText: '<<dispatch target="worker-1">do the work</dispatch>>',
  });
  assert.equal(first.route, 'dispatch-return');
  assert.deepEqual(first.effects.map(effect => effect.type), ['complete-dispatch']);
  assert.equal(first.effects[0].effectId, 'dispatch-return:taskboard-dispatch-1');

  const repeated = routePostTurn({
    turnId: 'commander-turn', sessionId: 'commander-1', sessionType: 'commander',
    originDispatchId: 'taskboard-dispatch-1', finalText: 'same',
    receipts: ['dispatch-return:taskboard-dispatch-1'],
  });
  assert.deepEqual(repeated.effects, []);
});

test('dispatch/outbox acknowledgement requires matching durable delivery proof', () => {
  const routed = routePostTurn({
    turnId: 't1', sessionId: 'worker', originDispatchId: 'dispatch-1', finalText: 'done',
  });
  const effect = routed.effects[0];
  assert.equal(acknowledgeDeliveredEffect(effect, null).code, 'delivery_proof_required');
  assert.equal(acknowledgeDeliveredEffect(effect, createDeliveryProof({
    effectId: 'wrong', deliveryId: 'outbox-1', durable: true, delivered: true,
  })).code, 'delivery_proof_required');
  const ack = acknowledgeDeliveredEffect(effect, createDeliveryProof({
    effectId: effect.effectId, deliveryId: 'outbox-1', durable: true, delivered: true,
  }));
  assert.deepEqual(ack, {
    ok: true,
    receipt: { type: 'ack-delivery', effectId: 'dispatch-return:dispatch-1', deliveryId: 'outbox-1' },
  });
});

test('assistant append failure never becomes durable and suppresses every post-turn effect', () => {
  const normalized = request({ originDispatchId: 'dispatch-1', originContinue: true });
  const turn = createTurnLifecycle(normalized, { turnId: 'turn-1' });
  const runner = createRunnerOwnership(turn, { runnerId: 'proc-1' });
  const cs = { _activeTurn: turn, _activeRunner: runner };
  const append = () => false; // fault injection: disk append failed
  const persisted = append({ role: 'assistant', content: 'done' });
  const proof = recordResultEvent(turn, runner, {
    current: ownsCurrentRunner(cs._activeTurn, cs._activeRunner, turn, runner),
    persisted,
  });
  assert.equal(proof.ok, false);
  assert.equal(proof.resultDurable, false);
  assert.equal(turn.resultDurable, false);
  assert.equal(evaluatePostTurn(turn, runner, {
    currentTurn: cs._activeTurn, currentRunner: cs._activeRunner,
  }).code, 'result_not_durable');
  assert.deepEqual(turn.lineage, { kind: 'dispatch', operationId: 'dispatch-1' },
    'failed persistence must retain dispatch lineage for recovery');
});

test('Rust-owned turn finality matches plain-object compatibility across retries and claims', () => {
  const originalDecision = (turn, runner, facts) => {
    if (!(facts.currentTurn === turn && facts.currentRunner === runner && turn && runner && runner.turnId === turn.turnId)) return 'stale_runner';
    if (!turn.resultDurable) return 'result_not_durable';
    if (turn.resultRunnerId !== runner.runnerId) return 'result_owned_by_other_runner';
    if (runner.killReason || facts.interrupted === true) return 'turn_interrupted';
    if (facts.apiError === true) return 'api_error_retry_pending';
    if (runner.retryPlanned || facts.retryPlanned === true) return 'retry_pending';
    if (facts.handoffResumeFailure === true) return 'handoff_resume_failed';
    const outcome = runner.completionOutcome;
    if (!(outcome?.version === 1 && outcome.state === 'completed' && outcome.settled === true)) return 'runner_not_completed';
    if (turn.postTurnClaimed) return 'post_turn_already_claimed';
    return null;
  };
  for (let mask = 0; mask < 512; mask++) {
    const turn = createTurnLifecycle(request(), { turnId: 'turn-finality' });
    const plain = { ...turn };
    const runner = createRunnerOwnership(turn, { runnerId: 'runner-\ud800' });
    const other = { ...runner, runnerId: 'runner-other' };
    const activeRunner = mask & 1 ? other : runner;
    const persisted = !!(mask & 2);
    const current = !!(mask & 4);
    const final = !!(mask & 8);
    const operation = mask & 16 ? recordCloseResult : recordResultEvent;
    assert.deepEqual(operation(turn, activeRunner, { current, persisted, final }),
      operation(plain, { ...activeRunner }, { current, persisted, final }));
    assert.equal(turn.resultDurable, plain.resultDurable);
    assert.equal(turn.resultRunnerId, plain.resultRunnerId);
    runner.completionOutcome = { version: 1, state: 'completed', settled: true };
    runner.killReason = mask & 32 ? 'cancelled' : null;
    runner.retryPlanned = !!(mask & 64);
    const facts = { currentTurn: turn, currentRunner: runner,
      apiError: !!(mask & 128), handoffResumeFailure: !!(mask & 256) };
    const plainFacts = { ...facts, currentTurn: plain };
    assert.equal(evaluatePostTurn(turn, runner, facts).code, originalDecision(turn, runner, facts));
    assert.deepEqual(evaluatePostTurn(turn, runner, facts), evaluatePostTurn(plain, runner, plainFacts));
    assert.deepEqual(claimPostTurn(turn, runner, facts), claimPostTurn(plain, runner, plainFacts));
    assert.deepEqual(claimPostTurn(turn, runner, facts), claimPostTurn(plain, runner, plainFacts));
    assert.equal(turn.postTurnClaimed, plain.postTurnClaimed);
  }
});

test('turn state preserves unusual JavaScript values and object identity at the host boundary', () => {
  const turn = createTurnLifecycle(request(), { turnId: 'turn-boundary' });
  for (const value of [undefined, null, -0, NaN, Infinity, '\ud800', 0n, 1n, Symbol('x'), {}, []]) {
    turn.resultDurable = value;
    turn.resultRunnerId = value;
    turn.postTurnClaimed = value;
    assert.ok(Object.is(turn.resultDurable, value));
    assert.ok(Object.is(turn.resultRunnerId, value));
    assert.ok(Object.is(turn.postTurnClaimed, value));
  }
  const identity = {};
  const runner = { turnId: turn.turnId, runnerId: identity, completionOutcome: { version: 1, state: 'completed', settled: true } };
  turn.postTurnClaimed = 0n;
  recordResultEvent(turn, runner, { current: true, persisted: true });
  assert.equal(turn.resultRunnerId, identity);
  assert.equal(claimPostTurn(turn, runner, { currentTurn: turn, currentRunner: runner }).ok, true);
  assert.equal(turn.postTurnClaimed, true);
});

test('turn state preserves mutation order and compatibility with replaced properties', () => {
  const turn = createTurnLifecycle(request(), { turnId: 'turn-order' });
  const runner = { turnId: turn.turnId, get runnerId() { throw new Error('identity unavailable'); } };
  assert.throws(() => recordResultEvent(turn, runner, { current: true, persisted: true }), /identity unavailable/);
  assert.equal(turn.resultDurable, true, 'durability is written before reading runnerId');
  assert.equal(turn.resultRunnerId, null);
  delete turn.resultDurable;
  delete turn.resultRunnerId;
  recordCloseResult(turn, { turnId: turn.turnId, runnerId: 'new' }, { current: true, persisted: true, final: true });
  assert.equal(turn.resultDurable, true);
  assert.equal(turn.resultRunnerId, 'new');
  delete turn.postTurnClaimed;
  const finalRunner = { turnId: turn.turnId, runnerId: 'new', completionOutcome: { version: 1, state: 'completed', settled: true } };
  assert.equal(claimPostTurn(turn, finalRunner, { currentTurn: turn, currentRunner: finalRunner }).ok, true);
  assert.equal(turn.postTurnClaimed, true);
  const frozen = createTurnLifecycle(request(), { turnId: 'turn-frozen' });
  Object.freeze(frozen);
  assert.throws(() => { frozen.resultDurable = true; }, TypeError);
  assert.equal(frozen.resultDurable, false);
});

test('native post-turn guards preserve getter order and short-circuit exceptions', () => {
  const reads = [];
  const turn = { turnId: 't', get resultDurable() { reads.push('durable'); return false; } };
  const runner = { turnId: 't', get runnerId() { throw new Error('not reached'); } };
  const facts = {
    get currentTurn() { reads.push('currentTurn'); return turn; },
    get currentRunner() { reads.push('currentRunner'); return runner; },
    get apiError() { throw new Error('not reached'); },
  };
  assert.equal(evaluatePostTurn(turn, runner, facts).code, 'result_not_durable');
  assert.deepEqual(reads, ['currentTurn', 'currentRunner', 'durable']);
  const brokenFacts = { get currentTurn() { throw new Error('expected getter'); } };
  assert.throws(() => evaluatePostTurn(turn, runner, brokenFacts), /expected getter/);
});

test('superseded and cancelled runners own their kill reason and cannot contaminate a new turn', () => {
  const first = createTurnLifecycle(request(), { turnId: 'turn-old' });
  const oldRunner = createRunnerOwnership(first, { runnerId: 'proc-old' });
  assignKillReason(oldRunner, 'new_user_message');

  const next = createTurnLifecycle(request(), { turnId: 'turn-new' });
  const newRunner = createRunnerOwnership(next, { runnerId: 'proc-new' });
  const cs = { _activeTurn: next, _activeRunner: newRunner };
  assert.equal(recordResultEvent(first, oldRunner, {
    current: ownsCurrentRunner(cs._activeTurn, cs._activeRunner, first, oldRunner),
    persisted: true,
  }).code, 'stale_runner');
  assert.equal(claimPostTurn(first, oldRunner, {
    currentTurn: cs._activeTurn, currentRunner: cs._activeRunner,
  }).code, 'stale_runner');
  assert.equal(newRunner.killReason, null);

  assignKillReason(newRunner, 'user_cancel');
  const afterCancel = createTurnLifecycle(request(), { turnId: 'turn-after-cancel' });
  const afterCancelRunner = createRunnerOwnership(afterCancel, { runnerId: 'proc-after-cancel' });
  cs._activeTurn = afterCancel;
  cs._activeRunner = afterCancelRunner;
  assert.equal(afterCancelRunner.killReason, null);
  assert.equal(evaluatePostTurn(next, newRunner, {
    currentTurn: cs._activeTurn, currentRunner: cs._activeRunner,
  }).code, 'stale_runner');
});

test('API error and planned retry suppress post-turn while preserving dispatch/trigger lineage', () => {
  for (const lineage of [
    { originDispatchId: 'dispatch-9' },
    { originTrigger: true },
  ]) {
    const normalized = request({ ...lineage, originContinue: true });
    const turn = createTurnLifecycle(normalized, { turnId: `turn-${normalized.origin.kind}` });
    const runner = createRunnerOwnership(turn, { runnerId: `runner-${normalized.origin.kind}` });
    const current = { _activeTurn: turn, _activeRunner: runner };
    recordResultEvent(turn, runner, { current: true, persisted: true });
    assert.equal(evaluatePostTurn(turn, runner, {
      currentTurn: current._activeTurn, currentRunner: current._activeRunner, apiError: true,
    }).code, 'api_error_retry_pending');
    runner.retryPlanned = true;
    assert.equal(evaluatePostTurn(turn, runner, {
      currentTurn: current._activeTurn, currentRunner: current._activeRunner,
    }).code, 'retry_pending');
    assert.equal(turn.lineage.kind, normalized.origin.kind);
    assert.equal(turn.launchReason, 'continue');
  }
});

test('only one current durable final result can claim dispatch return', () => {
  const normalized = request({ originDispatchId: 'dispatch-once' });
  const turn = createTurnLifecycle(normalized, { turnId: 'turn-once' });
  const runner = createRunnerOwnership(turn, { runnerId: 'runner-once' });
  runner.completionOutcome = { version: 1, state: 'completed', settled: true };
  const facts = { currentTurn: turn, currentRunner: runner };
  assert.equal(recordCloseResult(turn, runner, { current: true, persisted: true, final: false }).code,
    'not_final_result');
  assert.equal(turn.resultDurable, false, 'partial close persistence is not a final-result proof');
  assert.equal(recordCloseResult(turn, runner, { current: true, persisted: true, final: true }).ok, true);
  let returns = 0;
  if (claimPostTurn(turn, runner, facts).ok) returns++;
  if (claimPostTurn(turn, runner, facts).ok) returns++;
  assert.equal(returns, 1);
  assert.equal(turn.postTurnClaimed, true);
});

test('usage is recorded once when close persistence recovers an initial result append failure', () => {
  const turn = createTurnLifecycle(request(), { turnId: 'turn-usage' });
  const runner = createRunnerOwnership(turn, { runnerId: 'runner-usage' });
  recordResultEvent(turn, runner, { current: true, persisted: false });
  assert.equal(claimDurableUsage(runner, { resultDurable: turn.resultDurable }).code,
    'result_not_durable');
  recordCloseResult(turn, runner, { current: true, persisted: true, final: true });
  let usageWrites = 0;
  if (claimDurableUsage(runner, { resultDurable: turn.resultDurable }).ok) usageWrites++;
  if (claimDurableUsage(runner, { resultDurable: turn.resultDurable }).ok) usageWrites++;
  assert.equal(usageWrites, 1);
  assert.equal(runner.usageRecorded, true);
});

test('failed authoritative usage write leaves the once claim open for a synchronous retry', () => {
  const turn = createTurnLifecycle(request(), { turnId: 'turn-usage-write' });
  const runner = createRunnerOwnership(turn, { runnerId: 'runner-usage-write' });
  recordCloseResult(turn, runner, { current: true, persisted: true, final: true });
  const writeResults = [false, true];
  let writes = 0;
  const record = () => {
    if (runner.usageRecorded) return false;
    const written = writeResults[writes++];
    if (!written) return false;
    return claimDurableUsage(runner, { resultDurable: turn.resultDurable }).ok;
  };
  assert.equal(record(), false);
  assert.equal(runner.usageRecorded, undefined, 'failed disk write must not burn the once claim');
  assert.equal(record(), true);
  assert.equal(runner.usageRecorded, true);
  assert.equal(record(), false);
  assert.equal(writes, 2, 'already-recorded usage must not write a third time');
});

test('Rust usage claims are runner-local and retain the host property contract', () => {
  const turn = createTurnLifecycle(request(), { turnId: 'turn-usage-native' });
  const first = createRunnerOwnership(turn, { runnerId: 'first' });
  const retry = createRunnerOwnership(turn, { runnerId: 'retry' });
  assert.equal(Object.hasOwn(first, 'usageRecorded'), false);
  assert.equal(claimDurableUsage(first, { resultDurable: false }).code, 'result_not_durable');
  assert.equal(Object.hasOwn(first, 'usageRecorded'), false);
  assert.equal(claimDurableUsage(first, { resultDurable: true }).ok, true);
  assert.equal(first.usageRecorded, true);
  assert.equal(claimDurableUsage(first, { resultDurable: true }).code, 'usage_already_recorded');
  assert.equal(claimDurableUsage(retry, { resultDurable: true }).ok, true);
  first.usageRecorded = { marker: true };
  const marker = first.usageRecorded;
  assert.equal(first.usageRecorded, marker);
  assert.equal(claimDurableUsage(first, { resultDurable: true }).ok, true);
  delete first.usageRecorded;
  assert.equal(claimDurableUsage(first, { resultDurable: true }).ok, true);
  const sealed = createRunnerOwnership(turn, { runnerId: 'sealed' });
  Object.preventExtensions(sealed);
  assert.throws(() => claimDurableUsage(sealed, { resultDurable: true }), TypeError);
  assert.equal(sealed.usageRecorded, undefined);
});

test('result event is runner-owned and cannot promote a retry runner partial to final', () => {
  const turn = createTurnLifecycle(request({ cli: 'codex' }), { turnId: 'turn-retry-owner' });
  const first = createRunnerOwnership(turn, { runnerId: 'runner-first' });
  recordResultEvent(turn, first, { current: true, persisted: false });
  assert.equal(first.resultEvent, true);
  assert.equal(turn.resultDurable, false);

  const retry = createRunnerOwnership(turn, { runnerId: 'runner-retry' });
  assert.equal(retry.resultEvent, false, 'runner-local result evidence must not cross retry attempts');
  const partial = recordCloseResult(turn, retry, { current: true, persisted: true, final: retry.resultEvent });
  assert.equal(partial.code, 'not_final_result');
  assert.equal(turn.resultDurable, false);
  assert.equal(turn.resultRunnerId, null);
});

test('shutdown partial checkpoint is durable but never a final result proof', () => {
  const turn = createTurnLifecycle(request(), { turnId: 'turn-checkpoint' });
  const runner = createRunnerOwnership(turn, { runnerId: 'runner-checkpoint' });
  const checkpoint = recordPartialCheckpoint(turn, runner, {
    current: true, persisted: true, checkpointKey: 'sha256-partial-v1',
  });
  assert.equal(checkpoint.ok, true);
  assert.equal(hasMatchingPartialCheckpoint(runner, 'sha256-partial-v1'), true);
  assert.equal(hasMatchingPartialCheckpoint(runner, 'sha256-new-output'), false);
  assert.equal(turn.resultDurable, false);
  assert.equal(evaluatePostTurn(turn, runner, {
    currentTurn: turn, currentRunner: runner,
  }).code, 'result_not_durable');
});

test('production lifecycle uses append return, runner ownership and one guarded post-turn boundary', () => {
  // Turn-finalization composition (persistAssistant / turnFinalizationExecutor /
  // runChatTurn / runner-handoff) now lives in src/chat/turn-engine.js; scan the
  // concatenated host + engine source so host-only negatives and engine positives
  // both resolve.
  const source = fs.readFileSync(path.join(__dirname, '..', 'server.js'), 'utf8')
    + '\n' + fs.readFileSync(path.join(__dirname, '..', 'native', 'addon', 'src', 'host_bridge_ports', 'turn_engine.rs'), 'utf8');
  assert.equal(source.includes('cs._killReason'), false, 'kill reason must not be session-global');
  assert.doesNotMatch(source, /function (?:persistFinalAssistantResult|recordDurableTurnUsage|runDurablePostTurn)\(/,
    'host lifecycle composition must live outside the God file');
  assert.match(source, /createChatHostRuntime\(\{/,
    'server must consume the extracted host runtime through narrow ports');
  const finalizeHostSource = fs.readFileSync(path.join(__dirname, '..', 'native', 'addon', 'src', 'chat_finalize_host.rs'), 'utf8');
  assert.match(finalizeHostSource, /chat_execute_turn_finalization\(/);
  assert.doesNotMatch(finalizeHostSource, /fn (?:apply_effect|execute_unsafe|is_blocked_terminal_effect)\(/);
  const finalizeNativeSource = fs.readFileSync(path.join(__dirname, '..', 'native', 'addon', 'src',
    'chat_finalize_execution.rs'), 'utf8');
  assert.match(finalizeNativeSource, /\.port\(\s*c"persistAssistant",[\s\S]{0,130}\.is_true\(\)\?/,
    '原生收尾执行器必须以真实历史写入返回值确认持久化');
  const finishDir = path.join(__dirname, '../native/addon/src/turn_engine/stream_finish');
  const streamPorts = fs.readFileSync(path.join(finishDir, 'ports.rs'), 'utf8');
  const streamPlan = fs.readFileSync(finishDir + '.rs', 'utf8');
  const streamEffects = fs.readFileSync(path.join(finishDir, 'execution.rs'), 'utf8');
  assert.match(streamPorts, /"persistAssistant"[\s\S]*persist\(p, a\[0\], a\[1\]\)/);
  assert.match(streamPorts, /msg\.set\(c"usage", prop\(prop\(c, c"runner"\)\?, c"pendingUsage"\)/);
  assert.match(streamPorts, /c"persistFinalAssistantResult"/);
  // The durable-result branch is native and two-phase: the engine starts the
  // write, awaits the durable verdict and hands it back to the Rust commit entry.
  assert.match(source, /"requestFinalPersist"[\s\S]{0,160}c"requestFinalPersist"/);
  assert.match(finalizeHostSource, /chat_commit_turn_finalization\(/);
  const nativeEvents = fs.readFileSync(
    path.join(__dirname, '..', 'native', 'addon', 'src', 'chat_events.rs'), 'utf8');
  assert.match(nativeEvents, /if durable \{[\s\S]{0,600}cs\.assign\(c"_resultSaved"/);
  assert.match(streamPorts, /fn post[\s\S]{0,220}c"runDurablePostTurn"/);
  assert.match(source, /c"isCurrentTurnRunner"\)\?\s*\.call_plain\(&\[a\[0\], a\[1\], a\[2\]\]\)/);
  const launch = fs.readFileSync(path.join(__dirname, '../native/addon/src/turn_engine/invocation.rs'), 'utf8');
  const execution = fs.readFileSync(path.join(__dirname, '../native/addon/src/turn_engine/execution.rs'), 'utf8');
  assert.match(launch, /preparation::handed_off/);
  assert.match(execution, /preparation::handed_off/);
  assert.equal((finalizeNativeSource.match(/回复已生成但未能持久化，已停止回流和后续动作。/g) || []).length, 1,
    'stream and process finalizers must share one durable-result failure effect');
  assert.equal(source.includes('turn.resultEvent'), false, 'result events must be runner-owned');
  const closePlan = fs.readFileSync('native/addon/src/turn_process_close.rs', 'utf8');
  const closeEffects = fs.readFileSync('native/addon/src/turn_process_close/execute.rs', 'utf8');
  assert.match(closePlan, /chat_has_partial_checkpoint\(/);
  assert.match(closePlan, /"sameDurablePartial", flag\(p, same\)/);
  assert.match(closePlan, /frozen\(\s*"plan"/);
  assert.match(closeEffects, /c"turnFinalizationExecutor"[\s\S]{0,110}c"execute"[\s\S]{0,80}self\.plan/);
  assert.match(streamPlan, /"sameDurablePartial",[\s\S]{0,210}chat_has_partial_checkpoint\([\s\S]{0,200}arg\(runner\),\s*arg\(checkpoint\)/);
  assert.match(streamPlan, /frozen\(c, "plan", input/);
  assert.match(streamEffects, /call\(p\.get\(c"executor"\)\?, c"execute", &\[plan, context\]\)/);
  assert.match(source, /createChatHostRuntime\(\{[\s\S]{0,500}persistUsage: accumulateTokenUsage/,
    'production host must inject the authoritative usage writer into the coordinator');
  const usageBody = fs.readFileSync(path.join(__dirname, '../native/addon/src/chat_host/coordinator/usage.rs'), 'utf8');
  const write = usageBody.search(/call\(\s*port,\s*c"commit"/);
  const claim = usageBody.indexOf('c"claimDurableUsage"');
  assert.ok(write >= 0 && claim > write, 'main token usage must commit before the in-memory once claim');
  const tokenSource = fs.readFileSync(path.join(__dirname, '../native/addon/src/token_usage.rs'), 'utf8');
  const accumulateStart = tokenSource.indexOf('fn accumulate<');
  const accumulateEnd = tokenSource.indexOf('\nfn get_usage(', accumulateStart);
  const accumulateBody = tokenSource.slice(accumulateStart, accumulateEnd);
  assert.ok(accumulateStart >= 0 && accumulateEnd > accumulateStart, 'Rust accounting owner must exist');
  assert.ok(accumulateBody.indexOf('c"atomicWriteJson"') >= 0, 'durable commit must remain present');
  assert.ok(accumulateBody.indexOf('c"atomicWriteJson"')
    < accumulateBody.indexOf('daily(p, a)'),
  'daily aggregation must derive only after the main usage file commits');
  assert.match(accumulateBody,
    /if let Err\(e\)[\s\S]{0,240}failure\(p, "token_usage_write_failed", e\)\?;[\s\S]{0,80}return flag\(p, false\);/,
    'a failed cumulative write must release the durable usage claim for retry');
  // The planner moved into Rust; the same source-level guarantees are asserted
  // against its new home (native/core/src/chat_finalize.rs).
  const finalizeSource = fs.readFileSync(
    path.join(__dirname, '..', 'native', 'core', 'src', 'chat_finalize.rs'), 'utf8');
  assert.match(finalizeSource, /if !kill_truthy \{[\s\S]{0,400}freeze-interrupted/,
    'unknown interruptions must freeze until an explicit user decision');
  assert.match(finalizeSource, /if durable_after_append \{[\s\S]{0,260}turn_end\("succeeded"\)/,
    'clean streaming completion must still classify immediately');
});

test('handoff, gateway, aux and normal post-turn routes remain explicit', () => {
  const handoff = routePostTurn({
    turnId: 't1', sessionId: 's1', sessionType: 'normal', finalText: 'ok',
    handoff: { id: 'h1', status: 'pending', completed: true },
  });
  assert.deepEqual(handoff.effects.map(effect => effect.type), ['ack-handoff']);
  const handoffRepeated = routePostTurn({
    turnId: 't1', sessionId: 's1', sessionType: 'normal', finalText: 'ok',
    handoff: { id: 'h1', status: 'pending', completed: true }, receipts: ['handoff:h1'],
  });
  assert.equal(handoffRepeated.effects.some(effect => effect.type === 'ack-handoff'), false);
  assert.equal(routePostTurn({ handoffResumeFailure: true }).route, 'handoff-failed');
  assert.equal(routePostTurn({ turnId: 't2', sessionId: 'g', sessionType: 'gateway' }).route, 'gateway');
  assert.equal(routePostTurn({ turnId: 't3', sessionId: 'a', sessionType: 'aux' }).route, 'aux');
  assert.equal(routePostTurn({ turnId: 't3c', sessionId: 'c', sessionType: 'commander' }).route, 'commander');
  assert.equal(routePostTurn({ turnId: 't4', sessionId: 'n', sessionType: 'normal' }).route, 'normal');
});

test('chat core modules import no runtime I/O dependencies', () => {
  const root = path.join(__dirname, '..');
  for (const retired of ['src/chat/post-turn-router.js', 'src/chat/runtime-store.js', 'src/chat/turn-request.js', 'src/chat/turn-lifecycle.js', 'src/chat/host-coordinator.js', 'src/chat/host-runtime.js', 'src/chat/finalize-host.js']) {
    assert.equal(fs.existsSync(path.join(root, retired)), false, retired);
  }
  for (const file of [
    'native/addon/src/post_turn_router.rs', 'native/addon/src/turn_runtime_store.rs', 'native/addon/src/record_facades.rs',
    'native/addon/src/turn_request.rs', 'native/core/src/turn_request.rs',
    'native/core/src/chat_runtime.rs', 'native/addon/src/chat_finalize_host.rs', 'native/addon/src/retry_policy.rs',
    'native/addon/src/chat_host/lifecycle.rs', 'native/addon/src/chat_host/attribution.rs',
  ]) {
    const source = fs.readFileSync(path.join(root, file), 'utf8');
    assert.doesNotMatch(source, /(?:std|tokio)::(?:fs|net|process)|rusqlite|reqwest/, file);
  }
});

test('hard turn-control paths terminalize the provider attempt before teardown or history mutation', () => {
  const source = fs.readFileSync(path.join(__dirname, '..', 'native', 'addon', 'src', 'host_bridge_ports', 'turn_engine.rs'), 'utf8');
  // Resume-mismatch teardown is a native decision now; the JS module only wires
  // the attempt and process effects as ports.
  const rust = fs.readFileSync(
    path.join(__dirname, '..', 'native', 'addon', 'src', 'chat_events.rs'), 'utf8');
  const adapterStart = rust.indexOf('fn apply_adapter_one');
  const adapterEnd = rust.indexOf('fn apply_adapter_event', adapterStart);
  assert.ok(adapterStart >= 0 && adapterEnd > adapterStart);
  const adapterBody = rust.slice(adapterStart, adapterEnd);
  assert.match(adapterBody, /assign_kill_reason\(/);
  for (const code of ['cli_resume_mismatch', 'native_resume_mismatch']) {
    assert.match(adapterBody, new RegExp(`finish_attempt\\(anchor, ports, runner, "${code}"\\)`),
      `${code} teardown must close the provider attempt in the native reducer`);
  }
  assert.ok(adapterBody.indexOf('forward_error(') < adapterBody.indexOf('finish_attempt('),
    'the owned error remains visible before the attempt becomes terminal');
  assert.match(source, /"finishProviderAttempt"[\s\S]{0,160}c"finishProviderAttempt"/,
    'the adapter reducer must close the provider attempt through a host port');

  const { getNative } = require('../src/native/binding');
  assert.equal(getNative().chatWsCommand('clear_history', '', false, false, false, false), 'clearHistory');
  const msg = { type: 'clear_history' }, cs = {}, calls = [];
  const ports = { getChatHistoryRuntime: () => ({ clearHistory: (...args) => calls.push(args) }) };
  getNative().chatHandleSocketMessage(ports, {}, 's', null, {}, cs, msg);
  assert.deepEqual(calls, [['s', msg, cs]]);
  assert.equal(calls[0][2], cs);
  const spawn = fs.readFileSync(path.join(__dirname, '../native/addon/src/turn_engine/process_runner.rs'), 'utf8');
  const required = spawn.indexOf('let required = st.service(c"providers", c"codexProxyConfigRequired"');
  const applied = spawn.indexOf('let applied = st.service(c"providers", c"applyCodexProxyConfig"', required);
  const checked = spawn.indexOf('c"assertCodexProxyConfigApplied"', applied);
  assert.ok(required >= 0 && applied > required && checked > applied);
  assert.match(spawn.slice(checked, checked + 180), /\("required", required\), \("applied", applied\)/);

});

test('tool timing stamps ride in the persisted tools array (replay upgrade)', () => {
  // The DSH timing arc's last gap was server-side: currentToolCalls carried
  // no timing, so every replayed tool was "unknown" forever. The stamps are
  // applied where every claude-shaped event (spawn path, streaming path, and
  // the adapter-synthesized ones) funnels through — the native Claude reducer.
  const source = fs.readFileSync(
    path.join(__dirname, '..', 'native', 'addon', 'src', 'chat_events.rs'), 'utf8');
  // tool_use arrival stamps startedAt on the pushed call…
  assert.match(
    source,
    /tool\.set\(c"startedAt", number\(anchor, now\(anchor\)\?\)\?\)\?;/,
  );
  // …and the matching tool_result stamps endedAt right where result/is_error
  // land, so the persisted tools array carries measured spans for replay.
  assert.match(
    source,
    /tool\.assign\(c"is_error",[\s\S]{0,200}tool\.assign\(c"endedAt", number\(anchor, now\(anchor\)\?\)\?\)\?;/,
  );
});

test('reasoning spans are measured so think time reaches the wall-clock', () => {
  const source = fs.readFileSync(
    path.join(__dirname, '..', 'native', 'addon', 'src', 'chat_events.rs'), 'utf8');
  // The adapter Thinking card carries a real start stamp. It used to have none
  // at all, so every persisted Thinking tool was "unknown" and the wall-clock
  // trajectory could never show the think segment.
  assert.match(
    source,
    /tool\.set\(c"name", text\(anchor, "Thinking"\)\?\)\?;[\s\S]{0,400}tool\.set\(c"startedAt", number\(anchor, now\(anchor\)\?\)\?\)\?;/,
  );
  assert.match(source, /tool\.assign\(c"endedAt", number\(anchor, now\(anchor\)\?\)\?\)\?;/);

  const { closeOpenThinkingTool } = require('../src/native/binding').chatTurnEngine;

  // A lane that never emits the closing frame still gets a measured span when
  // the turn's result lands — reasoning cannot outlive the turn.
  const open = { name: 'Thinking', startedAt: 1000 };
  const cs = { currentToolCalls: [open, { name: 'Bash', startedAt: 5, endedAt: 9 }] };
  closeOpenThinkingTool(cs);
  assert.ok(Number.isFinite(open.endedAt) && open.endedAt >= 1000, 'an open Thinking span is closed');

  // An already-settled Thinking tool is left exactly as it was (never re-stamped).
  const settled = { name: 'Thinking', startedAt: 10, endedAt: 20 };
  closeOpenThinkingTool({ currentToolCalls: [settled] });
  assert.equal(settled.endedAt, 20);

  // A Thinking card with no start (legacy history) stays unmeasured — no
  // fabricated duration, same rule the clients follow.
  const legacy = { name: 'Thinking' };
  closeOpenThinkingTool({ currentToolCalls: [legacy] });
  assert.equal(legacy.endedAt, undefined);

  // Non-reasoning tools are never touched by the thinking settle.
  const bash = { name: 'Bash', startedAt: 1 };
  closeOpenThinkingTool({ currentToolCalls: [bash] });
  assert.equal(bash.endedAt, undefined);

  assert.doesNotThrow(() => closeOpenThinkingTool(undefined));
});

test('a turn refreshes a stale chat cwd before spawning the CLI', () => {
  const body = fs.readFileSync('native/addon/src/turn_engine/task_start/preparation.rs', 'utf8');
  const created = body.indexOf('c"restoreLiveChatSession"');
  const refreshed = body.indexOf('cs.assign(c"cwd"');
  assert.ok(created >= 0 && refreshed > created,
    'the cached cwd must be re-resolved after the chat state exists');
  const sessions = new Map(), clients = new Set(), history = [{ role: 'assistant' }];
  const ports = { chatSessions: sessions, replay: { clientsOf: () => clients },
    taskContextHost: { restore: value => { assert.equal(value, history); return 'task'; } } };
  const restored = require('../src/native/binding').getNative().chatRestoreLiveSession(ports, 's', 'codex', '/work', history);
  assert.equal(restored, sessions.get('s'));
  assert.equal(restored.clients, clients);
  assert.equal(restored._currentTaskId, 'task');
  // The CLI-switch path does the same before reusing the chat state.
  const switchSource = fs.readFileSync('native/addon/src/cli_switch_ports/effects.rs', 'utf8');
  assert.match(switchSource, /chat\.assign\(c"cwd",\s*cwd\)/);
});

// Frozen Node implementation, used only for migration differential checks.
const legacyTurnEffects = (() => {
const clean = value => value == null ? '' : String(value).trim();
const isCompleted = outcome => outcome?.version === 1 && outcome.state === 'completed' && outcome.settled === true;
function ownsCurrentRunner(currentTurn, currentRunner, turn, runner) {
  return !!(
    currentTurn === turn
    && currentRunner === runner
    && turn && runner
    && runner.turnId === turn.turnId
  );
}

function assignKillReason(runner, reason) {
  if (!runner) return false;
  runner.killReason = clean(reason) || null;
  return !!runner.killReason;
}

// Transient event errors may recover (for example Codex housekeeping failures).
// Clear them only after the owning adapter confirms completion, the execution
// boundary settles, and the result is durable. Proxy diagnostics use the same
// completed-turn evidence in the attempt runtime; they are not deleted.
// A boundary error envelope ("Codex 出错：Selected model is at capacity" as
// the assistant text) is provider-owned fault evidence — never clear it.
// A provider error the host surfaced from the CLI's own log (the provider log
// watchdog, `apiErrorRaw.code === 'provider_log_error'`) is the only failure
// signal for an agent that swallows the upstream error and settles the prompt
// with `end_turn`: keep it for the API-error adjudication that drives Auto
// failover. Rust owns this rule since the Node freeze (2026-12-01).
function clearErrorFlagsForSucceededTurn(turn, runner, cs, facts = {}) {
  if (!turn || !runner || turn.resultDurable !== true) return false;
  if (!isCompleted(runner.completionOutcome) || !runner.runnerId || turn.resultRunnerId !== runner.runnerId) return false;
  if (facts.killReason) return false;
  if (facts.code !== undefined && facts.code !== null && facts.code !== 0) return false;
  if (facts.boundaryErrorEnvelope) return false;
  if (runner.apiErrorRaw?.code === 'provider_log_error') return false;
  const hadErrorFlags = !!(runner.sawApiError || runner.apiErrorRaw || runner.adapterError
    || cs?._sawApiError || cs?._adapterError || cs?._codexTransportError || cs?._codexPendingStreamError);
  runner.sawApiError = false;
  runner.apiErrorRaw = null;
  runner.adapterError = null;
  if (cs) {
    cs._sawApiError = false;
    cs._adapterError = null;
    cs._codexTransportError = '';
    cs._codexPendingStreamError = '';
  }
  return hadErrorFlags;
}

function recordResultEvent(turn, runner, facts = {}) {
  if (!turn || !runner || runner.turnId !== turn.turnId || facts.current !== true) {
    return Object.freeze({ ok: false, code: 'stale_runner', resultDurable: !!(turn && turn.resultDurable) });
  }
  runner.resultEvent = true;
  // Durability is monotonic for one turn. A failed later duplicate append must
  // never erase an earlier committed final result.
  if (facts.persisted === true) {
    turn.resultDurable = true;
    turn.resultRunnerId = runner.runnerId;
  }
  return Object.freeze({
    ok: facts.persisted === true,
    code: facts.persisted === true ? null : 'result_not_durable',
    resultDurable: turn.resultDurable,
  });
}

function recordCloseResult(turn, runner, facts = {}) {
  if (!turn || !runner || runner.turnId !== turn.turnId || facts.current !== true) {
    return Object.freeze({ ok: false, code: 'stale_runner', resultDurable: !!(turn && turn.resultDurable) });
  }
  if (facts.final === true && facts.persisted === true) {
    turn.resultDurable = true;
    turn.resultRunnerId = runner.runnerId;
  }
  return Object.freeze({
    ok: facts.final === true && facts.persisted === true,
    code: facts.final !== true ? 'not_final_result'
      : facts.persisted !== true ? 'result_not_durable' : null,
    resultDurable: turn.resultDurable,
  });
}

function recordPartialCheckpoint(turn, runner, facts = {}) {
  if (!turn || !runner || runner.turnId !== turn.turnId || facts.current !== true) {
    return Object.freeze({ ok: false, code: 'stale_runner' });
  }
  const checkpointKey = clean(facts.checkpointKey);
  if (facts.persisted !== true || !checkpointKey) {
    return Object.freeze({ ok: false, code: 'checkpoint_not_durable' });
  }
  runner.partialCheckpointKey = checkpointKey;
  return Object.freeze({ ok: true, code: null, checkpointKey });
}

function hasMatchingPartialCheckpoint(runner, checkpointKey) {
  return !!(runner && runner.partialCheckpointKey && runner.partialCheckpointKey === clean(checkpointKey));
}


return { ownsCurrentRunner, assignKillReason, clearErrorFlagsForSucceededTurn, recordResultEvent, recordCloseResult, recordPartialCheckpoint, hasMatchingPartialCheckpoint };
})();

test('Rust turn mutations match legacy ownership, persistence and error recovery', () => {
  const native = require('../src/native/binding').turnLifecycle;
  // The object carries the provider log watchdog stamp (`code`), so the pool
  // also reaches the "host-surfaced provider error survives" branch.
  const values = [undefined, null, false, true, 0, 1, '', 'x', ' key ', {}, { code: 'provider_log_error' }, Symbol('id')];
  let seed = 19517;
  const pick = () => { seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0; return values[seed % values.length]; };
  for (let i = 0; i < 1400; i++) {
    const turn = { turnId: 't', resultDurable: pick(), resultRunnerId: 'r' };
    const runner = { turnId: i % 7 ? 't' : 'old', runnerId: 'r', completionOutcome: {
      version: 1, state: i % 5 ? 'completed' : 'unknown', settled: i % 4 !== 0 },
      sawApiError: pick(), apiErrorRaw: pick(), adapterError: pick(), partialCheckpointKey: pick() };
    const cs = { _sawApiError: pick(), _adapterError: pick(), _codexTransportError: pick(), _codexPendingStreamError: pick() };
    const facts = { current: i % 3 !== 0, persisted: i % 4 !== 0, final: i % 5 !== 0,
      code: i % 3 ? undefined : pick(), checkpointKey: pick(), killReason: i % 7 ? null : 'cancel' };
    for (const name of ['recordResultEvent', 'recordCloseResult', 'recordPartialCheckpoint', 'clearErrorFlagsForSucceededTurn']) {
      const run = fn => {
        const t = { ...turn }, r = { ...runner }, c = { ...cs };
        const args = name === 'clearErrorFlagsForSucceededTurn' ? [t, r, c, facts] : [t, r, facts];
        return { result: fn(...args), turn: t, runner: r, cs: c };
      };
      assert.deepEqual(run(native[name]), run(legacyTurnEffects[name]), name);
    }
    assert.equal(native.ownsCurrentRunner(turn, runner, turn, runner), legacyTurnEffects.ownsCurrentRunner(turn, runner, turn, runner));
    assert.equal(native.ownsCurrentRunner({ ...turn }, runner, turn, runner), false);
    assert.equal(native.hasMatchingPartialCheckpoint(runner, facts.checkpointKey), legacyTurnEffects.hasMatchingPartialCheckpoint(runner, facts.checkpointKey));
    const r1 = { ...runner }, r2 = { ...runner };
    assert.equal(native.assignKillReason(r1, facts.checkpointKey), legacyTurnEffects.assignKillReason(r2, facts.checkpointKey));
    assert.deepEqual(r1, r2);
  }
});

test('Rust turn mutations keep strict setters, reads, partial writes and reentry', () => {
  const native = require('../src/native/binding').turnLifecycle;
  const sentinel = new Error('turn property sentinel');
  for (const name of ['recordResultEvent', 'recordCloseResult', 'recordPartialCheckpoint', 'clearErrorFlagsForSucceededTurn']) {
    for (const throwAt of [null, 'get:turn.turnId', 'get:runner.runnerId', 'set:turn.resultRunnerId', 'get:facts.persisted', 'set:runner.apiErrorRaw']) {
      const execute = fn => {
        const trace = [];
        const wrap = (value, label) => new Proxy(value, {
          get(obj, key) { const event = `get:${label}.${String(key)}`; trace.push(event); if (event === throwAt) throw sentinel; return obj[key]; },
          set(obj, key, value) { const event = `set:${label}.${String(key)}`; trace.push(event); if (event === throwAt) throw sentinel; obj[key] = value; return true; },
        });
        const turn = wrap({ turnId: 't', resultDurable: true, resultRunnerId: 'r' }, 'turn');
        const runner = wrap({ turnId: 't', runnerId: 'r', sawApiError: true, completionOutcome: { version: 1, state: 'completed', settled: true } }, 'runner');
        const facts = wrap({ current: true, persisted: true, final: true, checkpointKey: ' k ', code: 0 }, 'facts');
        const cs = wrap({}, 'cs');
        const args = name === 'clearErrorFlagsForSucceededTurn' ? [turn, runner, cs, facts] : [turn, runner, facts];
        try { return { result: fn(...args), trace }; }
        catch (error) { return { error, trace }; }
      };
      assert.deepEqual(execute(native[name]), execute(legacyTurnEffects[name]), name);
    }
    for (const fn of [native[name], legacyTurnEffects[name]]) {
      const turn = { turnId: 't', resultDurable: true, resultRunnerId: 'r' };
      const runner = { turnId: 't', runnerId: 'r', completionOutcome: { version: 1, state: 'completed', settled: true } };
      const facts = { current: true, final: true, persisted: true, checkpointKey: 'k' };
      Object.freeze(name === 'recordCloseResult' ? turn : runner);
      const args = name === 'clearErrorFlagsForSucceededTurn' ? [turn, runner, {}, facts] : [turn, runner, facts];
      assert.throws(() => fn(...args), TypeError, `${name} must preserve strict-mode failure`);
    }
  }
  const run = fn => {
    const turn = { turnId: 't' };
    const runner = { turnId: 't', runnerId: 'r', set resultEvent(value) {
      assert.equal(value, true);
      fn(turn, { turnId: 't', runnerId: 'nested', resultEvent: false }, { current: true, persisted: false });
    } };
    return { result: fn(turn, runner, { current: true, persisted: true }), turn };
  };
  assert.deepEqual(run(native.recordResultEvent), run(legacyTurnEffects.recordResultEvent));
  for (const fn of [native.assignKillReason, legacyTurnEffects.assignKillReason]) {
    assert.throws(() => fn(new Proxy({}, { set() { return false; } }), 'cancel'), TypeError);
  }
});

test('已执行或未知的重复投递跳过配置，未启动的持久化投递重新过配置门', async () => {
  const native = require('../src/native/binding').getNative();
  const blocked = { blocked: true, code: 'turn_configuration_pending' };
  const delegated = { delegated: 'admitted' };
  function gate(replay, deps, probe) {
    const driver = native.chatTurnExecution({
      deps, persistedSessions: new Map([['s', {}]]),
      getChatHistoryService: () => ({ hasPersistedDelivery: () => replay }),
      runnerDeliveryHandoff(session, identity) {
        assert.equal(session, 's');
        assert.equal(identity, 'delivery-1');
        return probe;
      },
      getExperimentalTuiChatRuntime: () => ({ owns: () => true, admit: () => 'admitted' }),
    });
    return driver.gate('s', 'text', { deliveryId: 'delivery-1' });
  }
  for (const probe of [null, { known: false }, { known: true, handedOff: true }]) {
    let called = 0;
    assert.deepEqual(await gate(true, { applyPendingConfiguration() { called++; return false; } }, probe), delegated);
    assert.equal(called, 0);
  }
  assert.deepEqual(await gate(false, { applyPendingConfiguration: () => false }), blocked);
  assert.deepEqual(await gate(false, { applyPendingConfiguration: () => true }), delegated);
  assert.deepEqual(await gate(false, {}), delegated);
  let attempts = 0;
  const deps = { applyPendingConfiguration: async () => ++attempts > 1 };
  const probe = { known: true, handedOff: false };
  assert.deepEqual(await gate(true, deps, probe), blocked);
  assert.deepEqual(await gate(true, deps, probe), delegated);
  const error = Error('配置准备失败');
  await assert.rejects(gate(true, { applyPendingConfiguration: async () => { throw error; } }, probe), e => e === error);
});

test('配置等待使用投递背压，其他拒绝保持原有处理', async () => {
  const driver = require('../src/native/binding').getNative().chatTurnExecution({ logger: { warn() {} } });
  const run = async (session, _text, opts, gate) => driver.begin(session, opts, gate).result;
  await assert.rejects(run('s', 'text', { deliveryId: 'delivery-1' },
    { blocked: true, code: 'turn_configuration_pending' }),
  error => error.code === 'turn_configuration_pending' && error.backpressure === true);
  assert.equal(await run('s', 'text', {}, { blocked: true, code: 'turn_configuration_pending' }), false);
  assert.equal(await run('s', 'text', { deliveryId: 'delivery-1' }, { blocked: true }), false);
  await assert.rejects(run('s', 'text', { deliveryId: 'delivery-1' },
    { blocked: true, code: 'task_archived' }),
  error => error.code === 'task_archived' && error.retryable === false);
});

test('准备失败只对已经激活的回合执行一次取消，并按运行器交接状态归还租约', async () => {
  const calls = [];
  const driver = require('../src/native/binding').getNative().chatTurnExecution({
    getSessionWorkHost: () => ({ cancelActiveTurn: (...args) => calls.push(['cancel', ...args]) }),
    logger: { warn() {}, error() {} },
    recordDeliveryProbe: (...args) => calls.push(['probe', ...args]),
    turnProgressHeartbeat: { stop: () => calls.push(['stop']) },
    chatTurnPreparationRuntime: { settle: () => calls.push(['settle']) },
    turnTiming: { abort: () => calls.push(['abort']), drop: () => calls.push(['drop']) },
  });
  const preparation = { session: 's', turnId: 't', activated: false, open: true, failure: 'preparation-failed' };
  const context = { cs: { _activeTurn: {} }, preparation };
  await driver.settle(context);
  assert.deepEqual(calls, []);
  preparation.activated = true;
  await driver.settle(context);
  await driver.settle(context);
  assert.deepEqual(calls, [['cancel', 's', { source: 'preparation_failed', reason: preparation.failure, killReason: preparation.failure }]]);
  assert.equal(context.cs._activeTurn, null);
  driver.release(context);
  assert.deepEqual(calls.slice(1).map(call => call[0]), ['probe', 'stop', 'settle', 'abort', 'drop']);
  calls.length = 0;
  preparation.runnerHandedOff = true;
  assert.equal(driver.failed(context, Error('after handoff')), true);
  driver.release(context);
  assert.deepEqual(calls.map(call => call[0]), ['probe']);
  assert.equal(calls[0].at(-1).handedOff, true);
});

// The close handler used to derive hasTurnOutput before awaiting the buffered
// result's durable append. A Codex transport disconnect followed by a result
// with no text/tools therefore looked like an empty exit; the old synchronous
// result handler had already flipped _resultSaved by then.
test('close facts judge a recovered Codex disconnect only after the durable append', () => {
  const fs = require('node:fs');
  const path = require('node:path');
  const facts = (cs, pendingStreamError = '') => deriveCloseTurnFacts(cs, { resultDurable: true }, {
    sessionName: 's', pid: 1, code: 0, signal: null, durMs: 1, killReason: null,
    completionOutcome: { state: 'completed' }, isRetry: false, pendingStreamError,
  });
  const pendingWrite = { cli: 'codex', _resultSaved: false, currentAssistantText: '',
    currentToolCalls: [], clients: new Set(), _codexRecoveredDisconnect: true };
  // Before the await the row is not durable yet: this is the wrong answer that
  // the source order below forbids.
  assert.equal(facts({ ...pendingWrite }, 'stream disconnected before completion').recoveredCodexDisconnect, false);
  // After the write confirms, the same turn is a recovered disconnect, not an
  // empty exit.
  const confirmed = { ...pendingWrite, _resultSaved: true };
  const after = facts(confirmed, 'stream disconnected before completion');
  assert.equal(after.hasTurnOutput, true);
  assert.equal(after.recoveredCodexDisconnect, true);
  assert.equal(after.kind, 'normal');
  assert.equal(after.diag.resultSaved, true);
  // Structural guard: the derivation must sit after the awaited durable commit.
  const source = fs.readFileSync(path.join(__dirname, '..', 'native', 'addon', 'src', 'host_bridge_ports', 'turn_engine.rs'), 'utf8');
  const commit = source.indexOf('let committed = call(eng.get(c"driver")?, c"commit"');
  const derive = source.indexOf('c"chatFinishProcessClose"', commit);
  assert.ok(commit >= 0 && derive > commit, 'close facts are derived after the pending append settles');
});

test('chat WS share gate matches the retired policy and detects unsafe mutations', () => {
  const { getNative } = require('../src/native/binding');
  const reference = (type, permission) => {
    if (type === 'ping') return 'pong';
    if (permission === 'view') return 'ignore';
    if (permission === 'operate' && !['user_message', 'cancel', 'typing'].includes(type)) return 'ignore';
    return 'continue';
  };
  const types = ['ping', 'user_message', 'cancel', 'typing', 'clear_history', '', 'PING', 'other'];
  const permissions = ['', 'view', 'operate', 'other'];
  const native = getNative();
  const corpus = permissions.flatMap(permission => types.map(type => ({ type, permission })));
  for (const { type, permission } of corpus) {
    assert.equal(native.chatWsControlAction(type, permission), reference(type, permission), `${permission}/${type}`);
  }
  const mutations = [
    ({ type, permission }) => permission === 'view' ? 'ignore' : reference(type, permission),
    ({ type, permission }) => permission === 'operate' && type === 'clear_history' ? 'continue' : reference(type, permission),
  ];
  for (const mutation of mutations) {
    assert.ok(corpus.some(input => mutation(input) !== reference(input.type, input.permission)), 'corpus catches mutation');
  }
});

test('常驻发送使用本轮的运行器、时间线和原生会话；被替换后忽略迟到的结束事件', () => {
  const native = require('../src/native/binding').getNative();
  const cs = { cli: 'claude', cwd: '/work', chatTurnCount: 1 };
  const persisted = { cli: 'claude', dirId: 'd' };
  const provider = { name: 'claude' }, turn = { turnId: 't' };
  const trace = [];
  let config, onEvent, onTiming, hooks;
  const ports = {
    env: {}, crypto: { randomUUID: () => 'native-id', randomBytes: () => Buffer.alloc(6, 1) },
    getPort: () => 30, getClaudeOfficialViaProxy: () => false,
    providerRouterRuntime: { buildChildEnv: (_, __, env) => ({ env }) },
    providers: { prepareResidentChildEnv() {}, settingsOverrideFor: () => '/settings' },
    secretsVault: { applyEnvOverlay() {} }, claudeSettingsExtra: () => ({}),
    rememberActiveCliState() {}, savePersistedSessionsBestEffort: reason => trace.push(reason),
    spawnContractOf: () => 'digest',
    chatStream: {
      ensure(_, options) { config = options; }, status: () => ({ pid: 41 }),
      send(_, payload, event, options) { assert.equal(payload, 'prompt'); onEvent = event; onTiming = options.onTiming; return 9; },
    },
    createAdapterCompletion: () => ({}), createRunnerOwnership: (_, spec) => spec,
    isCurrentTurnRunner: (chat, activeTurn, runner) => chat === cs && chat._activeTurn === activeTurn && chat._activeRunner === runner,
    attemptRuntime: { acceptEvent: () => true }, applyAdapterChatEvent: () => trace.push('event'),
    turnTiming: { markFirstByte: () => trace.push('byte'), markSent: () => trace.push('sent'), markSpawned: () => trace.push('spawned') },
    managedContext: { contextSent: () => trace.push('context') }, getWorkspaceAdmission: () => null,
    finalizeCompletionStream(pending, callbacks) { assert.equal(pending, 9); hooks = callbacks; },
    logger: { error: event => trace.push(event) },
  };
  const prepared = { invocation: { cmd: 'claude', args: ['a'], payload: 'prompt', sdkOptions: {} },
    binding: { providerId: 'p' }, attempt: { routeAttemptId: 'r' }, invocationEnvelope: { historyHandle: { isFirstTurn: true } } };
  assert.equal(native.chatRunStreaming(ports, { sessionName: 's', cs, persisted, prepared, provider, turn }), true);
  assert.deepEqual(config.baseArgs, ['a', '--settings', '/settings']);
  assert.equal(config.resume, false);
  assert.equal(config.sessionId, 'native-id');
  assert.equal(cs._activeRunner, hooks.runner);
  config.onNewSessionId('captured');
  assert.equal(persisted.cliSessionId, 'captured');
  onTiming('spawned'); onTiming('sent'); onEvent({});
  const replacement = cs._activeRunner = {};
  onEvent({});
  hooks.onFinalizeError(new Error('旧轮次'));
  assert.equal(cs._activeRunner, replacement);
  assert.deepEqual(trace, ['runtime.streaming-session-id-allocate', 'runtime.streaming-session-id-capture',
    'spawned', 'sent', 'context', 'byte', 'event', 'chat_stream_finalize_failed']);
});

test('子进程启动后若接线异常，保留写租约直到进程组结束，并把原异常交给调用方', async () => {
  const native = require('../src/native/binding').getNative();
  const { EventEmitter } = require('node:events');
  const failure = new Error('进程已创建，接线失败');
  const child = Object.assign(new EventEmitter(), { pid: 41 });
  const lease = {}, trace = [];
  let finish;
  const ports = {
    env: {}, crypto: { randomBytes: () => Buffer.alloc(8) }, getPort: () => 30,
    providerRouterRuntime: { buildChildEnv: () => ({ env: {} }) }, providers: { releaseCodexProxyConfig: () => trace.push('release-config') },
    resolveCliRelayTarget: () => null, processSpawnArgs: () => [],
    createAdapterCompletion: () => ({}), createRunnerOwnership: (_, spec) => spec,
    finishProviderAttempt: (_, outcome, facts) => trace.push([outcome, facts.reasonCode]),
    getWorkspaceAdmission: () => ({ starting() {}, acquireProcessWriter: () => lease,
      annotateWriterPid(s, w, pid) { assert.equal(w, lease); trace.push([s, pid]); },
      finishProcessWriter(s, w) { assert.equal(w, lease); trace.push(['released', s]); } }),
    getWriterGroup: () => ({ whenGroupEmpty(pid, done) { assert.equal(pid, 41); finish = done; } }),
    spawn: () => child,
    routerToolHost: { spawnProcess(spec) { spec.spawn('cli', [], {}); throw failure; } },
  };
  const cs = { cli: 'custom', cwd: '/work' }, persisted = { cli: 'custom' };
  const prepared = { invocation: { cmd: 'cli' }, binding: {}, attempt: {}, invocationEnvelope: { historyHandle: { isFirstTurn: true } } };
  assert.throws(() => native.chatSpawnProcess(ports, { sessionName: 's', cs, persisted, prepared, provider: {}, turn: {} }), e => e === failure);
  await new Promise(resolve => setImmediate(resolve));
  assert.deepEqual(trace, ['release-config', ['failed', 'process_spawn_failed'], ['s', 41]]);
  child.emit('close'); assert.equal(typeof finish, 'function');
  finish();
  assert.deepEqual(trace.at(-1), ['released', 's']);
  assert.equal(cs._activeRunner, undefined);
});

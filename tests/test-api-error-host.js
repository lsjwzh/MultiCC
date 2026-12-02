'use strict';

const assert = require('node:assert/strict');
const test = require('node:test');
const { createApiErrorHost } = require('../src/native/binding').chatApi;
const { createApiErrorPolicyRuntime, detectErrorEnvelope, decideApiErrorPolicy } = require('../src/native/binding').apiErrorPolicy;
const { createChatTurnEngine } = require('../src/native/binding').chatTurnEngine;
const { createProviderAttemptRuntime } = require('../src/native/binding').providerAttemptRuntime;
const { createTestChatHub } = require('./helpers/native-chat-hub');

function decision(overrides = {}) {
  return {
    action: 'retry',
    reason: 'bounded_retry',
    attempt: 1,
    delayMs: 1_000,
    retryAt: 2_000,
    duplicate: false,
    error: {
      category: 'provider_transient',
      provider: 'claude',
      code: null,
      httpStatus: 503,
      retryable: true,
      retryAfterMs: null,
      safeToRetry: true,
      phase: 'before_first_token',
      partialOutput: false,
      maxAttempts: 2,
      userAction: '稍后重试',
      sanitizedMessage: 'service unavailable',
      rootCause: 'service unavailable',
      ...overrides.error,
    },
    ...overrides,
  };
}

function harness(options = {}) {
  const logs = [];
  const taskWrites = [];
  const broadcasts = [];
  const statuses = [];
  const timers = [];
  const records = new Map([['session-1', {
    dirId: 'dir-1',
    summary: 'task',
    taskState: { goal: 'repair' },
  }]]);
  let nextDecision = options.nextDecision || (() => decision());
  const policy = {
    evaluate(raw, context) { return nextDecision(raw, context); },
    recordSuccess(provider, context) { logs.push({ event: 'success', provider, context }); },
    snapshot() { return { circuits: [] }; },
  };
  const host = createApiErrorHost({
    policy,
    logger: {
      info(event, fields) { logs.push({ event, fields }); },
      warn(event, fields) { logs.push({ event, fields }); },
      error(event, fields) { logs.push({ event, fields }); },
    },
    persistedSessions: records,
    replay: createTestChatHub().hub,
    setTaskState: (sessionId, patch, writeOptions) => {
      taskWrites.push({ sessionId, patch, writeOptions });
    },
    chatBroadcast: (sessionId, payload) => broadcasts.push({ sessionId, payload }),
    setSessionStatus: (sessionId, status) => statuses.push({ sessionId, status }),
    clearIncrementalSave: sessionId => logs.push({ event: 'clear', sessionId }),
    isCurrentTurnRunner: (state, turn, runner) => state._activeRunner === runner
      && state._activeTurn === turn,
    isShuttingDown: () => false,
    recordProviderFailure: options.recordProviderFailure,
    proxyFailureForAttempt: options.proxyFailureForAttempt,
    now: typeof options.now === 'function' ? options.now : () => 1_000,
    setTimeout: (callback, delay) => {
      const timer = { callback, delay, unref() {} };
      timers.push(timer);
      return timer;
    },
    clearTimeout: timer => { timer.cleared = true; },
  });
  return {
    host, logs, taskWrites, broadcasts, statuses, timers,
    decideWith(fn) { nextDecision = fn; },
  };
}

test('turn policy decision persists stable state and duplicate delivery does not rebroadcast', () => {
  const h = harness();
  const state = {};
  const turn = { turnId: 'turn-1' };
  const runner = {};
  h.host.evaluateTurnApiError({
    sessionName: 'session-1', cs: state, persisted: { cli: 'claude' },
    turn, runner, raw: { httpStatus: 503 }, phase: 'before_first_token',
  });
  h.decideWith(() => decision({ duplicate: true }));
  h.host.evaluateTurnApiError({
    sessionName: 'session-1', cs: state, persisted: { cli: 'claude' },
    turn, runner, raw: { httpStatus: 503 }, phase: 'before_first_token',
  });
  assert.equal(h.taskWrites.length, 2);
  assert.equal(h.broadcasts.length, 2, 'only the first decision emits policy + warning events');
  assert.equal(h.broadcasts[0].payload.type, 'api_error_policy');
  assert.equal(h.taskWrites[0].patch.apiError.category, 'provider_transient');
  assert.equal('sanitizedMessage' in h.taskWrites[0].patch.apiError, false);
  assert.equal(h.taskWrites[0].patch.apiError.rootCause, 'service unavailable');
  assert.match(h.broadcasts[1].payload.message, /根因：service unavailable/);
});

test('stream host rejects a reused Claude handoff failure before policy and Auto failover', async () => {
  const h = harness();
  let evaluateCalls = 0;
  let failovers = 0;
  let retriesScheduled = 0;
  const handoffs = [];
  const finalizerBroadcasts = [];
  const noop = () => {};
  let attemptId = 0;
  const attemptRuntime = createProviderAttemptRuntime({
    runtimeEpoch: 'handoff-error-runtime', nextId: prefix => `${prefix}-${++attemptId}`,
  });
  const engine = createChatTurnEngine({
    getExperimentalTuiChatRuntime: () => null,
    persistedSessions: new Map(),
    chatSessions: new Map(),
    replay: createTestChatHub().hub,
    logger: { warn: noop, info: noop, error: noop },
    chatBroadcast: (sessionId, payload) => finalizerBroadcasts.push({ sessionId, payload }),
    cancelClassify: noop,
    emitTurnOutcome: noop,
    classifyTurnEnd: noop,
    turnProgressHeartbeat: { stop: noop },
    meaningfulTurnOutput: () => false,
    turnHasSideEffects: () => false,
    evaluateTurnApiError(input) {
      evaluateCalls += 1;
      return h.host.evaluateTurnApiError(input);
    },
    scheduleOwnedRetry: () => { retriesScheduled += 1; },
    isCurrentTurnRunner: (state, turn, runner) =>
      state._activeTurn === turn && state._activeRunner === runner,
    assistantCheckpointKey: () => null,
    getChatHistoryRuntime: () => ({ clearIncrementalSave: noop }),
    userInputSignalHost: { withSnapshotAsync: async (_id, fn) => fn(), activateTurnAsync: async () => {} },
    setSessionStatus: noop,
    getSessionWorkHost: () => ({ turnFailed: noop, turnSucceeded: noop }),
    runDurablePostTurn: noop,
    persistFinalAssistantResult: () => false,
    recordDurableTurnUsage: () => false,
    providerAttemptRuntime: attemptRuntime,
    autoProviderRuntime: {},
    autoProviderHandoff: { async schedule(input) { handoffs.push(input); return { scheduled: true }; } },
    codexRolloutGuard: { sweepExpiredArchives: noop },
    opencodeContextGuard: {},
  });
  const persisted = {
    cli: 'claude',
    pendingCliHandoff: { status: 'pending', reusedTarget: true, toCli: 'claude' },
  };
  const turn = { turnId: 'turn-handoff', resultDurable: false };
  const runner = {
    kind: 'stream', turnId: turn.turnId, killReason: null,
    resultEvent: false, sawApiError: true,
  };
  const state = {
    _streamTurnSeq: 1,
    _activeTurn: turn,
    _activeRunner: runner,
    currentAssistantText: '',
    currentToolCalls: [],
    streamReplay: [],
    isStreaming: true,
  };
  const autoTurn = {
    enabled: true,
    failover() { failovers += 1; return null; },
    recordSuccess: noop,
  };

  await engine.finalizeStreamingTurn(
    'session-1', state, persisted, 1, turn, runner,
    null, null, noop, autoTurn,
  );

  assert.equal(evaluateCalls, 0, 'generic API policy host is never called');
  assert.equal(failovers, 0, 'Auto Provider receives no decision and consumes no candidate');
  assert.equal(h.taskWrites.length, 0, 'retry_wait state is never persisted');
  assert.equal(h.broadcasts.length, 0, 'retry_wait is never broadcast');
  assert.equal(runner.apiErrorDecision, undefined);
  assert.equal(runner.apiErrorRaw, undefined);
  assert.equal(finalizerBroadcasts.some(entry => entry.payload.type === 'api_error_policy'), false);
  assert.equal(finalizerBroadcasts.some(entry => /目标 Claude 原生会话恢复异常/.test(
    String(entry.payload.error || ''),
  )), true, 'the finalizer still reports the reset-target action');

  const mismatchTurn = { turnId: 'turn-mismatch', resultDurable: false };
  const mismatchRunner = {
    kind: 'stream', turnId: mismatchTurn.turnId, killReason: null,
    resultEvent: false, sawApiError: true,
  };
  const mismatchState = {
    _streamTurnSeq: 2,
    _activeTurn: mismatchTurn,
    _activeRunner: mismatchRunner,
    currentAssistantText: '',
    currentToolCalls: [],
    streamReplay: [],
    isStreaming: true,
  };
  await engine.finalizeStreamingTurn(
    'session-1', mismatchState,
    { cli: 'claude', pendingCliHandoff: {
      status: 'pending', reusedTarget: true, toCli: 'codex',
    } },
    2, mismatchTurn, mismatchRunner, null, null, noop, autoTurn,
  );
  assert.equal(evaluateCalls, 1, 'a different target CLI does not over-match the guard');
  assert.equal(failovers, 1);
  assert.equal(retriesScheduled, 1);
  assert.equal(h.taskWrites.length, 1);
  assert.equal(h.broadcasts[0].payload.state, 'retry_wait');

  const providerAttempt = attemptRuntime.beginAttempt({
    sessionId: 'session-1', turnId: 'turn-handoff-403', cli: 'claude',
    providerId: 'provider-empty', providerName: 'Empty', protocol: 'anthropic',
    model: 'model-empty', providerRevision: 'revision-empty', attemptNo: 1,
  });
  attemptRuntime.observeEvent(providerAttempt, {
    type: 'stream_event', event: {
      type: 'content_block_delta', delta: { type: 'text_delta', text: 'Failed to authenticate. API Error: 403' },
    },
  });
  const errorTurn = { turnId: 'turn-handoff-403', resultDurable: false };
  const errorRunner = {
    kind: 'stream', turnId: errorTurn.turnId, killReason: null,
    resultEvent: false, sawApiError: false, providerAttempt,
  };
  const errorState = {
    _streamTurnSeq: 3,
    _activeTurn: errorTurn,
    _activeRunner: errorRunner,
    currentAssistantText: 'Failed to authenticate. API Error: 403 用户额度不足, 剩余额度: ＄-2.528834',
    currentToolCalls: [],
    streamReplay: [],
    isStreaming: true,
  };
  h.decideWith((raw, context) => {
    const base = decision();
    return {
      ...base,
      action: 'fail_fast',
      reason: 'billing_quota_not_retryable',
      error: {
        ...base.error,
        category: 'billing_quota',
        httpStatus: raw.httpStatus,
        phase: context.phase,
        partialOutput: context.partialOutput,
        safeToRetry: false,
      },
    };
  });
  const errorAutoTurn = {
    enabled: true,
    failover(providerDecision, facts) {
      failovers += 1;
      assert.equal(providerDecision.error.httpStatus, 403);
      assert.equal(providerDecision.error.partialOutput, false);
      assert.equal(facts.replayFence, 'none');
      return {
        invocationOptions: { providerId: 'provider-backup' },
        decision: { ...providerDecision, action: 'retry', attempt: 1 },
        fromProviderName: 'Empty',
        toProviderName: 'Backup',
      };
    },
    recordSuccess: noop,
  };
  await engine.finalizeStreamingTurn(
    'session-1', errorState,
    { cli: 'claude', pendingCliHandoff: {
      status: 'pending', reusedTarget: true, toCli: 'claude',
    } },
    3, errorTurn, errorRunner, null, { name: 'claude' }, noop, errorAutoTurn,
  );
  assert.equal(evaluateCalls, 2, 'the provider envelope outranks generic handoff failure');
  assert.equal(failovers, 2, 'Auto receives the replay-safe 403 decision');
  assert.equal(retriesScheduled, 2, 'the same durable user turn is scheduled on the next provider');
  assert.equal(attemptRuntime.snapshot('session-1').replayFence, 'none');

  const codexAttempt = attemptRuntime.beginAttempt({
    sessionId: 'session-1', turnId: 'turn-handoff-401', cli: 'codex-exp',
    providerId: 'official', providerName: 'Official', protocol: 'openai_responses',
    model: 'model', providerRevision: 'revision', attemptNo: 1,
  });
  const codexTurn = { turnId: 'turn-handoff-401', resultDurable: false };
  const codexRunner = {
    kind: 'stream', turnId: codexTurn.turnId, killReason: null,
    resultEvent: false, sawApiError: true, providerAttempt: codexAttempt,
    apiErrorRaw: { source: 'codex-exp_event', provider: 'codex-exp', code: 'provider_error',
      message: 'unexpected status 401 Unauthorized: Your token has expired. Please try refreshing it.' },
  };
  const codexState = {
    _streamTurnSeq: 4, _activeTurn: codexTurn, _activeRunner: codexRunner,
    currentAssistantText: '', currentToolCalls: [], streamReplay: [], isStreaming: true,
  };
  h.decideWith((raw, context) => decideApiErrorPolicy(raw, context, { now: () => 1_000, random: () => 0 }));
  const codexAuto = {
    enabled: true,
    failover(providerDecision, facts) {
      failovers += 1;
      assert.equal(providerDecision.error.category, 'authentication_permission');
      assert.equal(facts.replayFence, 'none');
      return { invocationOptions: { providerId: 'backup' },
        decision: { ...providerDecision, action: 'retry', attempt: 1, delayMs: 0 },
        fromProviderName: 'Official', toProviderName: 'Backup' };
    },
    recordSuccess: noop,
  };
  await engine.finalizeStreamingTurn('session-1', codexState,
    { cli: 'codex-exp', pendingCliHandoff: { status: 'pending', reusedTarget: true, toCli: 'codex-exp' } },
    4, codexTurn, codexRunner, null, { name: 'codex-exp' }, noop, codexAuto);
  assert.equal(evaluateCalls, 3, 'a proven 401 reaches policy during reused-session handoff');
  assert.equal(failovers, 3, 'the 401 reaches the Auto pool');
  assert.equal(retriesScheduled, 3, 'the backup owns a retry of the same turn');

  const crossAttempt = attemptRuntime.beginAttempt({
    sessionId: 'session-1', turnId: 'turn-handoff-401-cross', cli: 'codex-exp',
    providerId: 'official', providerName: 'Official', protocol: 'openai_responses',
    model: 'model', providerRevision: 'revision', attemptNo: 1,
  });
  const crossTurn = { turnId: 'turn-handoff-401-cross', resultDurable: false };
  const crossRunner = { ...codexRunner, turnId: crossTurn.turnId, providerAttempt: crossAttempt };
  const crossState = { ...codexState, _streamTurnSeq: 5, _activeTurn: crossTurn,
    _activeRunner: crossRunner, currentAssistantText: '', currentToolCalls: [], streamReplay: [] };
  const crossAuto = {
    enabled: true,
    failover(providerDecision) {
      assert.equal(providerDecision.error.category, 'authentication_permission');
      return { terminal: true, invocationOptions: null,
        decision: { ...providerDecision, reason: 'auto_candidate_pool_exhausted' } };
    },
    prepareHandoff(providerDecision, facts) {
      assert.equal(providerDecision.error.category, 'authentication_permission');
      assert.equal(facts.replayFence, 'none');
      return { providerId: 'other-cli', providerName: 'Other', cli: 'claude',
        fromProviderName: 'Official', reasonCode: 'lane_pool_exhausted' };
    },
    recordSuccess: noop,
  };
  await engine.finalizeStreamingTurn('session-1', crossState,
    { cli: 'codex-exp', pendingCliHandoff: { status: 'pending', reusedTarget: true, toCli: 'codex-exp' } },
    5, crossTurn, crossRunner, null, { name: 'codex-exp' }, noop, crossAuto);
  assert.equal(handoffs.length, 1, 'exhausting the current lane schedules the cross-CLI continuation');
  assert.equal(handoffs[0].preparation.providerId, 'other-cli');
});

test('turn duration is diagnostic only and creates no recovery-window state', () => {
  let clock = 200_000;
  const h = harness({ now: () => clock });
  const observed = [];
  h.decideWith((raw, context) => {
    observed.push(context);
    return decision();
  });
  const state = { turnStartedAt: 1_000 };
  const turn = { turnId: 'turn-elapsed' };
  h.host.evaluateTurnApiError({
    sessionName: 'session-1',
    cs: state,
    persisted: { cli: 'claude' },
    turn,
    runner: {},
    raw: { httpStatus: 503 },
    phase: 'before_first_token',
  });
  assert.equal(observed[0].turnElapsedMs, 199_000);
  assert.equal('recoveryElapsedMs' in observed[0], false);
  assert.equal('elapsedMs' in observed[0], false);

  clock += 10_000;
  h.host.evaluateTurnApiError({
    sessionName: 'session-1', cs: state, persisted: { cli: 'claude' },
    turn, runner: {}, raw: { httpStatus: 503 }, attempt: 1,
    phase: 'before_first_token',
  });
  assert.equal(observed[1].turnElapsedMs, 209_000);
  assert.equal('recoveryElapsedMs' in observed[1], false);
});

test('raw route identifiers retain the final fallback value before string normalization', () => {
  const h = harness();
  let observed;
  h.decideWith((raw, context) => {
    observed = context;
    return decision({ duplicate: true });
  });
  h.host.evaluateTurnApiError({
    sessionName: 'session-1', cs: {}, runner: {},
    raw: { providerName: 0, decisionId: 0, routeAttemptId: false, httpStatus: 503 },
  });
  assert.equal(observed.providerName, '0');
  assert.equal(observed.decisionId, '0');
  assert.equal(observed.routeAttemptId, 'false');
  assert.match(observed.idempotencyKey, /:_runtime_:false$/);
});

test('turn policy binds errors and idempotency to the owned provider route attempt', () => {
  const h = harness();
  const observed = [];
  h.decideWith((raw, context) => {
    observed.push(context);
    const base = decision();
    return decision({
      error: {
        ...base.error,
        provider: context.provider,
        providerId: context.providerId,
        providerName: context.providerName,
        runtimeEpoch: context.runtimeEpoch,
        routeAttemptId: context.routeAttemptId,
        routeGeneration: context.routeGeneration,
        attemptNo: context.attemptNo,
      },
    });
  });
  const turn = { turnId: 'turn-routed' };
  const usageAttribution = {
    cli: 'codex',
    providerId: 'provider-a',
    providerName: 'Provider A',
    turnId: 'turn-routed',
    decisionId: 'decision-1',
    routeAttemptId: 'route-attempt-1',
    routeGeneration: 7,
    attemptNo: 2,
    providerRevision: 'revision-a',
  };
  h.host.evaluateTurnApiError({
    sessionName: 'session-1',
    cs: { cli: 'claude' },
    persisted: { cli: 'claude', provider: 'stale-provider' },
    turn,
    runner: {
      usageAttribution,
      providerAttempt: {
        ...usageAttribution,
        runtimeEpoch: 'runtime-epoch-1',
      },
    },
    raw: { httpStatus: 503, provider: 'claude' },
    phase: 'before_first_token',
  });

  assert.equal(observed[0].provider, 'codex', 'legacy error.provider remains the concrete CLI');
  assert.equal(observed[0].providerId, 'provider-a');
  assert.equal(observed[0].providerName, 'Provider A');
  assert.equal(observed[0].runtimeEpoch, 'runtime-epoch-1');
  assert.equal(observed[0].decisionId, 'decision-1');
  assert.equal(observed[0].routeAttemptId, 'route-attempt-1');
  assert.equal(observed[0].routeGeneration, 7);
  assert.equal(observed[0].attemptNo, 2);
  assert.equal(observed[0].providerRevision, 'revision-a');
  assert.match(observed[0].idempotencyKey, /route-attempt-1/);
  assert.deepEqual(
    {
      provider: h.taskWrites[0].patch.apiError.provider,
      providerId: h.taskWrites[0].patch.apiError.providerId,
      providerName: h.taskWrites[0].patch.apiError.providerName,
      runtimeEpoch: h.taskWrites[0].patch.apiError.runtimeEpoch,
      routeAttemptId: h.taskWrites[0].patch.apiError.routeAttemptId,
      routeGeneration: h.taskWrites[0].patch.apiError.routeGeneration,
      attemptNo: h.taskWrites[0].patch.apiError.attemptNo,
    },
    {
      provider: 'codex',
      providerId: 'provider-a',
      providerName: 'Provider A',
      runtimeEpoch: undefined,
      routeAttemptId: undefined,
      routeGeneration: undefined,
      attemptNo: undefined,
    },
  );
  assert.deepEqual({
    scope: h.broadcasts[0].payload.providerRouteScope,
    turnId: h.broadcasts[0].payload.turnId,
    decisionId: h.broadcasts[0].payload.decisionId,
    routeAttemptId: h.broadcasts[0].payload.routeAttemptId,
    providerRevision: h.broadcasts[0].payload.providerRevision,
  }, {
    scope: 'attempt', turnId: 'turn-routed', decisionId: 'decision-1',
    routeAttemptId: 'route-attempt-1', providerRevision: 'revision-a',
  });

  h.host.evaluateTurnApiError({
    sessionName: 'session-1',
    cs: { cli: 'claude' },
    persisted: { cli: 'claude', provider: 'stale-provider' },
    turn,
    runner: {
      usageAttribution: {
        ...usageAttribution,
        routeAttemptId: 'route-attempt-2',
        routeGeneration: 8,
        attemptNo: 3,
      },
      providerAttempt: {
        ...usageAttribution,
        runtimeEpoch: 'runtime-epoch-1',
        routeAttemptId: 'route-attempt-2',
        routeGeneration: 8,
        attemptNo: 3,
      },
    },
    raw: { httpStatus: 503, provider: 'claude' },
    phase: 'before_first_token',
  });
  assert.match(observed[1].idempotencyKey, /route-attempt-2/);
  assert.notEqual(observed[1].idempotencyKey, observed[0].idempotencyKey,
    'two physical route attempts in one logical turn are never deduplicated together');
});

test('owned retry reuses the current turn, resets partial state, and cancels when superseded', () => {
  const h = harness();
  const turn = { turnId: 'turn-1' };
  const runner = {};
  const state = {
    _activeTurn: turn,
    _activeRunner: runner,
    currentAssistantText: 'partial',
    currentToolCalls: [{ name: 'Thinking' }],
  };
  let starts = 0;
  h.host.scheduleOwnedRetry({
    sessionName: 'session-1', cs: state, persisted: {}, turn, runner,
    decision: decision(), provider: 'claude', start: () => { starts += 1; },
  });
  assert.equal(h.timers[0].delay, 1_000);
  assert.equal(h.statuses[0].status.status, 'waiting');
  h.timers[0].callback();
  assert.equal(starts, 1);
  assert.equal(state.currentAssistantText, '');
  assert.deepEqual(state.currentToolCalls, []);

  h.host.scheduleOwnedRetry({
    sessionName: 'session-1', cs: state, persisted: {}, turn, runner,
    decision: decision(), provider: 'claude', start: () => { starts += 1; },
  });
  state._activeRunner = {};
  h.timers[1].callback();
  assert.equal(starts, 1, 'a superseded runner never replays the request');
});

test('API failures remain request-local and never install recovery gates', () => {
  const h = harness();
  h.decideWith(raw => decision({
    error: { category: raw.category, provider: raw.provider || 'claude' },
  }));
  for (let index = 0; index < 5; index += 1) {
    assert.equal(h.host.recordApiError({ category: 'network' }).action, 'retry');
  }
  assert.deepEqual(h.host.snapshot(), { policy: { circuits: [] } });
  assert.equal(h.host.isNetworkUnhealthy, undefined);
  assert.equal(h.host.holdSession, undefined);
  assert.equal(h.host.isHeld, undefined);
  assert.equal(h.host.auxHealthProbe, undefined);
  assert.equal(h.host.stopNetworkProbe, undefined);
});

// A revoked OAuth credential, exactly as Claude's API words it — the sanitizer
// redacts the verb, so the pattern must survive "Failed to [REDACTED]:" too.
const REVOKED_TEXT = 'Failed to authenticate: OAuth token revoked. Please log in again or contact your administrator.';

function revokedDecision(overrides = {}) {
  return decision({
    action: 'fail',
    error: {
      category: 'authentication_permission',
      provider: 'claude-exp',
      httpStatus: null,
      retryable: false,
      safeToRetry: false,
      rootCause: REVOKED_TEXT,
      sanitizedMessage: REVOKED_TEXT,
    },
    ...overrides,
  });
}

function revokedTurn(h, persisted = { cli: 'claude-exp', provider: 'claude-official-abc' }) {
  return h.host.evaluateTurnApiError({
    sessionName: 'session-1', cs: {}, persisted,
    turn: { turnId: 'turn-1' }, runner: {},
    raw: { source: 'process_stderr' }, phase: 'before_first_token',
  });
}

test('a revoked OAuth credential parks its provider so Auto stops re-selecting it', () => {
  const parks = [];
  const h = harness({ recordProviderFailure: input => parks.push(input) });
  h.decideWith(() => revokedDecision());
  revokedTurn(h);
  assert.deepEqual(parks, [{
    providerId: 'claude-official-abc',
    category: 'authentication_permission',
  }], 'the dead account is written to the limit cache that Auto reads');
});

test('an ordinary auth failure is not a revocation and never parks the provider', () => {
  const parks = [];
  const h = harness({ recordProviderFailure: input => parks.push(input) });
  h.decideWith(() => decision({
    error: {
      category: 'authentication_permission',
      rootCause: '401 invalid x-api-key',
      sanitizedMessage: '401 invalid x-api-key',
    },
  }));
  revokedTurn(h);
  assert.deepEqual(parks, [], 'a plain 401 is retried by the user, not evicted');
});

test('an expired credential is refreshed, not parked', () => {
  const parks = [];
  const h = harness({ recordProviderFailure: input => parks.push(input) });
  h.decideWith(() => decision({
    error: {
      category: 'authentication_permission',
      rootCause: 'cpr: official OAuth unavailable — OAuth token expired',
      sanitizedMessage: 'cpr: official OAuth unavailable — OAuth token expired',
    },
  }));
  revokedTurn(h);
  assert.deepEqual(parks, [], 'expiry has a repair path and must not evict the account');
});

test('a vendor-auth CLI owns its account, so its revocation never parks the provider', () => {
  const parks = [];
  const h = harness({ recordProviderFailure: input => parks.push(input) });
  h.decideWith(() => revokedDecision({
    error: { category: 'authentication_permission', rootCause: REVOKED_TEXT, sanitizedMessage: REVOKED_TEXT },
  }));
  revokedTurn(h, { cli: 'qoder', provider: 'qoder-account-1' });
  assert.deepEqual(parks, [], 'the vendor TUI owns that account; eviction would be wrong');
});

test('官方账号认证失败提供自动登录入口，独立 API Key 失败不提示切换本机账号', () => {
  for (const pickedKey of [false, true]) {
    const h = harness();
    h.decideWith(() => revokedDecision({
      error: { category: 'authentication_permission', rootCause: REVOKED_TEXT, sanitizedMessage: REVOKED_TEXT },
    }));
    revokedTurn(h, { cli: 'commandcode', ...(pickedKey ? { cliAccounts: { commandcode: 'test-account' } } : {}) });
    const notice = h.broadcasts.find(item => item.payload.type === 'api_error_policy').payload;
    if (pickedKey) assert.equal(notice.authAction, undefined);
    else {
      assert.equal(notice.authAction.cli, 'commandcode');
      assert.equal(notice.authAction.autoStart, true);
      assert.match(notice.message, /完成浏览器授权/);
    }
  }
});

test('a providerless default route is never parked', () => {
  const parks = [];
  const h = harness({ recordProviderFailure: input => parks.push(input) });
  h.decideWith(() => revokedDecision());
  revokedTurn(h, { cli: 'claude' });
  assert.deepEqual(parks, [], 'there is no provider id to park');
});

test('a failing park never masks the turn failure it observes', () => {
  const h = harness({ recordProviderFailure: () => { throw new Error('limit cache down'); } });
  h.decideWith(() => revokedDecision());
  const result = revokedTurn(h);
  assert.equal(result.error.category, 'authentication_permission');
  assert.ok(h.broadcasts.some(b => b.payload.type === 'api_error_policy'),
    'the user still learns why the turn failed');
});

test('a host without a provider-limit cache keeps the previous behaviour', () => {
  const h = harness();
  h.decideWith(() => revokedDecision());
  const result = revokedTurn(h);
  assert.equal(result.error.category, 'authentication_permission');
  assert.ok(h.taskWrites.length > 0, 'the decision path is unchanged when nothing is injected');
});

test('a duplicate delivery does not park the provider twice', () => {
  const parks = [];
  const h = harness({ recordProviderFailure: input => parks.push(input) });
  h.decideWith(() => revokedDecision());
  revokedTurn(h);
  h.decideWith(() => revokedDecision({ duplicate: true }));
  revokedTurn(h);
  assert.equal(parks.length, 1, 'idempotent duplicate deliveries stay idempotent');
});

// ── Structured proxy rejection merged into the CLI text envelope ────────────
// The turn engine passes the CLI's own envelope as `raw`, which outranks the
// attempt's proxy failure. Without a merge, a structured refusal from the Rust
// proxy would be invisible exactly when the CLI text had already lost the
// distinction (a 429 that is really a model-entitlement wall).
function rejectionHost(proxyFailureForAttempt, now = 1_000_000) {
  const policy = createApiErrorPolicyRuntime({ now: () => now, random: () => 0 });
  return createApiErrorHost({
    policy,
    logger: { info() {}, warn() {}, error() {} },
    persistedSessions: new Map(),
    replay: createTestChatHub().hub,
    setTaskState() {},
    chatBroadcast() {},
    setSessionStatus() {},
    clearIncrementalSave() {},
    isCurrentTurnRunner: () => true,
    isShuttingDown: () => false,
    now: () => now,
    proxyFailureForAttempt,
  });
}

function entitlementFailure(overrides = {}) {
  return {
    source: 'proxy_response', providerId: 'provider-a', providerName: 'Provider A',
    httpStatus: 429, code: 'UPSTREAM_HTTP_ERROR', message: 'upstream HTTP 429',
    rejection: {
      kind: 'entitlement', scope: 'model', window: null, resetMs: null,
      code: 'usage_credits_required', model: 'fable-1', source: 'text',
    },
    ...overrides,
  };
}

test('a same-attempt proxy rejection outranks the CLI 429 envelope that hid it', () => {
  const envelope = detectErrorEnvelope('claude',
    "API Error: Request rejected (429) · This request would exceed your account's rate limit. Please try again later.");
  const args = attempt => ({
    sessionName: 'session-1', cs: {}, persisted: { cli: 'claude' }, turn: { turnId: 'turn-1' },
    runner: { providerAttempt: attempt }, raw: envelope, attempt: 0,
  });
  const attempt = { sessionId: 'session-1', routeAttemptId: 'attempt-1' };

  // Baseline: text alone reads as a transient rate limit.
  const textOnly = rejectionHost(() => null).evaluateTurnApiError(args(attempt));
  assert.equal(textOnly.error.category, 'rate_limit');
  assert.equal(textOnly.reason, 'rate_limit_retried_by_cli');
  assert.equal(textOnly.error.rejection, null);

  const seen = [];
  const merged = rejectionHost(candidate => { seen.push(candidate); return entitlementFailure(); })
    .evaluateTurnApiError(args(attempt));
  assert.deepEqual(seen, [attempt], 'the merge must ask the runtime about this attempt');
  assert.equal(merged.error.category, 'billing_quota');
  assert.equal(merged.action, 'fail_fast');
  assert.equal(merged.error.rejection.kind, 'entitlement');
  assert.equal(merged.error.rejection.source, 'text');
  assert.match(merged.error.userAction, /换一个模型/);
});

test('the merge refuses evidence that is not a same-attempt 429', () => {
  const envelope = detectErrorEnvelope('claude',
    "API Error: Request rejected (429) · This request would exceed your account's rate limit.");
  const run = (proxyFailureForAttempt, raw = envelope) => rejectionHost(proxyFailureForAttempt)
    .evaluateTurnApiError({
      sessionName: 'session-1', cs: {}, persisted: { cli: 'claude' }, turn: { turnId: 'turn-1' },
      runner: { providerAttempt: { sessionId: 'session-1', routeAttemptId: 'attempt-1' } },
      raw, attempt: 0,
    });

  // A non-429 failure never carries a rejection verdict.
  const notA429 = run(() => entitlementFailure({ httpStatus: 503 }));
  assert.equal(notA429.error.category, 'rate_limit');
  assert.equal(notA429.error.rejection, null);

  // A failure the runtime cannot bind to this attempt (null) adds nothing.
  assert.equal(run(() => null).error.category, 'rate_limit');

  // A caller that already supplied a rejection keeps it; the proxy is not consulted.
  const explicit = { ...envelope, rejection: { kind: 'billing', scope: 'account', window: null, resetMs: null, code: null, model: null, source: 'status' } };
  const kept = run(() => entitlementFailure(), explicit);
  assert.equal(kept.error.rejection.kind, 'billing');
});

test('the runtime itself scopes the merge to the live attempt', () => {
  const runtime = createProviderAttemptRuntime({ now: () => 1_000 });
  const attempt = runtime.beginAttempt({
    sessionId: 'session-1', turnId: 'turn-1', cli: 'claude', providerId: 'provider-a',
    providerName: 'Provider A', protocol: 'claude', model: 'model-a',
    providerRevision: 'revision-a', attemptNo: 1,
  });
  runtime.observeProxyOutcome({
    ...attempt, roleKind: 'main', routeAttribution: 'exact',
    status: 'error', statusCode: 429, errorCode: 'UPSTREAM_HTTP_ERROR',
    rejection: entitlementFailure().rejection,
  });
  const host = rejectionHost(candidate => runtime.proxyFailure(candidate));
  const decide = raw => host.evaluateTurnApiError({
    sessionName: 'session-1', cs: {}, persisted: { cli: 'claude' }, turn: { turnId: 'turn-1' },
    runner: { providerAttempt: attempt }, raw, attempt: 0,
  });
  const live = decide({ source: 'claude_result', provider: 'claude', message: 'API Error: 429 Request rejected' });
  assert.equal(live.error.category, 'billing_quota');
  assert.equal(live.error.rejection.kind, 'entitlement');
  // An attempt that is no longer the live one gets no merged verdict.
  const staleRunner = host.evaluateTurnApiError({
    sessionName: 'session-1', cs: {}, persisted: { cli: 'claude' }, turn: { turnId: 'turn-1' },
    runner: { providerAttempt: { ...attempt, routeAttemptId: 'other-attempt' } },
    raw: { source: 'claude_result', provider: 'claude', message: 'API Error: 429 Request rejected' }, attempt: 0,
  });
  assert.equal(staleRunner.error.category, 'rate_limit');
  assert.equal(staleRunner.error.rejection, null);
});

test('same-attempt upstream network cause survives a generic CLI 502 and stale attempts cannot supply it', () => {
  const runtime = createProviderAttemptRuntime({ now: () => 1_000 });
  const attempt = runtime.beginAttempt({ sessionId: 'session-1', turnId: 'turn-1', cli: 'claude',
    providerId: 'provider-a', providerName: 'Provider A', protocol: 'claude', model: 'm',
    providerRevision: 'revision-a', attemptNo: 1 });
  runtime.observeProxyOutcome({ ...attempt, roleKind: 'main', routeAttribution: 'exact', status: 'error',
    errorCode: 'UPSTREAM_CONNECT_FAILED', errorDetail: 'UPSTREAM_CONNECT_FAILED: connection refused (os error 61)',
    proxyOutcome: { version: 1, requestId: 'request-a', requestKind: 'inference', termination: 'upstream_failure', httpStatus: null } });
  const run = candidate => rejectionHost(value => runtime.proxyFailure(value)).evaluateTurnApiError({
    sessionName: 'session-1', cs: {}, persisted: { cli: 'claude' }, turn: { turnId: 'turn-1' },
    runner: { providerAttempt: candidate }, raw: { source: 'claude_result', message: 'API Error: 502 Bad Gateway', httpStatus: 502 }, attempt: 0 });
  assert.match(run(attempt).error.rootCause, /connection refused \(os error 61\)/);
  assert.doesNotMatch(run({ ...attempt, routeAttemptId: 'old' }).error.rootCause, /connection refused/);
});

test('the upstream HTTP error message survives a generic CLI wrapper', () => {
  const runtime = createProviderAttemptRuntime({ now: () => 1_000 });
  const attempt = runtime.beginAttempt({ sessionId: 'session-1', turnId: 'turn-1', cli: 'claude',
    providerId: 'provider-a', providerName: 'Provider A', protocol: 'claude', model: 'm',
    providerRevision: 'revision-a', attemptNo: 1 });
  runtime.observeProxyOutcome({ ...attempt, roleKind: 'main', routeAttribution: 'exact', status: 'error',
    statusCode: 502, errorCode: 'UPSTREAM_HTTP_ERROR', errorDetail: 'UPSTREAM_HTTP_ERROR: 模型节点不可用',
    proxyOutcome: { version: 1, requestId: 'request-a', requestKind: 'inference', termination: 'upstream_http_error', httpStatus: 502 } });
  const result = rejectionHost(value => runtime.proxyFailure(value)).evaluateTurnApiError({
    sessionName: 'session-1', cs: {}, persisted: { cli: 'claude' }, turn: { turnId: 'turn-1' },
    runner: { providerAttempt: attempt }, raw: { source: 'claude_result', message: 'API Error: 502 Bad Gateway', httpStatus: 502 }, attempt: 0 });
  assert.match(result.error.rootCause, /模型节点不可用/);
});

// ── 429s the proxy never attributed are still parked for Auto ───────────────
// handleProxyOutcome() records only the 429 of a request the Rust proxy could
// attribute exactly. A 429 the CLI reports afterwards used to leave no trace,
// so Auto kept re-selecting the exhausted account on the following turns. The
// host now asks the quota module to record it — once, and never for a 429 the
// proxy already wrote.
const RATE_LIMIT_429_TEXT = "API Error: Request rejected (429) · This request would exceed your account's rate limit. Please try again later.";
const QUOTA_WALL_429_TEXT = "API Error: Request rejected (429) · You've exceeded your 5-hour usage quota.";

function rateLimitHost(options = {}) {
  const now = options.now || 1_700_000_000_000;
  const records = [];
  const policy = createApiErrorPolicyRuntime({ now: () => now, random: () => 0 });
  const host = createApiErrorHost({
    policy,
    logger: { info() {}, warn() {}, error() {} },
    persistedSessions: new Map(),
    replay: createTestChatHub().hub,
    setTaskState() {},
    chatBroadcast() {},
    setSessionStatus() {},
    clearIncrementalSave() {},
    isCurrentTurnRunner: () => true,
    isShuttingDown: () => false,
    now: () => now,
    recordProviderFailure: options.recordProviderFailure || (input => records.push(input)),
    proxyFailureForAttempt: options.proxyFailureForAttempt,
  });
  return { host, records };
}

function cliRateLimitTurn(host, overrides = {}) {
  const envelope = overrides.text
    ? detectErrorEnvelope('claude', overrides.text)
    : detectErrorEnvelope('claude', RATE_LIMIT_429_TEXT);
  return host.evaluateTurnApiError({
    sessionName: 'session-1', cs: {}, persisted: overrides.persisted || { cli: 'claude', provider: 'provider-a' },
    turn: { turnId: 'turn-1' },
    runner: 'runner' in overrides ? overrides.runner : {
      providerAttempt: { sessionId: 'session-1', routeAttemptId: 'attempt-1', providerId: 'provider-a', model: 'model-a' },
    },
    raw: overrides.raw || envelope, attempt: 0,
  });
}

test('a CLI 429 the proxy never attributed is recorded once for Auto', () => {
  const { host, records } = rateLimitHost();
  const result = cliRateLimitTurn(host);
  assert.equal(result.error.category, 'rate_limit');
  assert.deepEqual(records, [{
    sessionId: 'session-1',
    providerId: 'provider-a',
    category: 'rate_limit',
    httpStatus: 429,
    model: 'model-a',
  }], 'the exhausted provider is written to the cache Auto reads');
});

test('the identity falls back to the session provider when the attempt has none', () => {
  const { host, records } = rateLimitHost();
  cliRateLimitTurn(host, { runner: {} });
  assert.deepEqual(records, [{
    sessionId: 'session-1',
    providerId: 'provider-a',
    category: 'rate_limit',
    httpStatus: 429,
  }]);
});

test('a 429 the proxy already recorded is not counted twice', () => {
  for (const failure of [
    entitlementFailure(),          // structured verdict
    { httpStatus: 429 },           // bare proxy 429, still recorded in handleProxyOutcome
  ]) {
    const { host, records } = rateLimitHost({ proxyFailureForAttempt: () => failure });
    const result = cliRateLimitTurn(host);
    assert.equal(Number(result.error.httpStatus), 429);
    assert.deepEqual(records, [], 'handleProxyOutcome owns this attempt’s 429');
  }
});

test('a duplicate decision does not record the 429 again', () => {
  const parks = [];
  const h = harness({ recordProviderFailure: input => parks.push(input) });
  h.decideWith(() => decision({
    action: 'fail_fast',
    error: { category: 'rate_limit', httpStatus: 429, rejection: null },
  }));
  const run = () => h.host.evaluateTurnApiError({
    sessionName: 'session-1', cs: {}, persisted: { cli: 'claude', provider: 'p-glm' },
    turn: { turnId: 'turn-1' }, runner: {}, raw: { httpStatus: 429 }, attempt: 0,
  });
  run();
  h.decideWith(() => decision({
    action: 'fail_fast', duplicate: true,
    error: { category: 'rate_limit', httpStatus: 429, rejection: null },
  }));
  run();
  assert.equal(parks.length, 1, 'idempotent duplicate deliveries stay idempotent');
});

test('non-429 failures never park a provider', () => {
  const cases = [
    { category: 'network', httpStatus: null },
    { category: 'provider_transient', httpStatus: 500 },
    { category: 'authentication_permission', httpStatus: 401, rootCause: '401 invalid x-api-key', sanitizedMessage: '401 invalid x-api-key' },
    { category: 'context_token_limit', httpStatus: 400 },
  ];
  for (const error of cases) {
    const parks = [];
    const h = harness({ recordProviderFailure: input => parks.push(input) });
    h.decideWith(() => decision({ action: 'fail', error }));
    h.host.evaluateTurnApiError({
      sessionName: 'session-1', cs: {}, persisted: { cli: 'claude', provider: 'p-glm' },
      turn: { turnId: 'turn-1' }, runner: {}, raw: {}, attempt: 0,
    });
    assert.deepEqual(parks, [], `${error.category}/${error.httpStatus} is not a rate-limit park`);
  }
});

test('a quota-wall 429 is recorded with the quota category', () => {
  const { host, records } = rateLimitHost();
  const result = cliRateLimitTurn(host, { text: QUOTA_WALL_429_TEXT, runner: {} });
  assert.equal(result.error.category, 'billing_quota');
  assert.deepEqual(records, [{
    sessionId: 'session-1',
    providerId: 'provider-a',
    category: 'billing_quota',
    httpStatus: 429,
  }], 'the recorder names the parked row from the category it is given');
});

test('a providerless default route is never parked for a 429', () => {
  const { host, records } = rateLimitHost();
  cliRateLimitTurn(host, { persisted: { cli: 'claude' }, runner: {} });
  assert.deepEqual(records, [], 'there is no provider id to park');
});

test('a vendor-login CLI 429 still parks its provider (the cooldown self-clears)', () => {
  const { host, records } = rateLimitHost();
  cliRateLimitTurn(host, {
    persisted: { cli: 'qoder', provider: 'qoder-account-1' },
    runner: {},
  });
  assert.equal(records.length, 1);
  assert.equal(records[0].providerId, 'qoder-account-1');
  assert.equal(records[0].category, 'rate_limit');
});

test('a failing 429 park never masks the turn failure it observes', () => {
  const { host } = rateLimitHost({ recordProviderFailure: () => { throw new Error('limit cache down'); } });
  const result = cliRateLimitTurn(host);
  assert.equal(result.error.category, 'rate_limit');
  assert.equal(result.action, 'fail_fast');
});

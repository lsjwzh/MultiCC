'use strict';

const assert = require('node:assert/strict');
const test = require('node:test');

const {
  createTurnFinalizationExecutor,
  planTurnFinalization,
} = require('../src/native/binding').chatApi;

function createHarness(options = {}) {
  const calls = [];
  const classifyOptions = [];
  const ports = {
    persistAssistant(context, append) {
      calls.push(['persist', append.final, append.partial]);
      if (options.persistThrows) throw new Error('history store unavailable');
      if (options.persisted !== false && append.final) context.turn.resultDurable = true;
      return options.persisted !== false;
    },
    commitUsage() {
      calls.push(['usage']);
      if (options.usageThrows) throw new Error('task-run store unavailable');
      return options.usagePersisted !== false;
    },
    broadcast(sessionName, event) { calls.push(['broadcast', event.type, event.error || null]); },
    cancelClassify() { calls.push(['cancel-classify']); },
    clearReplay() { calls.push(['clear-replay']); },
    clearIncrementalSave() { calls.push(['clear-timer']); },
    setStatus(sessionName, status) { calls.push(['status', status]); },
    completeSessionTurn() { calls.push(['complete-session-turn']); },
    classifyTurnEnd(cs, sessionName, opts) {
      calls.push(['classify', opts?.classification ?? null]);
      classifyOptions.push(opts);
    },
    resetInterrupted() { calls.push(['reset-interrupted']); },
    resumeInterrupted() { calls.push(['resume-interrupted']); return options.resumed === true; },
    freezeInterrupted(sessionName, reason) { calls.push(['freeze-interrupted', reason]); },
    emitTurnOutcome() { calls.push(['outcome']); },
    runPostTurn(context, entry) { calls.push(['post-turn', entry.guard, context.turn.resultDurable]); },
    logError(event, detail) { calls.push(['log-error', event, detail?.action || detail?.error?.message]); },
    now: () => 200,
  };
  return { ports, calls, classifyOptions, executor: createTurnFinalizationExecutor(ports) };
}

function context(overrides = {}) {
  const runner = { resultEvent: true, pendingUsage: { input_tokens: 1 } };
  return {
    runnerKind: 'process',
    sessionName: 'session-1',
    cs: {
      cli: 'codex',
      isStreaming: true,
      streamReplay: [{ type: 'assistant' }],
      currentAssistantText: 'answer',
      currentToolCalls: [],
      currentCost: 0.1,
      chatTurnCount: 2,
      turnStartedAt: 100,
      _activeRunner: runner,
    },
    persisted: { cli: 'codex' },
    turn: {
      turnId: 'turn-1', task: { id: 'task-at-admission' }, resultDurable: false,
    },
    runner,
    ...overrides,
  };
}

function processPlan(overrides = {}) {
  return planTurnFinalization({
    completion: { version: 1, state: 'completed', settled: true },
    current: true,
    runnerKind: 'process',
    cli: 'codex',
    hasOutput: true,
    resultEvent: true,
    resultDurable: false,
    ...overrides,
  });
}

test('host executor crosses the real append boundary before usage, classify, stream_end and post-turn', async () => {
  const harness = createHarness();
  const ctx = context();
  const result = await harness.executor.execute(processPlan(), ctx);
  const labels = harness.calls.map(call => call[0] === 'broadcast' ? `broadcast:${call[1]}` : call[0]);
  const at = label => labels.indexOf(label);
  assert.equal(result.appendPersisted, true);
  assert.equal(ctx.turn.resultDurable, true);
  assert.equal(ctx.cs.chatTurnCount, 3);
  assert.equal(ctx.cs.currentAssistantText, '');
  assert.ok(at('clear-timer') < at('persist'));
  assert.ok(at('persist') < at('usage'));
  assert.ok(at('usage') < at('complete-session-turn'));
  assert.ok(at('complete-session-turn') < at('classify'));
  assert.ok(at('classify') < at('broadcast:stream_end'));
  assert.ok(at('broadcast:stream_end') < at('post-turn'));
  assert.deepEqual(harness.calls.at(-1), ['post-turn', 'current-runner-and-durable-final-result', true]);
  assert.equal(ctx.cs._activeRunner, null);
});

test('finalization clears only the runner it still owns', async () => {
  const harness = createHarness();
  const ctx = context();
  const replacement = { runnerId: 'replacement' };
  const originalRunPostTurn = harness.executor;
  // A synchronous post-turn hook may admit a replacement before final cleanup.
  const portsHarness = createHarness();
  const original = ctx.runner;
  ctx.cs._activeRunner = original;
  await portsHarness.executor.execute(processPlan(), {
    ...ctx,
    cs: ctx.cs,
    runner: original,
  });
  assert.equal(ctx.cs._activeRunner, null);
  ctx.cs._activeRunner = replacement;
  await originalRunPostTurn.execute(processPlan(), ctx);
  assert.equal(ctx.cs._activeRunner, replacement);
});

test('failed append never fabricates durability and exposes the guarded post-turn attempt', async () => {
  const harness = createHarness({ persisted: false });
  const ctx = context();
  const result = await harness.executor.execute(processPlan(), ctx);
  assert.equal(result.appendPersisted, false);
  assert.equal(ctx.turn.resultDurable, false);
  assert.equal(harness.calls.some(call => call[0] === 'usage'), false);
  assert.equal(harness.calls.some(call => call[0] === 'broadcast' && call[2]?.includes('未能持久化')), true);
  assert.deepEqual(harness.calls.at(-1), ['post-turn', 'current-runner-and-durable-final-result', false]);
});

test('failed durable usage is a hard barrier before scheduler completion and success classification', async () => {
  const harness = createHarness({ usagePersisted: false });
  const ctx = context();
  const result = await harness.executor.execute(processPlan(), ctx);
  assert.equal(result.appendPersisted, true);
  assert.equal(result.usageDurable, false);
  assert.equal(result.terminalBlocked, true);
  assert.equal(harness.calls.some(call => call[0] === 'complete-session-turn'), false);
  assert.equal(harness.calls.some(call => call[0] === 'classify' && call[1] === 'succeeded'), false);
  assert.equal(harness.calls.some(call => call[0] === 'outcome'), false);
  assert.equal(harness.calls.some(call => call[0] === 'post-turn'), true,
    'post-turn still gets a chance to log its own durable-usage suppression');
});

test('an already durable result retries usage before any terminal effect', async () => {
  const harness = createHarness({ usagePersisted: false });
  const ctx = context({ turn: { ...context().turn, resultDurable: true } });
  const plan = processPlan({ resultDurable: true });
  const result = await harness.executor.execute(plan, ctx);
  const labels = harness.calls.map(call => call[0]);
  assert.equal(labels.includes('persist'), false);
  assert.equal(labels.includes('usage'), true);
  assert.equal(labels.includes('complete-session-turn'), false);
  assert.equal(result.terminalBlocked, true);
});

test('usage failure also blocks error and cancellation classifications from producing scheduler E', async () => {
  for (const override of [{ apiError: true }, { killReason: 'user_cancel' }]) {
    const harness = createHarness({ usagePersisted: false });
    const ctx = context({ turn: { ...context().turn, resultDurable: true } });
    const result = await harness.executor.execute(processPlan({
      resultDurable: true,
      ...override,
    }), ctx);
    assert.equal(result.terminalBlocked, true);
    assert.equal(harness.calls.some(call => call[0] === 'complete-session-turn'), false);
    assert.equal(harness.calls.some(call => call[0] === 'freeze-interrupted'), false);
    assert.equal(harness.calls.some(call => call[0] === 'classify'), false);
    assert.equal(harness.calls.some(call => call[0] === 'outcome'), false);
  }
});

test('executor terminalizes a retry plan instead of applying retry-only effects', async () => {
  const harness = createHarness();
  const ctx = context({ runner: { resultEvent: false }, turn: { ...context().turn, resultDurable: false } });
  ctx.cs._activeRunner = ctx.runner;
  const retry = planTurnFinalization({
    completion: { version: 1, state: 'failed', reason: 'turn.failed', settled: true },
    current: true, runnerKind: 'process', cli: 'codex', hasOutput: true,
    resultEvent: false, resultDurable: false, pendingStreamError: 'disconnect',
    nativeSession: true, codexDisconnectAttempt: 1,
  });
  assert.equal(retry.action, 'continue-codex');
  const result = await harness.executor.execute(retry, ctx);
  assert.equal(result.resolved.action, 'finalize');
  assert.equal(result.resolved.facts.retryUnavailable, true);
  assert.equal(ctx.cs.isStreaming, false);
  assert.equal(ctx.cs._activeRunner, null);
  assert.deepEqual(harness.calls.find(call => call[0] === 'classify'), ['classify', 'api-error']);
  assert.equal(harness.calls.some(call => call[0] === 'log-error'
    && call[1] === 'nonterminal-finalization-plan'), true);
});

test('executor contains host-port failures and freezes the turn', async () => {
  const harness = createHarness({ persistThrows: true });
  const ctx = context();
  const result = await harness.executor.execute(processPlan(), ctx);
  assert.equal(result.terminalBlocked, true);
  assert.equal(result.resolved.code, 'finalization_execution_failed');
  assert.equal(ctx.cs.isStreaming, false);
  assert.equal(ctx.cs._activeRunner, null);
  assert.equal(harness.calls.some(call => call[0] === 'freeze-interrupted'
    && call[1] === 'finalization_failed'), true);
  assert.equal(harness.calls.some(call => call[0] === 'broadcast' && call[1] === 'stream_end'), true);
});

test('executor containment also survives a malformed callback context', async () => {
  const harness = createHarness();
  const result = await harness.executor.execute(null, null);
  assert.equal(result.terminalBlocked, true);
  assert.equal(result.resolved.code, 'finalization_execution_failed');
});

test('unknown stream interruption freezes and never invokes automatic resume', async () => {
  const harness = createHarness({ resumed: true });
  const ctx = context({
    runnerKind: 'stream',
    cs: { ...context().cs, cli: 'claude', currentAssistantText: '', streamReplay: [] },
    persisted: { cli: 'claude' },
    runner: { resultEvent: false },
  });
  const plan = planTurnFinalization({
    completion: { version: 1, state: 'completed', settled: true },
    current: true,
    runnerKind: 'stream',
    cli: 'claude',
    hasOutput: false,
    resultEvent: false,
    resultDurable: false,
  });
  await harness.executor.execute(plan, ctx);
  assert.equal(harness.calls.some(call => call[0] === 'resume-interrupted'), false);
  assert.equal(harness.calls.some(call => call[0] === 'freeze-interrupted'), true);
  assert.deepEqual(harness.calls.find(call => call[0] === 'status'), ['status', 'waiting']);
  assert.equal(harness.calls.some(call => call[0] === 'broadcast' && call[1] === 'stream_end'), true);
});

test('the boundary verdict reaches the classify port instead of being dropped', async () => {
  const harness = createHarness();
  const ctx = context({
    runnerKind: 'stream',
    cs: { ...context().cs, cli: 'claude', currentAssistantText: '', streamReplay: [] },
    persisted: { cli: 'claude' },
    runner: { resultEvent: false },
  });
  await harness.executor.execute(planTurnFinalization({
    completion: { version: 1, state: 'completed', settled: true },
    current: true, runnerKind: 'stream', cli: 'claude',
    hasOutput: false, resultEvent: false, resultDurable: false, apiError: true,
  }), ctx);
  assert.deepEqual(harness.calls.find(call => call[0] === 'classify'), ['classify', 'api-error']);
  assert.equal(harness.classifyOptions[0].turnId, 'turn-1');
  assert.equal(harness.classifyOptions[0].taskId, 'task-at-admission');

  // Every branch labels its turn boundary; the host forwards the label verbatim
  // and leaves it to the classify centre to decide which labels are conclusive.
  const plain = createHarness();
  await plain.executor.execute(planTurnFinalization({
    completion: { version: 1, state: 'completed', settled: true },
    current: true, runnerKind: 'stream', cli: 'claude',
    hasOutput: true, resultEvent: true, resultDurable: true,
  }), context({
    runnerKind: 'stream',
    cs: { ...context().cs, cli: 'claude', streamReplay: [] },
    persisted: { cli: 'claude' },
  }));
  assert.deepEqual(plain.calls.find(call => call[0] === 'classify'), ['classify', 'succeeded']);
});

test('a reserved provider handoff reaches the fault classifier', async () => {
  const harness = createHarness();
  const ctx = context({ autoProviderHandoffPending: true });
  await harness.executor.execute(processPlan({ apiError: true }), ctx);
  assert.equal(harness.classifyOptions.length, 1);
  assert.equal(harness.classifyOptions[0].handoffPending, true);
});

test('finalize host fails closed when a required runtime port is absent', async () => {
  assert.throws(() => createTurnFinalizationExecutor({}), /finalize host port missing/);
});

test('question snapshots surround both phases and wait for the live sync promise', async () => {
  const { ports, calls } = createHarness();
  const ctx = context();
  const snapshots = [];
  let releaseSync;
  let markSyncStarted;
  const syncStarted = new Promise(resolve => { markSyncStarted = resolve; });
  ports.withQuestionSnapshot = function (session, phase) {
    assert.equal(this, ports);
    assert.equal(session, ctx.sessionName);
    snapshots.push(calls.length);
    return phase();
  };
  ports.syncQuestionTurn = function (session) {
    assert.equal(this, ports);
    assert.equal(session, ctx.sessionName);
    markSyncStarted();
    return new Promise(resolve => { releaseSync = resolve; });
  };
  const executor = createTurnFinalizationExecutor(ports);
  let finished = false;
  const done = executor.execute(processPlan(), ctx).then(result => { finished = true; return result; });
  assert.equal(snapshots.length, 1);
  await syncStarted;
  assert.equal(snapshots.length, 2);
  assert.equal(calls.filter(([name]) => name === 'persist').length, 1);
  assert.equal(finished, false);
  releaseSync();
  assert.equal((await done).appendPersisted, true);
});

test('a snapshot exception after a durable write retains its identity and never retries commit', async () => {
  const { ports, calls } = createHarness();
  const marker = { failure: 'after-commit' };
  let snapshots = 0;
  ports.withQuestionSnapshot = (_session, phase) => {
    snapshots++;
    const result = phase();
    if (snapshots === 2) throw marker;
    return result;
  };
  await assert.rejects(createTurnFinalizationExecutor(ports).execute(processPlan(), context()),
    reason => reason === marker);
  assert.equal(snapshots, 2);
  assert.equal(calls.filter(([name]) => name === 'persist').length, 1);
  assert.equal(calls.filter(([name]) => name === 'usage').length, 1);
});

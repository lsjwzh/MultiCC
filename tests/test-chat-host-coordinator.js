'use strict';

const assert = require('node:assert/strict');
const crypto = require('node:crypto');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');
const { EventEmitter } = require('node:events');
const { getNative } = require('../src/native/binding');
const {
  normalizeTurnRequest,
  createTurnLifecycle,
  createRunnerOwnership,
  createDeliveryProof,
  CHAT_HOST_PORTS,
  assertChatHostPorts,
  isCurrentTurnRunner,
  assistantCheckpointKey,
  decideRunnerFinality,
  createChatHostCoordinator,
  createChatHostRuntime,
  modelAttributionFor,
  modelAttributionField,
} = require('../src/native/binding').chatApi;

function makeRequest(overrides = {}) {
  return normalizeTurnRequest({
    sessionId: 'session-1',
    text: 'finish the task',
    cli: 'claude',
    turnCount: 0,
    hasNativeSession: false,
    ...overrides,
  });
}

function makeOwned(overrides = {}) {
  const request = makeRequest(overrides.request);
  const turn = createTurnLifecycle(request, { turnId: overrides.turnId || 'turn-1' });
  const runner = createRunnerOwnership(turn, {
    runnerId: overrides.runnerId || 'runner-1',
    kind: overrides.kind || (request.cli === 'claude' ? 'stream' : 'process'),
    ...(overrides.providerAttempt ? { providerAttempt: overrides.providerAttempt } : {}),
    ...(overrides.routeProof ? { routeProof: overrides.routeProof } : {}),
    ...(overrides.usageAttribution ? { usageAttribution: overrides.usageAttribution } : {}),
  });
  runner.completionOutcome = { version: 1, state: 'completed', settled: true };
  return { request, turn, runner, currentTurn: turn, currentRunner: runner };
}

function makePorts(overrides = {}) {
  return {
    history: { appendFinal: overrides.appendFinal || (() => true) },
    usage: {
      commit: overrides.commitUsage || (() => true),
      ...(overrides.afterUsageCommit ? { afterCommit: overrides.afterUsageCommit } : {}),
    },
    effects: { deliver: overrides.deliverEffect || (() => ({ ok: true })) },
  };
}

test('host ports are narrow and coordinator imports no runtime I/O', async () => {
  assert.deepEqual(CHAT_HOST_PORTS, {
    history: ['appendFinal'], usage: ['commit'], effects: [],
  });
  const ports = makePorts();
  assert.equal(assertChatHostPorts(ports), ports);
  assert.throws(() => assertChatHostPorts({}), /port missing/);
  assert.throws(() => assertChatHostPorts({
    ...ports, usage: { ...ports.usage, afterCommit: true },
  }), /usage\.afterCommit/);
  for (const part of ['coordinator.rs', 'coordinator/append.rs', 'coordinator/usage.rs', 'delivery.rs']) {
    const source = fs.readFileSync(path.join(__dirname, '../native/addon/src/chat_host', part), 'utf8');
    assert.doesNotMatch(source, /(?:std|tokio)::(?:fs|net|process)|rusqlite|reqwest/);
  }
});

test('production helper surface exposes ownership and byte-compatible assistant checkpoint keys', async () => {
  const owned = makeOwned();
  assert.equal(isCurrentTurnRunner({
    currentTurn: owned.turn, currentRunner: owned.runner,
  }, owned.turn, owned.runner), true);
  assert.equal(isCurrentTurnRunner({
    currentTurn: owned.turn, currentRunner: {},
  }, owned.turn, owned.runner), false);
  assert.equal(isCurrentTurnRunner({
    _activeTurn: owned.turn, _activeRunner: owned.runner,
  }, owned.turn, owned.runner), true, 'server chat-session field names are accepted directly');
  const output = { text: 'answer', tools: [{ name: 'Read', id: 'tool-1' }], cost: 0.5 };
  const legacy = crypto.createHash('sha256').update(JSON.stringify({
    text: output.text, tools: output.tools, cost: output.cost,
  })).digest('hex');
  assert.equal(assistantCheckpointKey(output), legacy);
  assert.equal(assistantCheckpointKey({
    currentAssistantText: output.text,
    currentToolCalls: output.tools,
    currentCost: output.cost,
  }), legacy, 'server chat-session output fields remain byte compatible');
  assert.equal(createChatHostCoordinator(makePorts()).assistantCheckpointKey(output), legacy);
});

test('Claude stream and process runners keep different finality contracts', async () => {
  const stream = makeOwned({ kind: 'stream' }).runner;
  const processRunner = makeOwned({ kind: 'process', request: { cli: 'codex' } }).runner;
  assert.deepEqual(decideRunnerFinality(stream, { normalExit: true }), {
    final: false, code: 'stream_result_event_required',
  });
  assert.deepEqual(decideRunnerFinality(processRunner, { normalExit: true }), {
    final: true, code: null,
  });
  assert.equal(decideRunnerFinality(processRunner, { normalExit: true, isRetry: true }).final, false);
  stream.resultEvent = true;
  assert.equal(decideRunnerFinality(stream, {}).final, true);
});

test('Rust runner finality matches the existing stream and process boundary rules', async () => {
  function previous(runner, facts) {
    if (!runner) return { final: false, code: 'runner_required' };
    if (runner.killReason || facts.killReason) return { final: false, code: 'explicit_lifecycle_stop' };
    if (runner.retryPlanned || facts.retryPlanned === true) return { final: false, code: 'retry_pending' };
    if (facts.apiError === true) return { final: false, code: 'api_error' };
    if (facts.adapterError === true) return { final: false, code: 'adapter_error' };
    if (runner.kind === 'stream') return { final: runner.resultEvent === true,
      code: runner.resultEvent === true ? null : 'stream_result_event_required' };
    const final = runner.resultEvent === true || (facts.normalExit === true && facts.isRetry !== true);
    return { final, code: final ? null : facts.isRetry === true ? 'retry_result_event_required' : 'clean_exit_required' };
  }
  for (let mask = 0; mask < 1024; mask++) {
    const runner = { kind: mask & 1 ? 'stream' : 'process', resultEvent: !!(mask & 2),
      killReason: mask & 4 ? 'cancelled' : null, retryPlanned: !!(mask & 8) };
    const facts = { normalExit: !!(mask & 16), isRetry: !!(mask & 32), apiError: !!(mask & 64),
      adapterError: !!(mask & 128), killReason: mask & 256 ? 'stopped' : null, retryPlanned: !!(mask & 512) };
    assert.deepEqual(decideRunnerFinality(runner, facts), previous(runner, facts));
  }
  assert.deepEqual(decideRunnerFinality(null, null), previous(null, null));
});

test('stream finality preserves result getter reads and their side effects', async () => {
  let count = 0;
  const runner = { kind: 'stream', get resultEvent() { return ++count === 1; } };
  assert.deepEqual(decideRunnerFinality(runner, {}), { final: true, code: 'stream_result_event_required' });
  assert.equal(count, 2);
  assert.throws(() => decideRunnerFinality({ get killReason() { throw new Error('stop'); } }, {}), /stop/);
});

test('stale runner cannot append, commit usage, reserve effects or mutate current turn', async () => {
  let calls = 0;
  const coordinator = createChatHostCoordinator(makePorts({
    appendFinal: () => { calls++; return true; },
    commitUsage: () => { calls++; return true; },
    deliverEffect: () => { calls++; return { ok: true }; },
  }));
  const old = makeOwned({ turnId: 'turn-old', runnerId: 'runner-old' });
  const current = makeOwned({ turnId: 'turn-new', runnerId: 'runner-new' });
  const facts = {
    ...old,
    currentTurn: current.turn,
    currentRunner: current.runner,
    boundary: 'result',
    message: { role: 'assistant', content: 'late' },
    usage: { input_tokens: 1 },
  };
  const result = await coordinator.finalize(facts);
  assert.equal(result.code, 'stale_runner');
  assert.equal(old.turn.resultDurable, false);
  assert.equal(old.runner.resultEvent, false);
  assert.equal(coordinator.reservePostTurn(facts).code, 'stale_runner');
  assert.equal(calls, 0);
});

test('final result append reserves the turn across synchronous reentry and releases after errors', async () => {
  for (const plainTurn of [false, true]) {
    const owned = makeOwned();
    if (plainTurn) { owned.turn = { ...owned.turn }; owned.currentTurn = owned.turn; }
    let writes = 0;
    const nested = [];
    const input = { ...owned, boundary: 'result', message: { role: 'assistant', content: 'done' } };
    const coordinator = createChatHostCoordinator(makePorts({ appendFinal: () => {
      writes++;
      nested.push(coordinator.appendResult(input));
      if (writes === 1) return false;
      if (writes === 2) throw new Error('write failed');
      return true;
    } }));
    assert.equal((await coordinator.appendResult(input)).code, 'result_not_durable');
    assert.equal((await coordinator.appendResult(input)).code, 'append_failed');
    assert.equal((await coordinator.appendResult(input)).durable, true);
    assert.equal(writes, 3);
    const nestedResults = await Promise.all(nested);
    assert.deepEqual(nestedResults.map(item => item.code), Array(3).fill('result_append_in_flight'));
    assert.equal(owned.turn.resultDurable, true);
  }
});

test('durable final output cannot be claimed by a different retry runner', async () => {
  const owned = makeOwned();
  const coordinator = createChatHostCoordinator(makePorts());
  assert.equal((await coordinator.appendResult({ ...owned, boundary: 'result', message: { role: 'assistant', content: 'first' } })).durable, true);
  const retry = createRunnerOwnership(owned.turn, { runnerId: 'retry', kind: 'process' });
  const result = await coordinator.appendResult({ ...owned, runner: retry, currentRunner: retry,
    boundary: 'result', message: { role: 'assistant', content: 'second' } });
  assert.equal(result.code, 'result_owned_by_other_runner');
  assert.equal(result.durable, false);
  assert.equal(owned.turn.resultRunnerId, owned.runner.runnerId);
});

test('a persisted append whose runner was replaced reports persistence without granting ownership', async () => {
  for (const plainTurn of [false, true]) {
    const owned = makeOwned();
    if (plainTurn) { owned.turn = { ...owned.turn }; owned.currentTurn = owned.turn; }
    const next = makeOwned({ turnId: 'next-turn', runnerId: 'next-runner' });
    let currentTurn = owned.turn;
    let currentRunner = owned.runner;
    const coordinator = createChatHostCoordinator(makePorts({ appendFinal: () => {
      currentTurn = next.turn;
      currentRunner = next.runner;
      return true;
    } }));
    const result = await coordinator.appendResult({ turn: owned.turn, runner: owned.runner,
      get currentTurn() { return currentTurn; }, get currentRunner() { return currentRunner; },
      boundary: 'result', message: { role: 'assistant', content: 'persisted' } });
    assert.equal(result.persisted, true);
    assert.equal(result.durable, false);
    assert.equal(result.code, 'stale_runner');
    assert.equal(owned.turn.resultDurable, false);
    assert.equal(next.turn.resultDurable, false);
  }
});

test('stale confirmed final blocks another runner and recovers only for its original owner', async () => {
  for (const plainTurn of [false, true]) {
    const owned = makeOwned();
    if (plainTurn) { owned.turn = { ...owned.turn }; owned.currentTurn = owned.turn; }
    const replacement = createRunnerOwnership(owned.turn, { runnerId: owned.runner.runnerId, kind: 'process' });
    let currentRunner = owned.runner;
    let writes = 0;
    const coordinator = createChatHostCoordinator(makePorts({ appendFinal: () => {
      writes++;
      currentRunner = replacement;
      return true;
    } }));
    const input = { turn: owned.turn, runner: owned.runner, currentTurn: owned.turn,
      get currentRunner() { return currentRunner; }, boundary: 'result',
      message: { role: 'assistant', content: 'persisted' } };
    const stale = await coordinator.appendResult(input);
    assert.equal(stale.persisted, true);
    assert.equal(stale.code, 'stale_runner');
    assert.equal(owned.turn.resultDurable, false, 'the replacement is not granted a final result');
    const retry = await coordinator.appendResult({ ...input, runner: replacement, currentRunner: replacement });
    assert.equal(retry.code, 'result_owned_by_other_runner');
    assert.equal(retry.durable, false);
    assert.equal(writes, 1, 'a distinct runner with the same id cannot append again');
    currentRunner = owned.runner;
    const recovered = await coordinator.appendResult(input);
    assert.equal(recovered.code, 'already_durable');
    assert.equal(recovered.durable, true);
    assert.equal(owned.turn.resultRunnerId, owned.runner.runnerId);
    assert.equal(writes, 1, 'the original owner recovers the receipt without writing again');
  }
});

test('partial checkpoints do not occupy the final-result receipt', async () => {
  const owned = makeOwned({ kind: 'process' });
  let writes = 0;
  const coordinator = createChatHostCoordinator(makePorts({ appendFinal: () => { writes++; return true; } }));
  const partial = await coordinator.appendResult({ ...owned, boundary: 'close', facts: { normalExit: false },
    checkpointKey: 'partial', message: { role: 'assistant', content: 'partial' } });
  assert.equal(partial.partial, true);
  assert.equal(partial.persisted, true);
  assert.equal(partial.durable, false);
  const final = await coordinator.appendResult({ ...owned, boundary: 'result', message: { role: 'assistant', content: 'final' } });
  assert.equal(final.durable, true);
  assert.equal(writes, 2);
});

test('result append and close retry can both fail without creating durable proof or post-turn effects', async () => {
  let appendCalls = 0;
  const owned = makeOwned({ request: { originDispatchId: 'dispatch-failure' } });
  const coordinator = createChatHostCoordinator(makePorts({
    appendFinal: () => { appendCalls++; return false; },
  }));
  const first = await coordinator.finalize({
    ...owned,
    boundary: 'result',
    message: { role: 'assistant', content: 'generated' },
    facts: {},
  });
  assert.equal(first.append.code, 'result_not_durable');
  assert.equal(owned.runner.resultEvent, true);
  const close = await coordinator.finalize({
    ...owned,
    boundary: 'close',
    message: { role: 'assistant', content: 'generated' },
    facts: { normalExit: true },
  });
  assert.equal(close.append.code, 'result_not_durable');
  assert.equal(close.postTurn.code, 'result_not_durable');
  assert.equal(owned.turn.resultDurable, false);
  assert.equal(owned.turn.postTurnClaimed, false);
  assert.equal(owned.turn.lineage.operationId, 'dispatch-failure');
  assert.equal(appendCalls, 2, 'close must get one recovery attempt after result append failure');
});

test('explicit lifecycle kill persists only a checkpoint and never promotes or routes it', async () => {
  const appends = [];
  const owned = makeOwned({ kind: 'stream' });
  const coordinator = createChatHostCoordinator(makePorts({
    appendFinal: input => { appends.push(input); return true; },
  }));
  const result = await coordinator.finalize({
    ...owned,
    boundary: 'close',
    checkpointKey: 'partial-sha',
    message: { role: 'assistant', content: 'partial' },
    facts: { killReason: 'shutdown', interrupted: true, normalExit: true },
  });
  assert.equal(result.append.persisted, true);
  assert.equal(result.append.partial, true);
  assert.equal(result.append.durable, false);
  assert.equal(result.postTurn.code, 'result_not_durable');
  assert.equal(owned.runner.killReason, 'shutdown');
  assert.equal(appends[0].final, false);
  assert.equal(appends[0].partial, true);

  const repeated = await coordinator.appendResult({
    ...owned,
    boundary: 'close',
    checkpointKey: 'partial-sha',
    message: { role: 'assistant', content: 'partial' },
    facts: { killReason: 'shutdown' },
  });
  assert.equal(repeated.code, 'partial_already_durable');
  assert.equal(appends.length, 1, 'same durable partial must not be appended twice');
});

test('retry runner preserves dispatch lineage but cannot inherit an earlier result event', async () => {
  const owned = makeOwned({
    kind: 'process',
    request: { cli: 'codex', originDispatchId: 'dispatch-retry', originContinue: true },
  });
  let appendAttempt = 0;
  const coordinator = createChatHostCoordinator(makePorts({
    appendFinal: () => ++appendAttempt > 1,
  }));
  const failed = await coordinator.finalize({
    ...owned,
    boundary: 'result',
    message: { role: 'assistant', content: 'attempt one' },
    facts: { retryPlanned: true },
  });
  assert.equal(failed.postTurn.code, 'result_not_durable');
  assert.equal(owned.runner.retryPlanned, true);
  assert.equal(owned.turn.lineage.operationId, 'dispatch-retry');
  assert.equal(owned.turn.launchReason, 'continue');

  // A retry is a new runner for the same logical turn. It keeps immutable
  // lineage but receives no result evidence from the previous process.
  const retry = createRunnerOwnership(owned.turn, { runnerId: 'runner-retry', kind: 'process' });
  const retryHost = { ...owned, currentRunner: retry, runner: retry };
  assert.equal(retry.resultEvent, false);
  const retryClose = await coordinator.finalize({
    ...retryHost,
    boundary: 'close',
    message: { role: 'assistant', content: 'partial retry output' },
    facts: { normalExit: true, isRetry: true },
  });
  assert.equal(retryClose.append.partial, true);
  assert.equal(retryClose.append.durable, false);
  assert.equal(owned.turn.lineage.operationId, 'dispatch-retry');
});

test('authoritative usage commit is retriable, runner-owned and claimed exactly once', async () => {
  const owned = makeOwned({ kind: 'process', request: { cli: 'codex' } });
  const writes = [false, true];
  let commitCalls = 0;
  let observerCalls = 0;
  const coordinator = createChatHostCoordinator(makePorts({
    commitUsage: input => {
      assert.equal(input.idempotencyKey, 'usage:turn-1:runner-1');
      return writes[commitCalls++];
    },
    afterUsageCommit: () => { observerCalls++; throw new Error('derived stats unavailable'); },
  }));
  const final = await coordinator.appendResult({
    ...owned,
    boundary: 'result',
    message: { role: 'assistant', content: 'done' },
  });
  assert.equal(final.durable, true);
  assert.equal(coordinator.commitUsage({ ...owned, usage: { input_tokens: 4 } }).code, 'usage_commit_failed');
  assert.equal(owned.runner.usageRecorded, undefined);
  const recovered = coordinator.commitUsage({ ...owned, usage: { input_tokens: 4 } });
  assert.equal(recovered.committed, true);
  assert.equal(recovered.observerError, 'derived stats unavailable');
  assert.equal(owned.runner.usageRecorded, true);
  assert.equal(coordinator.commitUsage({ ...owned, usage: { input_tokens: 4 } }).code, 'usage_already_recorded');
  assert.equal(commitCalls, 2);
  assert.equal(observerCalls, 1);
});

test('usage write rejects synchronous reentry and releases the reservation on failure', async () => {
  for (const plainRunner of [false, true]) {
    const owned = makeOwned({ kind: 'process', request: { cli: 'codex' } });
    if (plainRunner) {
      owned.runner = { ...owned.runner };
      owned.currentRunner = owned.runner;
    }
    let calls = 0;
    const nested = [];
    const input = { ...owned, usage: { input_tokens: 4 } };
    const coordinator = createChatHostCoordinator(makePorts({
      commitUsage: () => {
        calls++;
        nested.push(coordinator.commitUsage(input));
        if (calls === 1) throw new Error('temporary write failure');
        return true;
      },
    }));
    await coordinator.appendResult({ ...owned, boundary: 'result', message: { role: 'assistant', content: 'done' } });
    const failed = coordinator.commitUsage(input);
    assert.equal(failed.code, 'usage_commit_failed');
    assert.equal(nested[0].code, 'usage_in_flight');
    assert.equal(owned.runner.usageRecorded, undefined);
    assert.equal(coordinator.commitUsage(input).committed, true);
    assert.equal(nested[1].code, 'usage_in_flight');
    assert.equal(coordinator.commitUsage(input).code, 'usage_already_recorded');
    assert.equal(calls, 2, 'only the failed attempt and successful retry reach the writer');
  }
});

test('usage committed during runner replacement preserves the write but suppresses later effects', async () => {
  const owned = makeOwned();
  const next = makeOwned({ turnId: 'next', runnerId: 'next-runner' });
  let currentTurn = owned.turn;
  let currentRunner = owned.runner;
  let writes = 0;
  let observed = 0;
  const input = { turn: owned.turn, runner: owned.runner, usage: { input_tokens: 5 },
    get currentTurn() { return currentTurn; }, get currentRunner() { return currentRunner; } };
  const coordinator = createChatHostCoordinator(makePorts({ commitUsage: () => {
    writes++;
    currentTurn = next.turn;
    currentRunner = next.runner;
    return true;
  }, afterUsageCommit: () => { observed++; } }));
  await coordinator.appendResult({ ...owned, boundary: 'result', message: { role: 'assistant', content: 'done' } });
  const result = coordinator.commitUsage(input);
  assert.equal(result.committed, true, 'the external write succeeded');
  assert.equal(result.code, 'stale_runner');
  assert.equal(owned.runner.legacyUsageRecorded, true);
  assert.equal(owned.runner.usageRecorded, undefined);
  assert.equal(observed, 0);
  currentTurn = owned.turn;
  currentRunner = owned.runner;
  assert.equal(coordinator.commitUsage(input).committed, true);
  assert.equal(writes, 1, 'a retry never repeats a confirmed legacy write');
  assert.equal(observed, 1);
});

test('production host does not update replacement state after a successful stale append', async () => {
  for (const replaceStateObject of [false, true]) {
    const owned = makeOwned();
    const next = makeOwned({ turnId: 'next', runnerId: 'next-runner' });
    const state = { _activeTurn: owned.turn, _activeRunner: owned.runner, _resultSaved: false };
    let live = state;
    let writes = 0;
    const effects = [];
    const runtime = createChatHostRuntime({
      appendMessage: () => {
        writes++;
        if (replaceStateObject) live = { _activeTurn: next.turn, _activeRunner: next.runner, _resultSaved: 'new' };
        else Object.assign(state, { _activeTurn: next.turn, _activeRunner: next.runner, _resultSaved: 'new' });
        return true;
      },
      persistUsage: () => { effects.push('usage'); return true; },
      afterUsageCommit: () => effects.push('observer'),
      getSessionState: () => live,
      consumeHandoff: () => effects.push('handoff'),
      emitTurnComplete: () => effects.push('turn-complete'),
      emitDispatchComplete: () => effects.push('dispatch'),
      emitGatewayComplete: () => effects.push('gateway'),
      logSuppressed: () => {},
    });
    const persisted = await runtime.persistFinalAssistantResult('session-1', state, owned.turn, owned.runner,
      { role: 'assistant', content: 'old result' }, { resultEvent: true });
    assert.equal(persisted, false);
    assert.equal(writes, 1, 'the history write completed');
    assert.equal(live._resultSaved, 'new', 'the replacement keeps its own state');
    assert.equal(owned.turn.resultDurable, false);
    assert.equal(next.turn.resultDurable, false);
    assert.equal(runtime.recordDurableTurnUsage('session-1', owned.runner, { input_tokens: 5 }), false);
    assert.equal(runtime.runDurablePostTurn('session-1', state, {}, owned.turn, owned.runner, 'old'), false);
    assert.deepEqual(effects, []);
  }
});

test('runner replacement preserves old dispatch and gateway notifications without exposing the new chat state', async () => {
  for (const route of ['dispatch', 'gateway']) for (const switchAt of ['handoff', 'turn-complete']) {
    for (const replaceState of [false, true]) {
      const owned = makeOwned({ request: route === 'dispatch' ? { originDispatchId: 'old-operation' } : {} });
      owned.turn.requestId = 'old-request';
      const next = makeOwned({ turnId: 'next', runnerId: 'next-runner' });
      const state = { _activeTurn: owned.turn, _activeRunner: owned.runner };
      let live = state;
      const replacement = { _activeTurn: next.turn, _activeRunner: next.runner,
        _resultSaved: 'replacement', _continuationLineage: { turnId: 'next' } };
      const effects = [];
      const switchRunner = () => { if (replaceState) live = replacement; else Object.assign(state, replacement); };
      const bus = new EventEmitter();
      bus.on('chat:turn-complete', (id, chat, completion) => {
        effects.push(['turn-complete', id, chat, completion.turnId]);
        if (switchAt === 'turn-complete') switchRunner();
      });
      bus.on('chat:dispatch-complete', (...args) => effects.push(['dispatch', ...args]));
      bus.on('chat:gateway-turn-complete', (...args) => effects.push(['gateway', ...args]));
      const runtime = createChatHostRuntime({
        appendMessage: () => true,
        persistUsage: () => true,
        afterUsageCommit() {},
        getSessionState: () => live,
        consumeHandoff() { effects.push(['handoff']); if (switchAt === 'handoff') switchRunner(); },
        ...getNative().hostChatPostTurnPorts({ bus, roles: { snapshot() {} }, logger: { info() {} } }),
      });
      assert.equal((await runtime.persistFinalAssistantResult('session-1', state, owned.turn, owned.runner,
        { role: 'assistant', content: 'done' }, { resultEvent: true })), true);
      assert.equal(runtime.runDurablePostTurn('session-1', state,
        { type: route === 'gateway' ? 'gateway' : 'normal' }, owned.turn, owned.runner, 'old answer'), false);
      assert.deepEqual(effects.map(event => event[0]), switchAt === 'handoff'
        ? ['handoff', route] : ['handoff', 'turn-complete', route]);
      if (switchAt === 'turn-complete') {
        assert.equal(effects[1][2], state);
        assert.equal(effects[1][3], owned.turn.turnId);
      }
      assert.deepEqual(effects.at(-1), route === 'dispatch'
        ? ['dispatch', 'old-operation', 'session-1', 'old answer']
        : ['gateway', 'old answer', 'session-1', owned.turn.turnId, 'old-request']);
      assert.equal(live._resultSaved, 'replacement');
      assert.deepEqual(live._continuationLineage, { turnId: 'next' });
      assert.equal(owned.turn.postTurnClaimed, true, 'the in-process plan was already claimed');
    }
  }
});

test('a failed earlier effect does not suppress an independent dispatch notification', async () => {
  const owned = makeOwned({ request: { originDispatchId: 'old-operation' } });
  const state = { _activeTurn: owned.turn, _activeRunner: owned.runner };
  const effects = [];
  const runtime = createChatHostRuntime({
    appendMessage: () => true, persistUsage: () => true, afterUsageCommit() {}, getSessionState: () => state,
    consumeHandoff() { throw new Error('handoff failed'); },
    emitTurnComplete: () => effects.push('turn-complete'),
    emitDispatchComplete: () => effects.push('dispatch'),
    emitGatewayComplete: () => effects.push('gateway'), logSuppressed() {},
  });
  await runtime.persistFinalAssistantResult('session-1', state, owned.turn, owned.runner,
    { role: 'assistant', content: 'done' }, { resultEvent: true });
  assert.throws(() => runtime.runDurablePostTurn('session-1', state, {}, owned.turn, owned.runner, 'done'), /handoff failed/);
  assert.deepEqual(effects, ['turn-complete', 'dispatch']);
});

test('dispatch return is claimed only after matching durable delivery proof', async () => {
  const owned = makeOwned({ request: { originDispatchId: 'dispatch-proof' } });
  let proofMode = false;
  let deliveries = 0;
  const coordinator = createChatHostCoordinator(makePorts({
    deliverEffect: effect => {
      deliveries++;
      return proofMode
        ? createDeliveryProof({
          effectId: effect.effectId,
          deliveryId: 'outbox-1',
          durable: true,
          delivered: true,
        })
        : { ok: true };
    },
  }), { nextReservationId: (() => { let n = 0; return () => `reservation-${++n}`; })() });
  await coordinator.appendResult({
    ...owned,
    boundary: 'result',
    message: { role: 'assistant', content: 'done' },
  });

  const firstPlan = coordinator.reservePostTurn({
    ...owned, sessionType: 'normal', finalText: 'done',
  });
  assert.equal(firstPlan.route, 'dispatch-return');
  const rejected = await coordinator.deliverPostTurn(firstPlan, owned);
  assert.equal(rejected.code, 'delivery_proof_required');
  assert.equal(owned.turn.postTurnClaimed, false);
  assert.equal(owned.turn.postTurnReservation, null);

  proofMode = true;
  const retryPlan = coordinator.reservePostTurn({
    ...owned, sessionType: 'normal', finalText: 'done',
  });
  const delivered = await coordinator.deliverPostTurn(retryPlan, owned);
  assert.equal(delivered.ok, true);
  assert.equal(delivered.route, 'dispatch-return');
  assert.deepEqual(delivered.receipts, [{
    type: 'ack-delivery',
    effectId: 'dispatch-return:dispatch-proof',
    deliveryId: 'outbox-1',
  }]);
  assert.equal(owned.turn.postTurnClaimed, true);
  assert.equal(coordinator.reservePostTurn({ ...owned, finalText: 'done' }).code,
    'post_turn_already_claimed');
  assert.equal(deliveries, 2);
});

test('production sync claim/plan preserves port order and never fabricates delivery proof', async () => {
  const order = [];
  const owned = makeOwned({ request: { originDispatchId: 'dispatch-sync-plan' } });
  const coordinator = createChatHostCoordinator(makePorts({
    appendFinal: () => { order.push('history.appendFinal'); return true; },
    commitUsage: () => { order.push('usage.commit'); return true; },
    afterUsageCommit: () => { order.push('usage.afterCommit'); },
    deliverEffect: () => { order.push('effects.deliver'); return { ok: true }; },
  }));
  const result = await coordinator.finalize({
    ...owned,
    boundary: 'result',
    message: { role: 'assistant', content: 'done' },
    usage: { input_tokens: 3 },
    facts: {},
  });
  assert.equal(result.ok, true);
  assert.deepEqual(order, ['history.appendFinal', 'usage.commit', 'usage.afterCommit']);

  const plan = coordinator.claimPostTurnPlan({
    ...owned, sessionType: 'normal', finalText: 'done',
  });
  assert.equal(plan.ok, true);
  assert.equal(plan.route, 'dispatch-return');
  assert.equal(plan.deliveryProven, false);
  assert.deepEqual(plan.effects.map(effect => effect.type), [
    'consume-cli-handoff', 'turn-complete', 'complete-dispatch',
  ]);
  const dispatchEffect = plan.effects[2];
  assert.equal(dispatchEffect.requiresDeliveryProof, true,
    'legacy bus execution must not be mislabeled as a durable delivery');
  assert.equal(order.includes('effects.deliver'), false,
    'sync production plan must not invoke an async bus/effect adapter');
  assert.equal(owned.turn.postTurnClaimed, true);
});

test('future proof-aware delivery fails closed when no effect adapter is configured', async () => {
  const owned = makeOwned({ request: { originDispatchId: 'dispatch-no-port' } });
  const ports = makePorts();
  delete ports.effects;
  const coordinator = createChatHostCoordinator(ports);
  await coordinator.appendFinal({
    ...owned, boundary: 'result', message: { role: 'assistant', content: 'done' },
  });
  const plan = coordinator.reservePostTurn({ ...owned, finalText: 'done' });
  const result = await coordinator.deliverPostTurn(plan, owned);
  assert.equal(result.code, 'effects_port_missing');
  assert.equal(owned.turn.postTurnClaimed, false);
  assert.equal(owned.turn.postTurnReservation, null);
});

test('ownership is rechecked after asynchronous effect delivery', async () => {
  const owned = makeOwned({ request: { originDispatchId: 'dispatch-stale' } });
  let release;
  const waiting = new Promise(resolve => { release = resolve; });
  const coordinator = createChatHostCoordinator(makePorts({
    deliverEffect: async effect => {
      await waiting;
      return createDeliveryProof({
        effectId: effect.effectId, deliveryId: 'outbox-stale', durable: true, delivered: true,
      });
    },
  }));
  await coordinator.appendResult({ ...owned, boundary: 'result', message: { role: 'assistant', content: 'done' } });
  const plan = coordinator.reservePostTurn({ ...owned, finalText: 'done' });
  const current = { turn: owned.turn, runner: owned.runner };
  const delivery = coordinator.deliverPostTurn(plan, {
    ...owned,
    get currentTurn() { return current.turn; },
    get currentRunner() { return current.runner; },
  });
  current.turn = makeOwned({ turnId: 'new-turn' }).turn;
  current.runner = makeOwned({ turnId: 'new-turn-2' }).runner;
  release();
  const result = await delivery;
  assert.equal(result.code, 'stale_runner');
  assert.equal(owned.turn.postTurnClaimed, false);
});

test('host runtime composes production ports without leaking effect switches back to server', async () => {
  const owned = makeOwned();
  const state = {
    _activeTurn: owned.turn,
    _activeRunner: owned.runner,
    _continuationLineage: { turnId: owned.turn.turnId },
    _resultSaved: false,
  };
  const events = [];
  const runtime = createChatHostRuntime({
    appendMessage: (sessionId, message) => {
      events.push(['append', sessionId, message.content]);
      return true;
    },
    persistUsage: (sessionId, usage) => {
      events.push(['usage', sessionId, usage.input_tokens]);
      return true;
    },
    afterUsageCommit: sessionId => events.push(['usage-observed', sessionId]),
    getSessionState: () => state,
    consumeHandoff: sessionId => events.push(['handoff', sessionId]),
    emitTurnComplete: (sessionId, host, completion) => {
      assert.equal(host, state);
      events.push(['turn-complete', sessionId, completion.turnId]);
    },
    emitDispatchComplete: () => { throw new Error('unexpected dispatch'); },
    emitGatewayComplete: () => { throw new Error('unexpected gateway'); },
    logSuppressed: detail => events.push(['suppressed', detail.reason]),
  });

  assert.equal((await runtime.persistFinalAssistantResult(
    'session-1', state, owned.turn, owned.runner,
    { role: 'assistant', content: 'done' },
    { resultEvent: true },
  )), true);
  assert.equal(state._resultSaved, true);
  assert.equal(runtime.recordDurableTurnUsage('session-1', owned.runner, { input_tokens: 3 }), true);
  assert.equal(runtime.runDurablePostTurn(
    'session-1', state, { type: 'normal' }, owned.turn, owned.runner, 'done', {},
  ), true);
  assert.deepEqual(events, [
    ['append', 'session-1', 'done'],
    ['usage', 'session-1', 3],
    ['usage-observed', 'session-1'],
    ['handoff', 'session-1'],
    ['turn-complete', 'session-1', 'turn-1'],
  ]);
  assert.equal(state._continuationLineage, null);
});

test('host runtime keeps history stable and commits usage to the frozen attempt provider', async () => {
  const route = Object.freeze({
    runtimeEpoch: 'epoch-1', decisionId: 'decision-1',
    routeAttemptId: 'attempt-2', routeGeneration: 2, attemptNo: 2,
    providerId: 'provider-b', providerName: 'Provider B', protocol: 'anthropic',
    model: 'model-b', providerRevision: 'revision-b',
  });
  const providerAttempt = Object.freeze({
    sessionId: 'session-1', turnId: 'turn-1', cli: 'claude', ...route,
  });
  const routeProof = Object.freeze({
    kind: 'provider-route',
    sessionId: 'session-1',
    cli: 'claude',
    transport: 'claude-stream',
    turnId: 'turn-1',
    resolved: true,
    route,
  });
  const usageAttribution = {
    providerId: 'provider-b', providerName: 'Provider B', cli: 'claude',
    protocol: 'anthropic', model: 'model-b', roleKind: 'main', routeName: 'main',
    runtimeEpoch: 'epoch-1', decisionId: 'decision-1', routeAttemptId: 'attempt-2',
    routeGeneration: 2, attemptNo: 2, providerRevision: 'revision-b',
  };
  const owned = makeOwned({ providerAttempt, routeProof, usageAttribution });
  const state = { _activeTurn: owned.turn, _activeRunner: owned.runner };
  let appended;
  let committed;
  const runtime = createChatHostRuntime({
    appendMessage: (_sessionId, message) => { appended = message; return true; },
    persistUsage: (_sessionId, usage, attribution) => { committed = { usage, attribution }; return true; },
    afterUsageCommit: () => {},
    getSessionState: () => state,
    consumeHandoff: () => {}, emitTurnComplete: () => {},
    emitDispatchComplete: () => {}, emitGatewayComplete: () => {}, logSuppressed: () => {},
  });
  const capability = 'pr1.c2Vzc2lvbi0x.cHJveHktcm91dGUtc2VjcmV0';
  assert.equal((await runtime.persistFinalAssistantResult(
    'session-1', state, owned.turn, owned.runner,
    {
      role: 'assistant', content: `done ${capability}`,
      tools: [{ name: 'Bash', result: `MULTICC_ROUTE=${capability}` }],
    }, { resultEvent: true },
  )), true);
  assert.equal(runtime.recordDurableTurnUsage('session-1', owned.runner, { input_tokens: 7 }), true);
  assert.equal(appended.providerRoute, undefined,
    'ephemeral attempt identity must not change the durable chat-history DTO');
  assert.doesNotMatch(JSON.stringify(appended), /pr1\./,
    'a model-readable route capability must never enter durable chat history');
  assert.match(appended.content, /REDACTED_PROVIDER_ROUTE/);
  assert.equal(committed.attribution.routeAttemptId, 'attempt-2');
  assert.equal(committed.attribution.providerId, 'provider-b');
});

test('host runtime never lets a typed Commander fan out through assistant markers', async () => {
  const owned = makeOwned({ request: { originDispatchId: 'taskboard-operation' } });
  const state = { _activeTurn: owned.turn, _activeRunner: owned.runner };
  owned.turn.resultDurable = true;
  owned.turn.resultRunnerId = owned.runner.runnerId;
  const events = [];
  const runtime = createChatHostRuntime({
    appendMessage: () => true,
    persistUsage: () => true,
    afterUsageCommit: () => {},
    getSessionState: () => state,
    consumeHandoff: () => events.push('handoff'),
    emitTurnComplete: () => events.push('turn-complete'),
    emitDispatchComplete: operationId => events.push(`return:${operationId}`),
    emitGatewayComplete: () => { throw new Error('unexpected gateway'); },
    logSuppressed: detail => events.push(`suppressed:${detail.reason}`),
  });

  assert.equal(runtime.runDurablePostTurn(
    'commander-1', state, { type: 'commander' }, owned.turn, owned.runner,
    '<<dispatch target="worker-1">do it</dispatch>>', {},
  ), true);
  assert.deepEqual(events, [
    'handoff', 'turn-complete', 'return:taskboard-operation',
  ]);
});

test('host runtime persists the turn role split only when sub-agent usage exists', async () => {
  const saved = [];
  const snapshots = new Map([
    ['with-sub', {
      main: { inputTokens: 5, outputTokens: 6, cacheRead: 7, cacheWrite: 8 },
      mainByProvider: [{ providerId: 'p-main', model: 'm1' }],
      sub: { inputTokens: 1, outputTokens: 2, cacheRead: 3, cacheWrite: 4 },
      subByProvider: [{ providerId: 'p-sub', model: 'm2' }],
    }],
    ['main-only', { main: { inputTokens: 5 }, mainByProvider: [], sub: null, subByProvider: [] }],
  ]);
  for (const sessionId of snapshots.keys()) {
    const owned = makeOwned();
    const state = { _activeTurn: owned.turn, _activeRunner: owned.runner, _resultSaved: false };
    const runtime = createChatHostRuntime({
      appendMessage: (_id, message) => { saved.push(message); return true; },
      persistUsage: () => true,
      afterUsageCommit() {},
      getSessionState: () => state,
      ...getNative().hostChatPostTurnPorts({
        roles: { snapshot: id => snapshots.get(id) }, bus: new EventEmitter(), logger: { info() {} },
      }),
      consumeHandoff() {},
    });
    await runtime.persistFinalAssistantResult(sessionId, state, owned.turn, owned.runner,
      { role: 'assistant', content: 'done' }, { resultEvent: true });
  }
  assert.deepEqual(saved[0].roleUsage.sub, { inputTokens: 1, outputTokens: 2, cacheRead: 3, cacheWrite: 4 });
  assert.equal(saved[0].roleUsage.subByProvider[0].providerId, 'p-sub');
  assert.equal(saved[0].roleUsage.mainByProvider[0].providerId, 'p-main');
  assert.equal('roleUsage' in saved[1], false, 'a main-only turn still carries no roleUsage');
  // Same rule, same reason, for the per-message model attribution: a runner with
  // no bound route has nothing to say, so no key appears and the plain history
  // shape (and every older message without the field) stays exactly as it was.
  assert.equal('modelAttribution' in saved[1], false, 'an unattributed turn keeps the plain history shape');
});

// A session can switch provider/model mid-conversation, so the producer is a
// per-message fact. Only these four display strings are ever written: the
// attempt identity (decisionId / routeAttemptId / …) belongs to the usage
// capability, not to a durable chat-history DTO.
async function persistAssistantWith(usageAttribution, message = { role: 'assistant', content: 'done' }) {
  const saved = [];
  const owned = makeOwned({ usageAttribution });
  const state = { _activeTurn: owned.turn, _activeRunner: owned.runner, _resultSaved: false };
  const runtime = createChatHostRuntime({
    appendMessage: (_id, entry) => { saved.push(entry); return true; },
    persistUsage: () => true,
    afterUsageCommit() {},
    getSessionState: () => state,
    consumeHandoff() {},
    emitTurnComplete() {},
    emitDispatchComplete() {},
    emitGatewayComplete() {},
    logSuppressed() {},
  });
  await runtime.persistFinalAssistantResult('session-1', state, owned.turn, owned.runner, message, { resultEvent: true });
  return { saved, owned, state };
}

test('the host stamps the producing model on the assistant message it persists', async () => {
  const { saved, owned, state } = await persistAssistantWith({
    cli: 'claude', providerId: 'zhipu', providerName: 'Zhipu', model: 'glm-4.6',
    protocol: 'anthropic-messages', roleKind: 'main',
  });
  assert.deepEqual(saved[0].modelAttribution, {
    cli: 'claude', providerId: 'zhipu', providerName: 'Zhipu', model: 'glm-4.6',
  });
  assert.deepEqual(Object.keys(saved[0].modelAttribution),
    ['cli', 'providerId', 'providerName', 'model'],
    'exactly the four display keys, in the frozen order');

  // The live `result` frame spreads the same helper on the same state/turn/runner
  // (turn-engine), so a streaming bubble and the reloaded history cannot drift.
  assert.deepEqual(modelAttributionField(state, owned.turn, owned.runner),
    { modelAttribution: saved[0].modelAttribution });
});

test('empty and _default_ attribution facts are dropped, and an empty set writes no field', async () => {
  // providerId `_default_` means "no route configured, the CLI's own login
  // answered" — it names no producer. The CLI-free model fallback says as little.
  const partial = await persistAssistantWith({
    cli: 'claude-exp', providerId: '_default_', providerName: '_default_', model: '_default_',
  });
  assert.deepEqual(partial.saved[0].modelAttribution, { cli: 'claude-exp' });

  // Nothing at all → the key is absent, not an empty object.
  const none = await persistAssistantWith(undefined);
  assert.equal('modelAttribution' in none.saved[0], false);
  assert.equal(modelAttributionFor(none.state, none.owned.turn, none.owned.runner), null);
  assert.deepEqual(modelAttributionField(none.state, none.owned.turn, none.owned.runner), {});

  // A user row has no producer: the stamp is assistant-only.
  const asUser = await persistAssistantWith({ cli: 'claude', providerId: 'zhipu', model: 'glm-4.6' },
    { role: 'user', content: 'hello' });
  assert.equal('modelAttribution' in asUser.saved[0], false, 'user messages are never attributed');
});

test('the live result frame carries the attribution the durable stamp writes', async () => {
  // The constructed result frame is native now; the engine only supplies the
  // same cs/turn/runner computation as a port, and the native frame spreads it.
  const source = fs.readFileSync(path.join(__dirname, '..', 'native', 'addon', 'src', 'host_bridge_ports', 'turn_engine.rs'), 'utf8');
  assert.match(source, /"modelAttribution"[\s\S]{0,140}c"modelAttributionField"/,
    'the frame port spreads the same cs/turn/runner computation the history stamp used');
  const nativeSource = fs.readFileSync(
    path.join(__dirname, '..', 'native', 'addon', 'src', 'chat_events.rs'), 'utf8');
  assert.match(nativeSource, /frame\.spread_from\(call\(ports\.get\(c"modelAttribution"\)/,
    'the native result frame consumes the attribution port');
});

// server.js takes these off `createChatHostRuntime()`'s return value, not off the
// module. A name that is exported but missing from the frozen object arrives as
// `undefined` at every call site — and the turn engine calls it unguarded while
// finalizing a `result` event, so the throw aborts finalization, leaves the
// session's provider attempt in `running`, and every later delivery fails
// preparation with "provider attempt is still running". Read the real
// destructuring site so the object and its consumer cannot drift again.
test('the runtime exposes every helper the server destructures from it', async () => {
  const serverSource = fs.readFileSync(path.join(__dirname, '..', 'server.js'), 'utf8');
  // `[^{}]*` (rather than a lazy `[\s\S]*?`) keeps the match anchored to the
  // destructuring block that actually feeds the factory instead of spanning from
  // some earlier `const {` in the file.
  const destructure = serverSource.match(/const\s*\{([^{}]*)\}\s*=\s*createChatHostRuntime\(/);
  assert.ok(destructure, 'server.js still destructures the host runtime');
  const names = destructure[1].split(',').map(name => name.trim()).filter(Boolean);
  assert.ok(names.includes('modelAttributionField'),
    'the turn engine call site depends on this exact name being destructured');

  const runtime = createChatHostRuntime({
    appendMessage: () => true,
    persistUsage: () => true,
    afterUsageCommit() {},
    getSessionState: () => null,
    consumeHandoff() {},
    emitTurnComplete() {},
    emitDispatchComplete() {},
    emitGatewayComplete() {},
    logSuppressed() {},
  });
  for (const name of names) {
    assert.equal(typeof runtime[name], 'function',
      `${name} is destructured by server.js and must exist on the host runtime`);
  }
});

// Two-phase final answer: the row can land after another turn replaced this
// one. The answer's tokens were still spent by the producing turn, so usage is
// committed under (turnId, runnerId) without reading or mutating the
// replacement's chat state.
test('usage of a persisted answer is committed by producing identity after replacement', () => {
  const owned = makeOwned();
  const next = makeOwned({ turnId: 'next', runnerId: 'next-runner' });
  owned.turn.resultDurable = true;
  owned.turn.resultRunnerId = owned.runner.runnerId;
  const replacement = {
    _activeTurn: next.turn, _activeRunner: next.runner, _resultSaved: 'replacement',
  };
  let writes = 0;
  const runtime = createChatHostRuntime({
    appendMessage: () => true,
    persistUsage: () => { writes++; return true; },
    afterUsageCommit() {},
    getSessionState: () => replacement,
    consumeHandoff() {},
    emitTurnComplete() {},
    emitDispatchComplete() {},
    emitGatewayComplete() {},
    logSuppressed() {},
  });
  assert.equal(runtime.recordDurableTurnUsage(
    'session-1', owned.runner, { input_tokens: 5 }, {}, owned.turn,
  ), true);
  assert.equal(writes, 1);
  assert.equal(replacement._resultSaved, 'replacement', 'the replacement keeps its own saved state');
  assert.equal(replacement.chatTurnCount, undefined, 'the replacement turn count is untouched');
  // The producing runner is the idempotency owner: a second commit never pays twice.
  assert.equal(runtime.recordDurableTurnUsage(
    'session-1', owned.runner, { input_tokens: 5 }, {}, owned.turn,
  ), true);
  assert.equal(writes, 1);
});

// End-to-end for the write-window replacement: the append lands on disk after
// another turn took the session, so the current-only durability stamp never
// runs. Rust hands the producing pair back, and the usage must still be
// committed exactly once without touching the replacement.
test('a write that lands after replacement still pays its usage by producing identity', async () => {
  const owned = makeOwned();
  const next = makeOwned({ turnId: 'next', runnerId: 'next-runner' });
  const state = { _activeTurn: owned.turn, _activeRunner: owned.runner, _resultSaved: false };
  let live = state;
  let writes = 0;
  const runtime = createChatHostRuntime({
    appendMessage: () => {
      live = { _activeTurn: next.turn, _activeRunner: next.runner, _resultSaved: 'replacement' };
      return true;
    },
    persistUsage: () => { writes++; return true; },
    afterUsageCommit() {},
    getSessionState: () => live,
    consumeHandoff() {},
    emitTurnComplete() {},
    emitDispatchComplete() {},
    emitGatewayComplete() {},
    logSuppressed() {},
  });
  let verdict = null;
  await runtime.persistFinalAssistantResult(
    'session-1', state, owned.turn, owned.runner,
    { role: 'assistant', content: 'done' }, { resultEvent: true }, value => { verdict = value; },
  );
  assert.deepEqual(verdict, { durable: false, persisted: true },
    'the row landed but the replacement owns the boundary');
  assert.equal(runtime.recordDurableTurnUsage(
    'session-1', owned.runner, { input_tokens: 4 }, {}, owned.turn,
  ), true, 'the producing turn still pays for the tokens it spent');
  assert.equal(writes, 1);
  assert.equal(runtime.recordDurableTurnUsage(
    'session-1', owned.runner, { input_tokens: 4 }, {}, owned.turn,
  ), true);
  assert.equal(writes, 1, 'the producing runner idempotency key never pays twice');
  assert.equal(live._resultSaved, 'replacement');
  assert.equal(live._activeTurn, next.turn);
});

// The Rust commit needs both facts: the row landed, and this turn still owns
// the result. A replacement during the write keeps the first and loses the
// second.
test('persist verdict reports a persisted row even when the turn lost ownership', async () => {
  const owned = makeOwned();
  const next = makeOwned({ turnId: 'next', runnerId: 'next-runner' });
  const state = { _activeTurn: owned.turn, _activeRunner: owned.runner, _resultSaved: false };
  let live = state;
  const runtime = createChatHostRuntime({
    appendMessage: () => {
      live = { _activeTurn: next.turn, _activeRunner: next.runner, _resultSaved: 'replacement' };
      return true;
    },
    persistUsage: () => true,
    afterUsageCommit() {},
    getSessionState: () => live,
    consumeHandoff() {},
    emitTurnComplete() {},
    emitDispatchComplete() {},
    emitGatewayComplete() {},
    logSuppressed() {},
  });
  let verdict = null;
  const durable = await runtime.persistFinalAssistantResult(
    'session-1', state, owned.turn, owned.runner,
    { role: 'assistant', content: 'done' }, { resultEvent: true }, value => { verdict = value; },
  );
  assert.equal(durable, false, 'the replacement owns the result boundary now');
  assert.deepEqual(verdict, { durable: false, persisted: true },
    'the write did land and its usage is still owed to this turn');
});

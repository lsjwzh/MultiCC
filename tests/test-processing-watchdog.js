'use strict';

const assert = require('node:assert/strict');
const test = require('node:test');
const { createProcessingWatchdog } = require('../src/native/binding').signalPorts.processingWatchdog;

test('the host watchdog probe counts EPERM as alive and ESRCH as dead', () => {
  const { hostPidProbe } = require('../src/native/binding').getNative();
  const errors = new Map([[2, 'EPERM'], [3, 'ESRCH'], [4, undefined]]);
  const hostProcess = {
    kill(pid, signal) {
      assert.equal(this, hostProcess);
      assert.equal(signal, 0);
      if (errors.has(pid)) throw Object.assign(new Error('probe failed'), { code: errors.get(pid) });
    },
  };
  const isAlive = hostPidProbe(hostProcess);
  assert.deepEqual([1, 2, 3, 4].map(isAlive), [true, true, false, false]);
});

test('watchdog and housekeeping environment preserve empty defaults and JS numeric values', () => {
  const { hostWatchdogEnv } = require('../src/native/binding').getNative();
  const options = hostWatchdogEnv({
    MULTICC_STALL_SILENT_MS: '',
    MULTICC_STALLED_CONFIRMATIONS: '0',
    MULTICC_STALLED_AUTO_CANCEL: '1',
    MULTICC_PROVIDER_LOG_INTERVAL_MS: 'invalid',
    MULTICC_LOG_KEEP_TAIL_BYTES: '0x100',
  }, 93);
  assert.deepEqual(options, {
    stalled: { stallSilentMs: 93, startingGraceMs: undefined, confirmations: 0, cooldownMs: undefined, autoCancel: true },
    providerLog: { intervalMs: NaN, minSilenceMs: undefined },
    housekeeping: { retainDays: undefined, keepTailBytes: 256 },
  });
});

test('the host failure reporter preserves counters and caps logged labels', () => {
  const { hostControlFailurePorts } = require('../src/native/binding').getNative();
  const calls = [];
  const report = hostControlFailurePorts({
    metrics: { inc: name => calls.push(name) },
    logger: { error: (event, fields) => calls.push([event, fields]) },
  });
  report.tunnel('x'.repeat(100), 'compensation_failed');
  report.hostWrite(undefined, null);
  report.voiceSettings('read', 'unavailable');
  assert.deepEqual(calls, [
    'multicc_host_control_failures_total',
    'multicc_host_control_compensation_failures_total',
    ['host_control_failure', { component: 'tunnel', stage: 'x'.repeat(80), category: 'compensation_failed' }],
    'multicc_host_control_failures_total',
    ['host_control_failure', { component: 'host_write', stage: 'unknown', category: 'operation_failed' }],
    'multicc_host_control_failures_total',
    ['host_control_failure', { component: 'voice_settings', stage: 'read', category: 'unavailable' }],
  ]);
});

function fixture(options = {}) {
  let at = options.at ?? 100_000;
  const record = {
    id: 's1',
    kind: 'chat',
    type: 'chat',
    taskState: {
      classifyState: 'P',
      classifyUpdatedAt: options.classifyUpdatedAt ?? 1,
    },
  };
  const calls = [];
  const child = options.child || null;
  const { hostWatchdogPorts } = require('../src/native/binding').getNative();
  const scheduler = {
    status: async () => options.scheduler || { state: 'running', active: { entryId: 'entry-1' } },
  };
  const port = hostWatchdogPorts({
    records: new Map([['s1', record]]),
    chatStream: { status: () => options.stream || null },
    preparation: { snapshot: () => options.preparation || { phase: 'idle' } },
    getOrchestrationRuntime: () => ({ sessionScheduler: scheduler }),
    getWork: () => ({
      async cancelActiveTurn(id, cancelOptions) {
        calls.push([id, cancelOptions]);
        return { ok: true };
      },
      settleRecoveredQuestion: options.settleRecoveredQuestion,
    }),
  });
  const watchdog = createProcessingWatchdog({
    ...port,
    getTaskState: value => value.taskState,
    getChatSession: () => options.chat === null ? null : { claudeProc: child, isStreaming: true },
    isPidAlive: pid => options.livePids?.includes(pid) || false,
    settleRecoveredQuestion: options.settleRecoveredQuestion ? port.settleRecoveredQuestion : undefined,
    now: () => at,
    startGraceMs: options.startGraceMs ?? 10_000,
    deadConfirmMs: options.deadConfirmMs ?? 5_000,
    logger: { warn() {} },
  });
  return {
    watchdog,
    calls,
    record,
    advance(ms) { at += ms; },
  };
}

test('processing watchdog observes the spawn grace period before probing', async () => {
  const h = fixture({ at: 5_000, classifyUpdatedAt: 1_000 });
  const result = await h.watchdog.sweep();
  assert.equal(result.results[0].reason, 'start_grace');
  assert.deepEqual(h.calls, []);
});

test('processing watchdog accepts a live child or busy persistent stream', async () => {
  const child = { pid: 42, exitCode: null, signalCode: null, killed: false };
  const processHost = fixture({ child, livePids: [42] });
  let result = await processHost.watchdog.sweep();
  assert.equal(result.results[0].reason, 'child_process');

  const streamHost = fixture({
    stream: { pid: 43, alive: true, busy: true },
    livePids: [43],
  });
  result = await streamHost.watchdog.sweep();
  assert.equal(result.results[0].reason, 'persistent_stream');
  assert.deepEqual(processHost.calls, []);
  assert.deepEqual(streamHost.calls, []);
});

test('processing watchdog confirms a dead P runner before forcing E cancellation', async () => {
  const h = fixture();
  let result = await h.watchdog.sweep();
  assert.equal(result.results[0].action, 'suspect');
  assert.deepEqual(h.calls, []);

  h.advance(5_001);
  result = await h.watchdog.sweep();
  assert.equal(result.results[0].action, 'cancelled');
  // `source` rides along so the cancel envelope classify persists can tell a dead
  // runner from a user pressing stop — same transition, different attribution.
  assert.deepEqual(h.calls, [[
    's1',
    { reason: 'process_watchdog', killReason: 'process_watchdog', source: 'process_watchdog' },
  ]]);
});

test('processing watchdog does not expect a process while scheduler awaits classify', async () => {
  const h = fixture({ scheduler: { state: 'assessing', active: { entryId: 'entry-1' } } });
  const result = await h.watchdog.sweep();
  assert.equal(result.results[0].reason, 'awaiting_classify');
  assert.deepEqual(h.calls, []);
});

test('processing watchdog settles a restart-orphaned P onto its pending question', async () => {
  // recover() parks the orphan frozen/classify_running; nothing else ever judges
  // it, so the card stayed 执行中 forever although a question was pending.
  const settled = [];
  const h = fixture({
    scheduler: { state: 'frozen', freezeReason: 'classify_running', active: { entryId: 'entry-1' } },
    settleRecoveredQuestion: async id => { settled.push(id); return { ok: true, requestId: 'usrq-1' }; },
  });
  assert.equal((await h.watchdog.sweep()).results[0].reason, 'no_live_runner');
  h.advance(5_000);
  const result = await h.watchdog.sweep();
  assert.equal(result.results[0].action, 'settled_waiting');
  assert.deepEqual(settled, ['s1']);
  assert.deepEqual(h.calls, []);
});

test('processing watchdog cancels a restart-orphaned P with no pending question', async () => {
  const h = fixture({
    scheduler: { state: 'frozen', freezeReason: 'classify_running', active: { entryId: 'entry-1' } },
    settleRecoveredQuestion: async () => ({ ok: false, code: 'no_pending_request' }),
  });
  await h.watchdog.sweep();
  h.advance(5_000);
  const result = await h.watchdog.sweep();
  assert.equal(result.results[0].action, 'cancelled');
  assert.equal(h.calls.length, 1);
});

test('processing watchdog still waits on a frozen turn that is not a recovery orphan', async () => {
  const h = fixture({ scheduler: { state: 'frozen', freezeReason: 'incomplete_requires_resume', active: { entryId: 'entry-1' } } });
  const result = await h.watchdog.sweep();
  assert.equal(result.results[0].reason, 'awaiting_classify');
});

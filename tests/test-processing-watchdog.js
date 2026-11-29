'use strict';

const assert = require('node:assert/strict');
const test = require('node:test');
const { createProcessingWatchdog } = require('../src/native/binding').signalPorts.processingWatchdog;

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
  const watchdog = createProcessingWatchdog({
    listRecords: () => new Map([['s1', record]]).entries(),
    getTaskState: value => value.taskState,
    getChatSession: () => options.chat === null ? null : { claudeProc: child, isStreaming: true },
    getStreamStatus: () => options.stream || null,
    getPreparation: () => options.preparation || { phase: 'idle' },
    getSchedulerStatus: async () => options.scheduler || {
      state: 'running',
      active: { entryId: 'entry-1' },
    },
    isPidAlive: pid => options.livePids?.includes(pid) || false,
    cancelTurn: async (id, cancelOptions) => {
      calls.push([id, cancelOptions]);
      return { ok: true };
    },
    settleRecoveredQuestion: options.settleRecoveredQuestion,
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

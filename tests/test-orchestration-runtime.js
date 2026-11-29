'use strict';

const assert = require('node:assert/strict');
const fs = require('fs');
const os = require('os');
const path = require('path');
const test = require('node:test');
const { createOrchestrationRuntime } = require('../src/orchestration/host');
const { DELIVERY_CLASS } = require('./helpers/legacy-delivery-classes');
const { deliveryClassForItem } = require('../src/native/binding');
const { deliveryClassForItem: legacyDeliveryClass } = require('./helpers/legacy-delivery-classes');

test('delivery classes match frozen legacy lookup, lazy reads and exceptions', () => {
  const inputs = [null, undefined, false, 0, 'x', {},
    ...['task.interrupted', 'wait.result', 'wait.callback', 'wait.resolved', 'detached.result',
      'dispatch.result', 'dispatch.request', 'session.work', 'unknown', 'constructor', '__proto__',
      undefined, null, 1, true, Symbol.for('delivery-test')].map(type => ({ payload: { type } })),
    { payload: { type: 'session.work', source: 'direct' } },
    { payload: { type: 'session.work', source: 'task-shell' } },
  ];
  for (const input of inputs) assert.equal(deliveryClassForItem(input), legacyDeliveryClass(input));

  for (const mode of ['known', 'unknown', 'changing', 'throws-type', 'throws-source', 'coerce', 'throws-coerce']) {
    const run = fn => {
      const reads = [];
      let count = 0;
      const item = { get payload() {
        reads.push('payload');
        return {
          get type() {
            reads.push('type'); count++;
            if (mode === 'throws-type') throw new Error('type failed');
            if (mode === 'known') return 'wait.result';
            if (mode === 'changing') return count === 1 ? 'unknown' : 'session.work';
            if (mode === 'coerce' || mode === 'throws-coerce') return { toString() {
              reads.push('coerce');
              if (mode === 'throws-coerce') throw new Error('coerce failed');
              return 'wait.result';
            } };
            return mode === 'unknown' ? 'unknown' : 'session.work';
          },
          get source() {
            reads.push('source');
            if (mode === 'throws-source') throw new Error('source failed');
            return 'direct';
          },
        };
      } };
      try { return { value: fn(item), reads }; }
      catch (error) { return { error: error.message, reads }; }
    };
    assert.deepEqual(run(deliveryClassForItem), run(legacyDeliveryClass), mode);
  }
  const key = '__multicc_delivery_accessor_test__';
  let receiver;
  Object.defineProperty(Object.prototype, key, { configurable: true, get() {
    const same = !receiver || receiver === this;
    receiver = this;
    return same ? 'inherited' : 'changed';
  } });
  try {
    for (const fn of [legacyDeliveryClass, deliveryClassForItem]) {
      receiver = null;
      assert.equal(fn({ payload: { type: key } }), 'inherited');
      assert.equal(fn({ payload: { type: key } }), 'inherited');
    }
  } finally { delete Object.prototype[key]; }
  Object.defineProperty(Object.prototype, key, { configurable: true, get() { throw new Error('inherited failed'); } });
  try {
    for (const fn of [legacyDeliveryClass, deliveryClassForItem]) {
      assert.throws(() => fn({ payload: { type: key } }), /inherited failed/);
    }
  } finally { delete Object.prototype[key]; }
});

function withTimeout(promise, ms, message) {
  let timer = null;
  const guard = new Promise((_, reject) => {
    timer = setTimeout(() => reject(new Error(message)), ms);
    if (timer && typeof timer.unref === 'function') timer.unref();
  });
  return Promise.race([promise, guard]).finally(() => { if (timer !== null) clearTimeout(timer); });
}

function fixture(t, overrides = {}) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-orchestration-runtime-'));
  const file = path.join(dir, 'orchestration.json');
  const databaseFile = overrides.storeOptions?.hooks?.beforeRename ? null : path.join(dir, 'orchestration.sqlite');
  const clock = overrides.clock || { value: 10_000 };
  const history = overrides.history || new Map();
  const injections = overrides.injections || [];
  let scheduled = null;
  let wakeup = null;
  const runChatTurn = overrides.runChatTurn || (async (sessionId, text, opts) => {
    injections.push({ sessionId, text, opts });
    const ids = history.get(sessionId) || new Set();
    ids.add(opts.deliveryId);
    history.set(sessionId, ids);
    return true;
  });
  const logs = overrides.logs || [];
  let input;
  const recovery = overrides.getSessionRecoveryState || (() => null);
  const runtime = createOrchestrationRuntime({
    file, databaseFile,
    now: () => clock.value,
    runChatTurn,
    log: message => logs.push(message),
    isBusy: overrides.isBusy || (() => false),
    ...(overrides.isDeliveryLocked ? { isDeliveryLocked: overrides.isDeliveryLocked } : {}),
    ...(overrides.runnerDeliveryProbe ? { runnerDeliveryProbe: overrides.runnerDeliveryProbe } : {}),
    ...(overrides.onSchedulerEvent ? { onSchedulerEvent: overrides.onSchedulerEvent } : {}),
    ...(overrides.deliveryWatchdogMs !== undefined
      ? { deliveryWatchdogMs: overrides.deliveryWatchdogMs } : {}),
    ...(overrides.deliveryTickGraceMs !== undefined
      ? { deliveryTickGraceMs: overrides.deliveryTickGraceMs } : {}),
    hasPersistedDelivery: async (sessionId, deliveryId) => (
      history.get(sessionId)?.has(deliveryId) || false
    ),
    probe: overrides.probe || (async () => ''),
    getSessionRecoveryState: recovery,
    ensureSessionWorkState: id => input?.pendingAsync(id),
    beforeFirstTick: overrides.beforeFirstTick,
    beforeDeliver: overrides.beforeDeliver,
    deliverOutbox: overrides.deliverOutbox,
    ...(overrides.notifyLostMessage ? { notifyLostMessage: overrides.notifyLostMessage } : {}),
    ...(overrides.busyReasons ? { busyReasons: overrides.busyReasons } : {}),
    ...(overrides.notifyStuckDelivery ? { notifyStuckDelivery: overrides.notifyStuckDelivery } : {}),
    ...(overrides.stuckDeliveryNoticeMs !== undefined
      ? { stuckDeliveryNoticeMs: overrides.stuckDeliveryNoticeMs } : {}),
    setIntervalFn(fn) {
      scheduled = fn;
      return { unref() {} };
    },
    clearIntervalFn() { scheduled = null; },
    setTimeoutFn(fn, ms) {
      if (ms !== 0) return setTimeout(fn, ms);
      wakeup = fn; return { unref() {} };
    },
    clearTimeoutFn(handle) {
      if (typeof handle?.hasRef === 'function') clearTimeout(handle);
      else wakeup = null;
    },
    outboxOptions: {
      leaseMs: 100,
      maxAttempts: 4,
      backoff: () => 0,
      ...(overrides.outboxOptions || {}),
    },
    waitOptions: overrides.waitOptions || {},
    storeOptions: overrides.storeOptions || {},
  });
  if (databaseFile) {
    input = require('../src/session-work').createProductionQuestionHost({
      getStore: () => runtime.store, getSession: id => ({ _currentTaskId: recovery(id)?.taskId || null }),
      getState: id => { const state = recovery(id) || {}; return { ...state, pendingUserInput: state.pendingUserInput || null }; },
      getRecord: id => ({ unattended: recovery(id)?.unattended || null }), setState: () => {}, now: () => clock.value,
    }).host;
  }
  t.after(async () => { try { await runtime.dispose(); } finally { fs.rmSync(dir, { recursive: true, force: true }); } });
  return { dir, file, databaseFile, clock, history, injections, logs, runtime, scheduled: () => scheduled, wakeup: () => wakeup };
}

test('准备阻塞时入队立即返回，其他会话和同键重试也不等待执行器', async t => {
  let release, entered;
  const gate = new Promise(resolve => { release = resolve; });
  const started = new Promise(resolve => { entered = resolve; });
  const h = fixture(t, { beforeDeliver: async () => { entered(); await gate; } });
  const spec = { sessionId: 'slow', text: '慢启动', idempotencyKey: 'once' };
  try {
    const admitted = await withTimeout(h.runtime.admitSessionWork(spec), 1000, '入队等待了准备工作');
    assert.equal(admitted.ok, true);
    assert.equal((await h.runtime.outbox.get(admitted.entry.id)).state, 'pending');
    assert.equal(typeof h.wakeup(), 'function');
    assert.equal(h.injections.length, 0);
    h.wakeup()(); await withTimeout(started, 1000, '入队后没有自动唤醒后台投递');
    const replay = await withTimeout(h.runtime.admitSessionWork(spec), 1000, '重试等待了执行器');
    assert.equal(replay.duplicate, true);
    assert.equal(replay.entry.id, admitted.entry.id);
    const other = await withTimeout(h.runtime.admitSessionWork({ sessionId: 'other', text: '另一条', idempotencyKey: 'other' }), 1000, '另一会话被全局执行队列卡住');
    assert.equal(other.ok, true);
    assert.equal(h.injections.length, 0);
    release(); await h.runtime.tick();
    assert.deepEqual(h.injections.map(item => item.sessionId), ['slow', 'other']);
  } finally { release(); await h.runtime.stop(); }
});

test('回执发出后尚未启动即关闭，重建运行时仍会投递一次', async t => {
  const h = fixture(t);
  const spec = { sessionId: 'restart', text: '重启后继续', idempotencyKey: 'durable-key' };
  const admitted = await h.runtime.admitSessionWork(spec);
  assert.equal(admitted.ok, true);
  await h.runtime.stop();
  assert.equal(h.wakeup(), null);
  assert.equal(h.injections.length, 0);
  const delivered = new Set();
  let count = 0;
  const rebuilt = createOrchestrationRuntime({ file: h.file, databaseFile: h.databaseFile,
    runChatTurn: (_sessionId, _text, opts) => { count++; delivered.add(opts.deliveryId); return true; },
    hasPersistedDelivery: async (_sessionId, id) => delivered.has(id),
    setIntervalFn: () => ({ unref() {} }), clearIntervalFn() {},
  });
  try {
    await rebuilt.start();
    assert.equal(count, 1);
    assert.equal((await rebuilt.outbox.get(admitted.entry.id)).state, 'delivered');
    const replay = await rebuilt.admitSessionWork(spec); await rebuilt.tick();
    assert.equal(replay.duplicate, true);
    assert.equal(count, 1);
  } finally { await rebuilt.dispose(); }
});

test('external results resume a native continuation while passive notices stay passive', () => {
  for (const type of ['wait.result', 'wait.callback', 'wait.resolved', 'detached.result']) {
    assert.equal(deliveryClassForItem({ payload: { type } }), DELIVERY_CLASS.CONTINUATION, type);
  }
  assert.equal(deliveryClassForItem({ payload: { type: 'task.interrupted' } }), DELIVERY_CLASS.NOTICE);
  assert.equal(deliveryClassForItem({ payload: { type: 'unknown.system.event' } }), DELIVERY_CLASS.NOTICE);
});

test('a resolved delay reaches the turn runner as a continuation and settles through turn classify', async t => {
  const history = new Map();
  const deliveries = [];
  const h = fixture(t, {
    history,
    deliverOutbox: async descriptor => {
      deliveries.push(descriptor);
      const ids = history.get(descriptor.sessionId) || new Set();
      ids.add(descriptor.opts.deliveryId);
      history.set(descriptor.sessionId, ids);
      return true;
    },
  });
  const wait = await h.runtime.register({
    session: 'worker', mode: 'delay', reason: 'verify deployment', delaySeconds: 1,
  });
  h.clock.value += 1_000;
  await h.runtime.tick();

  assert.equal(deliveries.length, 1);
  assert.equal(deliveries[0].opts.deliveryClass, DELIVERY_CLASS.CONTINUATION);
  assert.equal(deliveries[0].opts.originContinue, true);
  assert.match(deliveries[0].text, /verify deployment/);
  let queue = await h.runtime.sessionScheduler.status('worker');
  assert.equal(queue.state, 'running', 'the callback owns a real native turn');

  await h.runtime.sessionScheduler.turnEnded('worker');
  await h.runtime.sessionScheduler.complete('worker', { classifyState: 'D' });
  queue = await h.runtime.sessionScheduler.status('worker');
  assert.equal(queue.state, 'idle');
  assert.equal(queue.active, null);
  await h.runtime.stop();
});

test('plain dispatch carries no history intent so a rotated native session still admits', async t => {
  const injections = [];
  const { runtime } = fixture(t, {
    runChatTurn: async (sessionId, text, opts) => {
      injections.push({ sessionId, text, opts });
      return true;
    },
  });
  await runtime.admitDispatch({
    operationId: 'op-plain-1',
    ownerSessionId: 'commander',
    resultSessionId: 'commander',
    idempotencyKey: 'op-plain-1',
    spec: {
      targetId: 'slot-1', chatId: 'slot-1', message: 'translate the images',
      oneWay: true, taskId: 'task-2',
    },
  });
  await runtime.tick();
  assert.equal(injections.length, 1);
  // Regression (marketing-codex-chat-01 FIFO wedge): deliveryOptions used to
  // pin `isFirstTurn` = false for dispatches with no task identity.
  // After the codex rollout guard archives an oversized rollout (clearing
  // cliSessionId), a pinned resume makes normalizeTurnRequest throw
  // resume_without_native_session on EVERY retry — the item wedges until its
  // attempts run out. A delivered dispatch must look exactly like a message
  // typed into the input box: no history intent, engine decides.
  assert.equal('isFirstTurn' in injections[0].opts, false);
  assert.equal('resume' in injections[0].opts, false);
  assert.equal(injections[0].opts.taskId, 'task-2');
  assert.equal(injections[0].opts.taskRunId, undefined);
  await runtime.stop();
});

test('hibernation activity view allows static W but blocks queued durable work', async t => {
  const h = fixture(t);
  await h.runtime.admitSessionWork({
    sessionId: 'bound-1', text: 'question', idempotencyKey: 'question-1', options: {},
  });
  assert.equal(await h.runtime.hasSessionActivity('bound-1'), true);
  await h.runtime.tick();
  await h.runtime.sessionScheduler.freeze('bound-1', 'classify_waiting', { classifyState: 'W' });
  assert.equal(await h.runtime.hasSessionActivity('bound-1'), false);
  await h.runtime.admitSessionWork({
    sessionId: 'bound-1', text: 'queued', idempotencyKey: 'queued-1', options: {},
  });
  assert.equal(await h.runtime.hasSessionActivity('bound-1'), true);
  await h.runtime.stop();
});

test('delivery guard settles once with durable truth and also releases on rejection', async t => {
  const outcomes = [];
  const accepted = fixture(t, {
    beforeDeliver: async () => ({ complete: async outcome => outcomes.push(outcome) }),
  });
  await accepted.runtime.admitSessionWork({
    sessionId: 'bound-ok', text: 'go', idempotencyKey: 'guard-ok', options: {},
  });
  await accepted.runtime.tick();
  assert.deepEqual(outcomes, [{ accepted: true, durable: true }]);
  await accepted.runtime.stop();

  const rejected = fixture(t, {
    beforeDeliver: async () => ({ complete: async outcome => outcomes.push(outcome) }),
    runChatTurn: async () => false,
  });
  await rejected.runtime.admitSessionWork({
    sessionId: 'bound-fail', text: 'go', idempotencyKey: 'guard-fail', options: {},
  });
  await rejected.runtime.tick();
  assert.deepEqual(outcomes.at(-1), { accepted: false, durable: false });
  assert.equal((await rejected.runtime.stats()).pendingDeliveries, 1,
    'a rejected delivery remains durable and retryable');
  await rejected.runtime.stop();
});

test('delivery preparation failure runs no chat turn and preserves the outbox retry', async t => {
  let turns = 0;
  const h = fixture(t, {
    beforeDeliver: async () => { throw Object.assign(new Error('thaw refused'), { code: 'thaw_failed' }); },
    runChatTurn: async () => { turns += 1; return true; },
  });
  await h.runtime.admitSessionWork({
    sessionId: 'bound-cold', text: 'due callback', idempotencyKey: 'cold-retry', options: {},
  });
  await h.runtime.tick();
  assert.equal(turns, 0);
  assert.equal((await h.runtime.stats()).pendingDeliveries, 1);
  await h.runtime.stop();
});

test('a non-backpressure workspace failure cannot cycle in FIFO forever', async t => {
  const h = fixture(t, {
    outboxOptions: { maxAttempts: 2, backoff: () => 0 },
    beforeDeliver: async () => {
      throw Object.assign(new Error('workspace directory missing'), {
        code: 'workspace_directory_missing',
        backpressure: false,
      });
    },
  });
  const admitted = await h.runtime.admitSessionWork({
    sessionId: 'broken-workspace',
    text: 'must not loop',
    idempotencyKey: 'bounded-workspace-failure',
    options: {},
  });
  assert.equal((await h.runtime.outbox.get(admitted.entry.id)).state, 'pending');
  await h.runtime.tick();
  await h.runtime.tick();
  assert.equal((await h.runtime.outbox.get(admitted.entry.id)).state, 'dead-letter');
  assert.equal((await h.runtime.stats()).pendingDeliveries, 0);
  assert.equal((await h.runtime.sessionScheduler.status('broken-workspace')).queued.length, 0);
  await h.runtime.stop();
});

test('a message the human typed is announced when it dead-letters; machine work is not', async t => {
  const lost = [];
  const h = fixture(t, {
    outboxOptions: { maxAttempts: 1, backoff: () => 0 },
    notifyLostMessage: notice => { lost.push(notice); },
    beforeDeliver: async descriptor => {
      throw descriptor.sessionId === 'typed'
        ? Object.assign(new Error('该目录体积过大（超过 2GB），不适合作为 session 目录'), {
          code: 'workspace_repository_not_ready',
          reason: 'unsuitable: 该目录体积过大（超过 2GB）',
          retryable: false,
          backpressure: false,
        })
        : Object.assign(new Error('machine work failed'), {
          code: 'workspace_materialization_unverified', backpressure: false,
        });
    },
  });
  const typed = await h.runtime.admitSessionWork({
    sessionId: 'typed', text: 'hi', idempotencyKey: 'typed-1',
  });
  const machine = await h.runtime.admitSessionWork({
    sessionId: 'typed', text: 'machine work', source: 'operation', idempotencyKey: 'machine-1',
  });
  await h.runtime.tick();
  await h.runtime.tick();
  assert.equal((await h.runtime.outbox.get(typed.entry.id)).state, 'dead-letter');
  assert.equal((await h.runtime.outbox.get(machine.entry.id)).state, 'dead-letter');
  assert.equal(lost.length, 1, 'only the human message is worth a notice');
  assert.equal(lost[0].sessionId, 'typed');
  assert.equal(lost[0].error.code, 'workspace_repository_not_ready');
  assert.ok(h.logs.some(message => /dead-lettered: workspace_repository_not_ready/.test(message)));
  await h.runtime.stop();
});

test('a typed message held behind a busy workspace is announced once per wedge', async t => {
  // The report's shape, one step before the dead letter: `{"reason":"session_busy",
  // "reasons":["workspace_occupied"]}` — no `run_active` — repeated for thirteen
  // messages with nothing on screen.
  const stuck = [];
  let busy = true;
  const h = fixture(t, {
    isBusy: () => busy,
    busyReasons: () => ['workspace_occupied'],
    stuckDeliveryNoticeMs: 60_000,
    notifyStuckDelivery: notice => { stuck.push(notice); },
  });
  const typed = await h.runtime.admitSessionWork({
    sessionId: 'held', text: 'hi', idempotencyKey: 'held-1',
  });
  await h.runtime.tick();
  assert.equal(stuck.length, 0, 'a few seconds of waiting is not a wedge');
  h.clock.value += 61_000;
  await h.runtime.tick();
  assert.equal(stuck.length, 1, 'a minute with nothing running has to be said out loud');
  assert.equal(stuck[0].sessionId, 'held');
  assert.deepEqual(stuck[0].reasons, ['workspace_occupied']);
  assert.ok(stuck[0].waitedMs >= 60_000, 'and it says how long');
  await h.runtime.tick();
  assert.equal(stuck.length, 1, 'said once, not on every tick');
  assert.equal((await h.runtime.outbox.get(typed.entry.id)).state, 'pending',
    'a held message is not a lost one: it stays queued');

  // The hold clears and the message is really delivered, then the session is
  // closed out — that pass through both holds is what forgets the wedge. (A
  // fake pass via isDeliveryLocked no longer works, and must not: a locked
  // skip is itself a wedge now, so it keeps the state alive on purpose. And
  // the new busy must be raised *before* the second admit: admission itself
  // delivers when it can, so a message admitted while free never queues.)
  busy = false;
  await h.runtime.tick();
  assert.equal((await h.runtime.outbox.get(typed.entry.id)).state, 'delivered');
  assert.equal((await h.runtime.sessionScheduler.complete('held')).ok, true);
  busy = true;
  const second = await h.runtime.admitSessionWork({
    sessionId: 'held', text: 'again', idempotencyKey: 'held-2',
  });
  assert.equal((await h.runtime.outbox.get(second.entry.id)).state, 'pending',
    'admitted behind a busy workspace, so it queues instead of running');
  await h.runtime.tick();
  h.clock.value += 61_000;
  await h.runtime.tick();
  assert.equal(stuck.length, 2, 'the second wedge is not the first one');
  assert.equal(stuck[1].sessionId, 'held');
  assert.notEqual(second.entry.id, typed.entry.id);
  await h.runtime.stop();
});

test('a running turn is never reported as a wedge', async t => {
  const stuck = [];
  const h = fixture(t, {
    isBusy: () => true,
    busyReasons: () => ['workspace_occupied', 'run_active'],
    stuckDeliveryNoticeMs: 0,
    notifyStuckDelivery: notice => { stuck.push(notice); },
  });
  await h.runtime.admitSessionWork({ sessionId: 'running', text: 'hi', idempotencyKey: 'run-1' });
  await h.runtime.tick();
  await h.runtime.tick();
  assert.deepEqual(stuck, [], 'a turn in flight explains the wait by itself');
  await h.runtime.stop();
});

test('a typed message behind an unsettled previous delivery is announced as a locked wedge', async t => {
  // The other silent skip shape: no workspace is held, no turn is running,
  // but the session's previous delivery never settled so nothing new may
  // start. Same 60s clock, same single notice — and the notice has to name
  // the real reason instead of claiming a busy workspace.
  const stuck = [];
  const h = fixture(t, {
    isBusy: () => false,
    isDeliveryLocked: () => true,
    busyReasons: () => [],
    stuckDeliveryNoticeMs: 0,
    notifyStuckDelivery: notice => { stuck.push(notice); },
  });
  await h.runtime.admitSessionWork({ sessionId: 'locked', text: 'hi', idempotencyKey: 'lock-1' });
  await h.runtime.tick();
  await h.runtime.tick();
  assert.equal(stuck.length, 1, 'an unsettled delivery is as stuck as a held workspace');
  assert.equal(stuck[0].reason, 'delivery_locked');
  assert.deepEqual(stuck[0].reasons, []);
  await h.runtime.stop();
});

test('a locked session whose turn is still running stays quiet', async t => {
  // Locked *because* a delivery is in flight and its turn is alive: the user
  // can watch that turn, so the wait explains itself.
  const stuck = [];
  const h = fixture(t, {
    isBusy: () => false,
    isDeliveryLocked: () => true,
    busyReasons: () => ['run_active'],
    stuckDeliveryNoticeMs: 0,
    notifyStuckDelivery: notice => { stuck.push(notice); },
  });
  await h.runtime.admitSessionWork({ sessionId: 'locked-run', text: 'hi', idempotencyKey: 'lock-2' });
  await h.runtime.tick();
  await h.runtime.tick();
  assert.deepEqual(stuck, [], 'a live turn behind the lock explains the wait');
  await h.runtime.stop();
});

test('machine work held behind a busy workspace stays quiet', async t => {
  const stuck = [];
  const h = fixture(t, {
    isBusy: () => true,
    busyReasons: () => ['workspace_occupied'],
    stuckDeliveryNoticeMs: 0,
    notifyStuckDelivery: notice => { stuck.push(notice); },
  });
  await h.runtime.admitSessionWork({
    sessionId: 'machine', text: 'dispatch', source: 'operation', idempotencyKey: 'op-1',
  });
  await h.runtime.tick();
  await h.runtime.tick();
  assert.deepEqual(stuck, [], 'only a human is waiting on a human message');
  await h.runtime.stop();
});

test('a stuck-delivery notice that throws cannot fail the tick', async t => {
  const h = fixture(t, {
    isBusy: () => true,
    busyReasons: () => ['workspace_occupied'],
    stuckDeliveryNoticeMs: 0,
    notifyStuckDelivery: () => { throw new Error('notice transport down'); },
  });
  await h.runtime.admitSessionWork({ sessionId: 'held', text: 'hi', idempotencyKey: 'held-3' });
  await h.runtime.tick();
  assert.ok(h.logs.some(message => /stuck-delivery notice failed/.test(message)));
  await h.runtime.stop();
});

test('a lost-message notice that throws cannot fail the delivery settle', async t => {
  const h = fixture(t, {
    outboxOptions: { maxAttempts: 1, backoff: () => 0 },
    notifyLostMessage: () => { throw new Error('notice transport down'); },
    beforeDeliver: async () => {
      throw Object.assign(new Error('workspace directory missing'), {
        code: 'workspace_directory_missing', backpressure: false,
      });
    },
  });
  const admitted = await h.runtime.admitSessionWork({
    sessionId: 'quiet', text: 'must still settle', idempotencyKey: 'quiet-1',
  });
  await h.runtime.tick();
  assert.equal((await h.runtime.outbox.get(admitted.entry.id)).state, 'dead-letter');
  assert.ok(h.logs.some(message => /lost-message notice failed: notice transport down/.test(message)));
  await h.runtime.stop();
});

test('startup awaits lease reconciliation after scheduler recovery and before first delivery', async t => {
  const order = [];
  const { runtime } = fixture(t, {
    beforeFirstTick: async ({ sessionScheduler }) => {
      assert.ok(sessionScheduler);
      order.push('lease-reconcile:start');
      await Promise.resolve();
      order.push('lease-reconcile:done');
    },
    runChatTurn: async () => { order.push('delivery'); return true; },
  });
  const wait = await runtime.register({ session: 'slot-1', mode: 'callback' });
  await runtime.resolveCallback(wait.id, wait.token, 'ready');

  await runtime.start();
  assert.deepEqual(order, ['lease-reconcile:start', 'lease-reconcile:done', 'delivery']);
  await runtime.stop();
});

test('a background callback inherits the retained task lineage of the resumed session', async t => {
  const { runtime, injections } = fixture(t);
  await runtime.admitSessionWork({
    sessionId: 'slot-1',
    text: 'start',
    idempotencyKey: 'task-1-start',
    options: { taskId: 'task-1' },
  });
  await runtime.tick();
  await runtime.sessionScheduler.turnEnded('slot-1');
  await runtime.sessionScheduler.complete('slot-1', {
    expectedTaskId: 'task-1', classifyState: 'B',
  });
  const wait = await runtime.register({
    id: 'task-1-wait',
    session: 'slot-1',
    mode: 'callback',
    taskId: 'task-1',
  });
  await runtime.resolveCallback(wait.id, wait.token, 'background done');
  await runtime.tick();
  assert.equal(injections.length, 2);
  assert.equal(injections[1].opts.taskId, 'task-1');
  assert.equal(injections[1].opts.isFirstTurn, undefined);
  await runtime.stop();
});

test('callback resolution is durable, private and payload-idempotent', async t => {
  const { databaseFile, runtime, injections } = fixture(t);
  await runtime.start();
  const registered = await runtime.register({ session: 'A', mode: 'callback' });
  assert.equal(registered.status, 'pending');
  assert.equal(runtime.hasPending('A'), true);
  assert.equal(fs.readFileSync(databaseFile).includes(Buffer.from(registered.token)), false);
  assert.equal(fs.statSync(databaseFile).mode & 0o777, 0o600);

  const first = await runtime.resolveCallback(registered.id, registered.token, { b: 2, a: 1 });
  const duplicate = await runtime.resolveCallback(registered.id, registered.token, { a: 1, b: 2 });
  const conflict = await runtime.resolveCallback(registered.id, registered.token, { a: 9, b: 2 });
  assert.equal(first.ok, true);
  assert.equal(first.idempotent, false);
  assert.equal(first.status, 'resolved');
  assert.equal(duplicate.ok, true);
  assert.equal(duplicate.idempotent, true);
  assert.equal(conflict.code, 'payload_conflict');
  assert.equal(conflict.statusCode, 409);
  assert.equal(runtime.hasPending('A'), false);

  await runtime.tick();
  assert.equal(injections.length, 1);
  assert.equal(injections[0].opts.deliveryId, `wait:${registered.id}`);
  assert.equal(injections[0].opts.clientMsgId, `wait:${registered.id}`);
  assert.match(injections[0].text, /^\[等待的数据已返回\]\n/);
  assert.equal((await runtime.outbox.get(`wait:${registered.id}`)).state, 'delivered');
  await runtime.stop();
});

test('runtime wires canonical pending input into option and free-text answer admission', async t => {
  for (const [suffix, text] of [
    ['option', '生产环境'],
    ['free-text', '请改成下周一发布'],
  ]) {
    const requestId = `usrq-${suffix}`;
    const taskId = `task-${suffix}`;
    const { runtime, injections } = fixture(t, {
      getSessionRecoveryState: () => ({
        // Deliberately stale scheduler/classify projection: the unresolved
        // request is the correlation proof that must keep the answer viable.
        classifyState: 'D',
        pendingUserInput: { requestId, taskId, resolved: false },
      }),
    });
    const admitted = await runtime.sessionScheduler.admit({
      sessionId: `session-${suffix}`,
      text,
      workKind: 'answer',
      requestId,
      idempotencyKey: `answer-${suffix}`,
    });
    assert.equal(admitted.ok, true, suffix);
    await runtime.tick();
    assert.equal(injections.length, 1, suffix);
    assert.equal(injections[0].text, text, suffix);
    assert.equal(injections[0].opts.userInputRequestId, requestId, suffix);
    assert.equal(injections[0].opts.taskId, taskId, suffix);
    await runtime.stop();
  }
});

test('reconstruction closes resolve-to-inject crash and inject-to-ack crash windows', async t => {
  const sharedHistory = new Map();
  const clock = { value: 20_000 };
  const first = fixture(t, { clock, history: sharedHistory });
  const registered = await first.runtime.register({ session: 'A', mode: 'callback' });
  await first.runtime.resolveCallback(registered.id, registered.token, 'ready');

  // Simulate a process dying after runChatTurn durably wrote the user message,
  // but before the worker acknowledged its claim.
  const [lostClaim] = await first.runtime.outbox.claim({
    workerId: 'crashed-process',
    selectSessionItem: first.runtime.sessionScheduler.selectSessionItem,
  });
  assert.equal(lostClaim.id, `wait:${registered.id}`);
  assert.equal((await first.runtime.sessionScheduler.claim(lostClaim)).ok, true);
  sharedHistory.set('A', new Set([lostClaim.id]));

  clock.value += 101;
  const replayedInjections = [];
  const rebuilt = createOrchestrationRuntime({
    file: first.file, databaseFile: first.databaseFile,
    now: () => clock.value,
    runChatTurn: async (...args) => { replayedInjections.push(args); return true; },
    hasPersistedDelivery: async (sessionId, deliveryId) => sharedHistory.get(sessionId)?.has(deliveryId) || false,
    getSessionRecoveryState: () => ({ classifyState: 'D', endedAt: 20_050 }),
    setIntervalFn: () => ({ unref() {} }),
    clearIntervalFn: () => {},
    outboxOptions: { leaseMs: 100, maxAttempts: 4, backoff: () => 0 },
  });
  await rebuilt.start();
  assert.equal(replayedInjections.length, 0, 'persisted delivery is not injected twice');
  assert.equal((await rebuilt.outbox.get(lostClaim.id)).state, 'delivered');
  assert.equal(rebuilt.hasPending('A'), false);
  assert.equal((await rebuilt.sessionScheduler.status('A')).state, 'idle');
  await rebuilt.dispose();
});

test('dispatch delivery carries canonical task metadata into runChatTurn', async t => {
  const { runtime, injections } = fixture(t);
  await runtime.admitDispatch({
    ownerSessionId: 'commander',
    resultSessionId: 'commander',
    idempotencyKey: 'task-delivery-1',
    spec: {
      targetId: 'worker',
      chatId: 'worker',
      message: '【任务：新任务】\n执行正文',
      oneWay: true,
      taskId: 'tsk-delivery',
      taskStart: true,
      taskSource: 'commander',
      taskText: '执行正文',
    },
  });
  await runtime.tick();
  assert.equal(injections.length, 1);
  assert.deepEqual(
    {
      taskId: injections[0].opts.taskId,
      taskStart: injections[0].opts.taskStart,
      taskSource: injections[0].opts.taskSource,
      taskText: injections[0].opts.taskText,
    },
    {
      taskId: 'tsk-delivery',
      taskStart: true,
      taskSource: 'commander',
      taskText: '执行正文',
    },
  );
  await runtime.stop();
});

test('an immediate replacement turn retains the dispatch operation and task lineage', async t => {
  const { runtime, injections } = fixture(t);
  const dispatch = await runtime.admitDispatch({
    ownerSessionId: 'commander',
    resultSessionId: 'commander',
    idempotencyKey: 'replace-live-dispatch',
    spec: {
      targetId: 'worker',
      chatId: 'worker',
      message: 'original dispatch',
      resultMode: 'sync',
      taskId: 'task-live',
      taskStart: true,
      taskSource: 'commander',
      taskText: 'original dispatch',
    },
  });
  await runtime.tick();
  assert.equal(injections[0].opts.originDispatchId, dispatch.id);

  const replacement = await runtime.sessionScheduler.admit({
    sessionId: 'worker',
    text: '立即继续',
    idempotencyKey: 'immediate-replacement',
  });
  const inserted = await runtime.sessionScheduler.insertQueued(
    'worker',
    replacement.entry.id,
  );
  assert.equal(inserted.inserted.inheritedLineage, true);
  await runtime.sessionScheduler.complete('worker', { classifyState: 'E' });
  await runtime.tick();

  assert.equal(injections.length, 2);
  assert.equal(injections[1].opts.taskId, 'task-live');
  assert.equal(injections[1].opts.originDispatchId, dispatch.id);
  assert.equal(injections[1].opts.originContinue, true);
  assert.equal(injections[1].opts.schedulerWorkKind, 'continuation');
  assert.equal((await runtime.operations.get(dispatch.id)).status, 'running');
  await runtime.stop();
});

test('legacy continuation lineage recovers only from one unique live dispatch task match', async t => {
  const unique = fixture(t);
  const dispatch = await unique.runtime.admitDispatch({
    ownerSessionId: 'commander',
    resultSessionId: 'commander',
    idempotencyKey: 'unique-live-dispatch',
    spec: {
      targetId: 'worker', chatId: 'worker', message: 'work',
      resultMode: 'sync', taskId: 'task-unique', taskStart: true,
      taskSource: 'commander', taskText: 'work',
    },
  });
  await unique.runtime.tick();
  await unique.runtime.sessionScheduler.complete('worker', { classifyState: 'D' });
  await unique.runtime.admitSessionWork({
    sessionId: 'worker',
    text: 'legacy continuation',
    workKind: 'continuation',
    options: { taskId: 'task-unique' },
    idempotencyKey: 'legacy-continuation',
  });
  await unique.runtime.tick();
  assert.equal(unique.injections.length, 2);
  assert.equal(unique.injections[1].opts.originDispatchId, dispatch.id);
  assert.match(unique.logs.join('\n'), /dispatch_lineage_recovered/);
  await unique.runtime.stop();

  const ambiguous = fixture(t);
  const first = await ambiguous.runtime.admitDispatch({
    ownerSessionId: 'one', resultSessionId: 'one', idempotencyKey: 'ambiguous-one',
    spec: {
      targetId: 'worker', chatId: 'worker', message: 'one',
      resultMode: 'sync', taskId: 'task-shared', taskStart: true,
      taskSource: 'commander', taskText: 'one',
    },
  });
  await ambiguous.runtime.tick();
  const second = await ambiguous.runtime.admitDispatch({
    ownerSessionId: 'two', resultSessionId: 'two', idempotencyKey: 'ambiguous-two',
    spec: {
      targetId: 'worker', chatId: 'worker', message: 'two',
      resultMode: 'sync', taskId: 'task-shared', taskStart: true,
      taskSource: 'commander', taskText: 'two',
    },
  });
  await ambiguous.runtime.operations.markRunning(second.id);
  await ambiguous.runtime.sessionScheduler.complete('worker', { classifyState: 'D' });
  await ambiguous.runtime.admitSessionWork({
    sessionId: 'worker',
    text: 'ambiguous continuation',
    workKind: 'continuation',
    options: { taskId: 'task-shared' },
    idempotencyKey: 'ambiguous-continuation',
  });
  await ambiguous.runtime.tick();
  const delivered = ambiguous.injections.find(entry => entry.text === 'ambiguous continuation');
  assert.ok(delivered);
  assert.equal(delivered.opts.originDispatchId, undefined);
  assert.match(ambiguous.logs.join('\n'), /dispatch_lineage_ambiguous/);
  assert.equal((await ambiguous.runtime.operations.get(first.id)).status, 'running');
  assert.equal((await ambiguous.runtime.operations.get(second.id)).status, 'running');
  await ambiguous.runtime.stop();
});

test('interruptDispatch settles a live operation once and preserves an existing terminal result', async t => {
  const { runtime } = fixture(t);
  const dispatch = await runtime.admitDispatch({
    ownerSessionId: 'commander', resultSessionId: 'commander',
    idempotencyKey: 'interrupt-live',
    spec: {
      targetId: 'worker', chatId: 'worker', message: 'work',
      resultMode: 'sync', taskId: 'task-interrupt', taskStart: true,
      taskSource: 'commander', taskText: 'work',
    },
  });
  await runtime.operations.markRunning(dispatch.id);
  const first = await runtime.interruptDispatch(dispatch.id, { reason: 'manual stop' });
  const repeat = await runtime.interruptDispatch(dispatch.id, { reason: 'different retry text' });
  assert.equal(first.ok, true);
  assert.equal(first.operation.status, 'interrupted');
  assert.equal(repeat.ok, true);
  assert.equal(repeat.idempotent, true);
  assert.equal(repeat.status, 'interrupted');
  assert.equal((await runtime.operations.get(dispatch.id)).result.error, 'manual stop');
  await runtime.stop();
});

test('a queue notice that fails cannot falsify a durable dispatch admission', async t => {
  // Two writes make one admitted dispatch: the operation and its outbox request
  // land first, then the scheduler's queue notice records the wake-up. Only the
  // second one is failed here. noteQueued is a notice, not the commitment — so
  // reporting "not admitted" because it failed would be a false negative, and a
  // voice caller acting on it would submit work that is already committed twice.
  let queueNoticeArmed = true;
  const { runtime, injections } = fixture(t, {
    storeOptions: {
      hooks: {
        beforeRename: ({ state }) => {
          // The admission's own write carries no session schedule; the queue
          // notice's write is the one that creates it.
          if (!queueNoticeArmed || !Object.keys(state.sessionSchedules || {}).length) return;
          queueNoticeArmed = false;
          throw new Error('scheduler unavailable');
        },
      },
    },
  });
  const admitted = await runtime.admitDispatch({
    ownerSessionId: 'commander',
    resultSessionId: 'commander',
    idempotencyKey: 'task-wakeup-1',
    spec: { targetId: 'worker', chatId: 'worker', message: '执行正文', oneWay: true },
  });

  assert.equal(typeof admitted.id, 'string', 'the admission still has its operation id');
  assert.equal(admitted.status, 'admitted');
  assert.equal(admitted.wakeupError, 'scheduler unavailable', 'the lost wake-up is reported alongside it');

  // And it really is durable: the next scheduler pass delivers it, exactly once.
  await runtime.tick();
  assert.equal(injections.length, 1);
  assert.equal(injections[0].sessionId, 'worker');
  await runtime.tick();
  assert.equal(injections.length, 1, 'a deferred wake-up does not duplicate the delivery');
  await runtime.stop();
});

test('busy and rejected delivery defer transport without changing the classify gate', async t => {
  let busy = true;
  let accept = false;
  const calls = [];
  const history = new Map();
  const { runtime } = fixture(t, {
    history,
    isBusy: () => busy,
    runChatTurn: async (sessionId, text, opts) => {
      calls.push({ sessionId, text, opts });
      if (!accept) return false;
      history.set(sessionId, new Set([opts.deliveryId]));
      return true;
    },
  });
  const registered = await runtime.register({ session: 'A', mode: 'callback' });
  await runtime.resolveCallback(registered.id, registered.token, 'result');

  await runtime.tick();
  assert.equal(calls.length, 0);
  assert.equal((await runtime.outbox.get(`wait:${registered.id}`)).state, 'pending');
  assert.equal((await runtime.outbox.get(`wait:${registered.id}`)).attempts, 0,
    'expected busy contention must not consume the durable retry budget');

  busy = false;
  await runtime.tick();
  assert.equal(calls.length, 1);
  assert.equal((await runtime.outbox.get(`wait:${registered.id}`)).state, 'pending');
  const afterReject = await runtime.sessionScheduler.status('A');
  assert.equal(afterReject.state, 'idle');
  assert.equal(afterReject.active, null);

  accept = true;
  await runtime.tick();
  assert.equal(calls.length, 2);
  assert.match(calls[1].text, /^\[等待的数据已返回\]/);
  assert.equal((await runtime.outbox.get(`wait:${registered.id}`)).state, 'delivered');
});

test('自动切线等待保留同一投递且不耗失败次数，目标就绪后仅执行一次', async t => {
  let ready = false, starts = 0;
  const history = new Map();
  const h = fixture(t, {
    history,
    outboxOptions: { maxAttempts: 2, backoff: () => 0 },
    runChatTurn: async (sessionId, text, opts) => {
      if (!ready) throw Object.assign(new Error('turn_configuration_pending'), {
        code: 'turn_configuration_pending', backpressure: true,
      });
      starts++;
      history.set(sessionId, new Set([opts.deliveryId]));
      return true;
    },
  });
  try {
    const admitted = await h.runtime.admitSessionWork({
      sessionId: 'switching', text: '继续执行', source: 'auto_provider_handoff',
      idempotencyKey: 'reserved-lane', options: { originContinue: true },
    });
    assert.equal(admitted.ok, true);
    for (let attempt = 0; attempt < 4; attempt++) {
      await h.runtime.tick();
      const pending = await h.runtime.outbox.get(admitted.entry.id);
      assert.equal(pending.state, 'pending');
      assert.equal(pending.attempts, 0, '切换准备不消耗上游失败重试次数');
      assert.equal((await h.runtime.sessionScheduler.status('switching')).active, null);
      h.clock.value += 1001;
    }
    assert.equal(starts, 0);
    ready = true;
    await h.runtime.tick();
    assert.equal((await h.runtime.outbox.get(admitted.entry.id)).state, 'delivered');
    assert.equal(starts, 1);
    await h.runtime.tick();
    assert.equal(starts, 1);
  } finally {
    await h.runtime.stop();
  }
});

test('a user shell continuation supersedes the old question; automatic continuations preserve it', async t => {
  const { createUserInputSignalHost } = require('./helpers/legacy-user-input-signal');
  for (const source of ['task-shell', 'continuation']) {
    let state = { pendingUserInput: { requestId: 'q1', turnId: 'old-turn', taskId: 'task-1', resolved: false } };
    const settlements = [];
    const userInput = createUserInputSignalHost({ getSession: () => ({}), getState: () => state,
      setState: (_, patch) => { state = { ...state, ...patch }; },
      onResolved: (...args) => settlements.push(args) });
    const { runtime, injections } = fixture(t, {
      runChatTurn: async (sid, text, opts) => {
        injections.push({ opts });
        userInput.beginTurn(sid, { originContinue: opts.originContinue && !opts.directUserInput, turnId: 'new-turn' });
        return true;
      },
    });
    await runtime.admitSessionWork({ sessionId: 'worker', text: 'new instruction', source,
      options: { originContinue: true, ...(source === 'task-shell' ? { taskShellReceiptId: 'receipt-1' } : {}) },
      idempotencyKey: 'new-message' });
    await runtime.tick();
    assert.equal(injections.length, 1);
    assert.equal(injections[0].opts.originContinue, true, 'native continuation keeps its task lineage');
    assert.equal(injections[0].opts.directUserInput, source === 'task-shell');
    assert.equal(settlements.length, source === 'task-shell' ? 1 : 0);
    assert.equal(userInput.pending('worker') === null, source === 'task-shell');
    if (source === 'task-shell') assert.equal(userInput.lastResolved('worker').superseded, true);
    await runtime.stop();
  }
});

test('direct messages and dispatch requests share one success-gated FIFO', async t => {
  const { runtime, injections } = fixture(t);
  const first = await runtime.admitSessionWork({
    sessionId: 'worker',
    text: 'direct one',
    options: { clientMsgId: 'browser-direct-1' },
    idempotencyKey: 'direct-1',
  });
  assert.equal(first.ok, true);
  await runtime.tick();
  assert.deepEqual(injections.map(entry => entry.text), ['direct one']);
  assert.equal(injections[0].opts.clientMsgId, 'browser-direct-1',
    'the committed message must reconcile the browser optimistic bubble');
  assert.equal(injections[0].opts.directUserInput, true,
    'typed input must remain distinguishable from automatic continuations');
  assert.match(injections[0].opts.deliveryId, /^session-work:/,
    'durable delivery identity remains owned by the scheduler');

  await runtime.admitSessionWork({
    sessionId: 'worker',
    text: 'direct two',
    idempotencyKey: 'direct-2',
  });
  await runtime.admitDispatch({
    ownerSessionId: 'commander',
    resultSessionId: 'commander',
    idempotencyKey: 'dispatch-3',
    spec: {
      targetId: 'worker',
      chatId: 'worker',
      message: 'dispatch three',
      oneWay: true,
      taskId: 'task-three',
      taskStart: true,
      taskSource: 'commander',
      taskText: 'dispatch three',
    },
  });
  await runtime.tick();
  assert.deepEqual(injections.map(entry => entry.text), ['direct one']);

  await runtime.sessionScheduler.complete('worker');
  await runtime.tick();
  assert.deepEqual(injections.map(entry => entry.text), ['direct one', 'direct two']);
  assert.equal(injections[1].opts.clientMsgId, injections[1].opts.deliveryId,
    'legacy/session work without a browser correlation key keeps the durable fallback');
  await runtime.sessionScheduler.complete('worker');
  await runtime.tick();
  assert.deepEqual(injections.map(entry => entry.text), [
    'direct one', 'direct two', 'dispatch three',
  ]);
});

test('different sessions deliver concurrently while one session remains ordered', async t => {
  const history = new Map();
  const started = [];
  let release;
  const barrier = new Promise(resolve => { release = resolve; });
  const { runtime } = fixture(t, {
    history,
    runChatTurn: async (sessionId, text, opts) => {
      started.push(sessionId);
      if (started.length === 2) release();
      await barrier;
      const ids = history.get(sessionId) || new Set();
      ids.add(opts.deliveryId);
      history.set(sessionId, ids);
      return true;
    },
  });
  const a = await runtime.register({ session: 'A', mode: 'callback' });
  const b = await runtime.register({ session: 'B', mode: 'callback' });
  await runtime.resolveCallback(a.id, a.token, 'A1');
  await runtime.resolveCallback(b.id, b.token, 'B1');
  await runtime.tick();
  assert.deepEqual(new Set(started), new Set(['A', 'B']));
  assert.equal((await runtime.outbox.get(`wait:${a.id}`)).state, 'delivered');
  assert.equal((await runtime.outbox.get(`wait:${b.id}`)).state, 'delivered');
});

test('durable poll resolution and timeout use the outbox delivery path', async t => {
  const clock = { value: 30_000 };
  let probeOutput = 'not yet';
  const { runtime, injections } = fixture(t, {
    clock,
    probe: async () => probeOutput,
  });
  const matched = await runtime.register({
    session: 'P', mode: 'poll', pollCmd: 'status', untilContains: 'DONE', intervalSec: 3, maxChecks: 2,
  });
  clock.value += 3000;
  await runtime.tick();
  assert.equal(runtime.hasPending('P'), true);
  probeOutput = 'DONE: 42';
  clock.value += 3000;
  await runtime.tick();
  assert.equal(runtime.hasPending('P'), false);
  assert.equal(injections.length, 1);
  assert.match(injections[0].text, /DONE: 42/);
  assert.equal((await runtime.outbox.get(`wait:${matched.id}`)).state, 'delivered');

  const timed = await runtime.register({
    session: 'T', mode: 'poll', pollCmd: 'status', untilContains: 'NEVER', intervalSec: 3, maxChecks: 1,
  });
  probeOutput = 'still waiting';
  clock.value += 3000;
  await runtime.tick();
  assert.equal(runtime.hasPending('T'), false);
  assert.match(injections[1].text, /^\[轮询超时\]/);
  assert.equal((await runtime.outbox.get(`wait:${timed.id}`)).state, 'delivered');
});

test('durable delay survives runtime reconstruction and delivers exactly once when due', async t => {
  const clock = { value: 40_000 };
  const first = fixture(t, { clock });
  const registered = await first.runtime.register({
    id: 'wait-delay-restart',
    session: 'D',
    mode: 'delay',
    delaySeconds: 30,
    reason: '重新检查部署状态',
  });
  assert.equal(registered.dueAt, 70_000);
  assert.equal(first.runtime.hasPending('D'), true);

  clock.value = 70_000;
  const injections = [];
  const history = new Map();
  const rebuilt = createOrchestrationRuntime({
    file: first.file, databaseFile: first.databaseFile,
    now: () => clock.value,
    runChatTurn: async (sessionId, text, opts) => {
      injections.push({ sessionId, text, opts });
      history.set(sessionId, new Set([opts.deliveryId]));
      return true;
    },
    hasPersistedDelivery: async (sessionId, deliveryId) => (
      history.get(sessionId)?.has(deliveryId) || false
    ),
    getSessionRecoveryState: () => ({ classifyState: 'D' }),
    setIntervalFn: () => ({ unref() {} }),
    clearIntervalFn: () => {},
  });
  await rebuilt.start();
  assert.equal(rebuilt.hasPending('D'), false);
  assert.equal(injections.length, 1);
  assert.match(injections[0].text, /延迟条件已到.*重新检查部署状态/);
  assert.equal(injections[0].opts.deliveryId, `wait:${registered.id}`);
  assert.equal((await rebuilt.outbox.get(`wait:${registered.id}`)).state, 'delivered');

  await rebuilt.tick();
  assert.equal(injections.length, 1, 'resolved delay is never delivered twice');
  await rebuilt.dispose();
});

test('startup recovers an expired lease and stop clears the worker timer', async t => {
  const { runtime, clock, scheduled } = fixture(t, {
    getSessionRecoveryState: () => ({ classifyState: 'D' }),
  });
  const registered = await runtime.register({ session: 'A', mode: 'callback' });
  await runtime.resolveCallback(registered.id, registered.token, 'ready');
  const [claim] = await runtime.outbox.claim({ workerId: 'lost' });
  clock.value += 101;
  await runtime.start();
  assert.equal((await runtime.outbox.get(claim.id)).state, 'delivered');
  assert.equal(typeof scheduled(), 'function');
  await runtime.stop();
  assert.equal(scheduled(), null);
});

test('session teardown atomically cancels pending waits and admitted deliveries', async t => {
  const { runtime } = fixture(t);
  const pending = await runtime.register({ session: 'A', mode: 'callback' });
  const resolved = await runtime.register({ session: 'A', mode: 'callback' });
  await runtime.resolveCallback(resolved.id, resolved.token, 'ready');

  const result = await runtime.cancelForSession('A');
  assert.deepEqual(result, {
    ok: true,
    cancelled: 1,
    cancelledDeliveries: 1,
    cancelledOperations: 0,
    cancelledTasks: 0,
  });
  assert.equal((await runtime.waits.get(pending.id)).status, 'cancelled');
  assert.equal((await runtime.outbox.get(`wait:${resolved.id}`)).state, 'cancelled');
  assert.equal(runtime.hasPending('A'), false);
});

// The operation + request outbox row land in one atomic write; that write is the
// admission commit point. Refreshing the queue projection afterwards is an
// observer of already-durable work, so its failure may degrade the queue view
// but must never be reported to the caller as "not submitted".
test('a failed queue projection does not un-admit a durably committed dispatch', async t => {
  let writes = 0;
  const { logs, runtime } = fixture(t, {
    storeOptions: {
      hooks: {
        // Write #1 is the atomic admission; write #2 is the projection refresh
        // inside noteQueued. Fail only the observer.
        beforeRename: () => {
          writes += 1;
          if (writes === 2) throw new Error('projection write failed');
        },
      },
    },
  });
  const spec = {
    ownerSessionId: 'owner',
    resultSessionId: 'owner',
    idempotencyKey: 'projection-degraded-1',
    spec: { targetId: 'B', chatId: 'B', message: 'do the work', oneWay: true },
  };

  const admitted = await runtime.admitDispatch(spec);
  assert.equal(admitted.status, 'admitted');
  assert.ok(admitted.id, 'the caller still receives its operation id');

  const stored = await runtime.operations.get(admitted.id);
  assert.equal(stored.status, 'admitted', 'the admission is durable on disk');
  assert.equal(
    (await runtime.outbox.get(admitted.requestOutboxId)).state,
    'pending',
    'the request row survives for the worker tick to pick up',
  );
  assert.equal(
    logs.some(line => line.includes('admission_queue_projection_degraded')
      && line.includes(admitted.id)),
    true,
    'the degraded projection is reported as a structured warning',
  );

  // The same request must still deduplicate onto the same durable operation —
  // a lost projection cannot cause the caller to submit the work twice.
  const replay = await runtime.admitDispatch(spec);
  assert.equal(replay.id, admitted.id);
  assert.equal(replay.idempotent, true);
});

// Regression: the worker froze for every session because one delivery never
// settled. A task-bound admission holds the session's workspace key for the
// whole admission and awaits runtime.tick() from inside it; the tick claimed
// that same session's item and then blocked in beforeDeliver waiting for the
// very key its caller was holding. Since every tick chains onto tickTail, that
// one stuck promise stopped delivery — and lease recovery — process-wide.
test('an admission holding the session key does not deadlock the worker tick', async t => {
  let keyHeld = false;
  let releaseKey = null;
  const keyFree = new Promise(resolve => { releaseKey = resolve; });
  const h = fixture(t, {
    isDeliveryLocked: sessionId => sessionId === 'bound-1' && keyHeld,
    // Mirrors acquireDelivery: it blocks until the workspace key is free.
    beforeDeliver: async () => { if (keyHeld) await keyFree; },
  });

  keyHeld = true;
  const admitted = await withTimeout(h.runtime.admitSessionWork({
    sessionId: 'bound-1', text: 'release 1.6.1', idempotencyKey: 'task-start-1', options: {},
  }), 2000, 'admitSessionWork deadlocked on the session workspace key');
  assert.equal(admitted.ok, true);
  assert.equal(h.injections.length, 0, 'the locked session must not be delivered yet');

  keyHeld = false;
  releaseKey();
  await h.runtime.tick();
  assert.equal(h.injections.length, 1, 'the item delivers on the next tick once the key is free');
  assert.equal(h.injections[0].sessionId, 'bound-1');
  await h.runtime.stop();
});

test('a delivery that never settles releases the tick instead of freezing the worker', async t => {
  let unblock = null;
  const stuck = new Promise(resolve => { unblock = resolve; });
  // The delivery watchdog timer is deliberately unref'd (a stuck delivery must
  // never keep a real process alive), and this fixture schedules nothing else.
  // With only unref'd timers pending, Node can drain the child process before
  // the 50ms watchdog fires and cancel the test with "the event loop has
  // already resolved" — exactly what killed the v1.6.1 and v1.6.3 release
  // runs. Hold the loop open explicitly until the parked delivery unblocks.
  const holdLoopOpen = setTimeout(() => {}, 60_000);
  t.after(() => clearTimeout(holdLoopOpen));
  let firstDelivery = true;
  const h = fixture(t, {
    deliveryWatchdogMs: 50,
    beforeDeliver: async () => {
      if (!firstDelivery) return;
      firstDelivery = false;
      await stuck;
    },
  });

  await h.runtime.admitSessionWork({
    sessionId: 'stuck-1', text: 'hangs', idempotencyKey: 'hangs-1', options: {},
  });
  // Without the watchdog this tick — and every tick chained behind it — never
  // returns, so the second session below could never be delivered.
  await withTimeout(h.runtime.tick(), 2000, 'the worker tick was frozen by a stuck delivery');

  await withTimeout(h.runtime.admitSessionWork({
    sessionId: 'other-1', text: 'unrelated', idempotencyKey: 'unrelated-1', options: {},
  }), 2000, 'a stuck delivery froze admission for an unrelated session');
  await withTimeout(h.runtime.tick(), 2000, '其他会话的后台投递被卡住');
  assert.ok(
    h.injections.some(injection => injection.sessionId === 'other-1'),
    'an unrelated session keeps being delivered while one delivery hangs',
  );
  assert.ok(
    h.logs.some(message => /still unsettled after 50ms/.test(message)),
    'the watchdog reports which delivery it released the tick from',
  );

  // The parked item must not be re-delivered while its original attempt is
  // still running, even after its lease expires.
  h.clock.value += 10_000;
  await withTimeout(h.runtime.tick(), 2000, 'the worker tick was frozen by a stuck delivery');
  assert.equal(
    h.injections.filter(injection => injection.sessionId === 'stuck-1').length, 0,
    'an unsettled delivery is never claimed a second time',
  );

  unblock();
  await h.runtime.stop();
});

// Regression: a turn that is persisted and then aborted in preparation is not
// a delivery that can succeed by being retried. The turn engine settles the
// scheduler entry through the classify cancel path, which itself asks for a
// worker tick — from inside the delivery that the worker tick is waiting for.
// That used to self-deadlock the tick for the whole watchdog window and then
// re-execute the same item on every backoff, head-of-line blocking every other
// session (production incident 2026-11-11: `chat_turn_reexecute_persisted_delivery`
// every ~2 minutes for one exhausted Auto lane).
test('a preparation failure settles the delivery instead of re-executing it forever', async t => {
  let injects = 0;
  const h = fixture(t, {
    // The unattended supervisor owns the next attempt (fault retryAt), so the
    // outbox item must not retry on its own.
    getSessionRecoveryState: () => ({ unattended: { status: 'active' } }),
    runnerDeliveryProbe: () => ({ known: true, handedOff: false, at: Date.now() }),
    runChatTurn: async (sessionId, text, opts) => {
      injects += 1;
      const ids = h.history.get(sessionId) || new Set();
      ids.add(opts.deliveryId); // the user message is durable…
      h.history.set(sessionId, ids);
      await h.runtime.tick(); // …the cancel path settles classify and asks for a tick…
      return false; // …and no runner ever took the turn over.
    },
  });
  const admitted = await h.runtime.admitSessionWork({
    sessionId: 'prep-fail', text: 'exhausted lane', idempotencyKey: 'prep-fail-1', options: {},
  });
  assert.equal(admitted.ok, true);

  await withTimeout(h.runtime.tick(), 2000, 'the preparation settle deadlocked the worker tick');

  const item = await h.runtime.outbox.get(admitted.entry.id);
  assert.equal(item.state, 'dead-letter', 'a pre-handoff preparation failure must not stay retryable');
  assert.equal(injects, 1);
  const queue = await h.runtime.sessionScheduler.status('prep-fail');
  assert.equal(queue.active, null, 'the scheduler claim is released, not left leased');

  // The follow-up tick requested by the cancel path must run, and must not
  // execute the dead-lettered item again.
  await withTimeout(h.runtime.tick(), 2000, 'the follow-up tick never settled');
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(injects, 1, 'a settled preparation failure is never re-executed');
  await h.runtime.stop();
});

test('the same rejection stays retryable without an unattended supervisor', async t => {
  let injects = 0;
  const h = fixture(t, {
    runnerDeliveryProbe: () => ({ known: true, handedOff: false, at: Date.now() }),
    runChatTurn: async (sessionId, text, opts) => {
      injects += 1;
      const ids = h.history.get(sessionId) || new Set();
      ids.add(opts.deliveryId);
      h.history.set(sessionId, ids);
      return false;
    },
  });
  const admitted = await h.runtime.admitSessionWork({
    sessionId: 'interactive', text: 'retry me', idempotencyKey: 'interactive-1', options: {},
  });
  await withTimeout(h.runtime.tick(), 2000, 'the rejected delivery did not settle the tick');
  const item = await h.runtime.outbox.get(admitted.entry.id);
  assert.equal(item.state, 'pending', 'an interactive session keeps its retry budget');
  assert.equal(injects, 1);
  await h.runtime.stop();
});

for (const stoppedStatus of ['needs_human', 'paused']) {
  test(`a pre-handoff failure does not retry when unattended becomes ${stoppedStatus}`, async t => {
    let status = 'active', injects = 0;
    const h = fixture(t, {
      getSessionRecoveryState: () => ({ unattended: { status } }),
      runnerDeliveryProbe: () => ({ known: true, handedOff: false, at: Date.now() }),
      runChatTurn: async (sessionId, _text, opts) => {
        injects += 1;
        const ids = h.history.get(sessionId) || new Set();
        ids.add(opts.deliveryId);
        h.history.set(sessionId, ids);
        status = stoppedStatus;
        return false;
      },
    });
    const admitted = await h.runtime.admitSessionWork({
      sessionId: 'paused-during-preparation', text: 'saved notification',
      idempotencyKey: `prep-${stoppedStatus}`, options: {},
    });
    await withTimeout(h.runtime.tick(), 2000, 'the rejected delivery did not settle');
    assert.equal((await h.runtime.outbox.get(admitted.entry.id)).state, 'dead-letter');
    assert.equal(h.history.get('paused-during-preparation').has(admitted.entry.id), true);
    h.clock.value += 10_000;
    await h.runtime.tick();
    assert.equal(injects, 1, 'the persisted notification is not retried after unattended stops');
    await h.runtime.stop();
  });
}

// Regression: one session whose delivery never comes back used to hold the whole
// worker tick (and every session behind it) for the entire watchdog window.
test('a hung delivery for one session does not delay another session', async t => {
  let unblock = null;
  const hung = new Promise(resolve => { unblock = resolve; });
  const holdLoopOpen = setTimeout(() => {}, 60_000);
  t.after(() => clearTimeout(holdLoopOpen));
  const h = fixture(t, {
    deliveryTickGraceMs: 30,
    deliveryWatchdogMs: 5_000,
    beforeDeliver: async descriptor => {
      if (descriptor.sessionId === 'hung-x') await hung;
    },
  });

  const x = await h.runtime.admitSessionWork({
    sessionId: 'hung-x', text: 'hangs', idempotencyKey: 'hung-x-1', options: {},
  });
  await withTimeout(h.runtime.tick(), 1000, 'one hung delivery held the worker tick past its grace');
  assert.equal(
    (await h.runtime.outbox.get(x.entry.id)).state, 'leased',
    'the grace only releases the tick; the delivery is still running',
  );

  await h.runtime.admitSessionWork({
    sessionId: 'free-y', text: 'unrelated', idempotencyKey: 'free-y-1', options: {},
  });
  await withTimeout(h.runtime.tick(), 1000, 'a hung delivery delayed another session\'s delivery');
  assert.ok(
    h.injections.some(injection => injection.sessionId === 'free-y'),
    'an unrelated session is delivered while one delivery hangs',
  );
  assert.equal(
    h.injections.filter(injection => injection.sessionId === 'hung-x').length, 0,
    'the parked item is not delivered twice',
  );

  unblock();
  const deadline = Date.now() + 1000;
  while (Date.now() < deadline) {
    if ((await h.runtime.outbox.get(x.entry.id)).state === 'delivered') break;
    await new Promise(resolve => setTimeout(resolve, 5));
  }
  await h.runtime.stop();
});

// --- P0-2: persisted ≠ delivered -------------------------------------------
// The live turn engine reports per-identity handoff facts. The persisted
// recovery branch must only acknowledge a delivery the runner actually took
// over; a known pre-handoff rejection is re-delivered instead of being acked
// into the "message exists but is never executed" wedge.
function persistedButRejectedFixture(t, probe) {
  const turns = [];
  const h = fixture(t, {
    runnerDeliveryProbe: probe,
    outboxOptions: { backoff: () => 1_000 },
    runChatTurn: async (sessionId, text, opts) => {
      turns.push({ sessionId, text, opts });
      if (turns.length === 1) {
        // Simulate "message written to history, turn aborted in preparation":
        // runChatTurn persisted the user message but returned false before a
        // runner ever took over.
        const ids = h.history.get(sessionId) || new Set();
        ids.add(opts.deliveryId);
        h.history.set(sessionId, ids);
        return false;
      }
      const ids = h.history.get(sessionId) || new Set();
      ids.add(opts.deliveryId);
      h.history.set(sessionId, ids);
      return true;
    },
  });
  return { ...h, turns };
}

test('a persisted delivery the runner never took over is re-delivered, not acknowledged', async t => {
  const probes = [];
  const h = persistedButRejectedFixture(t, async (sessionId, identity) => {
    probes.push({ sessionId, identity });
    return { known: true, handedOff: false, turnId: 'turn-1', at: 1 };
  });
  await h.runtime.admitSessionWork({
    sessionId: 'wedge-1', text: 'go', idempotencyKey: 'wedge-1', options: { clientMsgId: 'cmid-1' },
  });
  await h.runtime.tick();
  assert.equal(h.turns.length, 1, 'first attempt rejects in preparation');
  assert.equal((await h.runtime.stats()).pendingDeliveries, 1,
    'the rejected delivery stays durable and retryable');

  h.clock.value += 2_000;
  await h.runtime.tick();
  assert.equal(probes.length, 1, 'the recovery branch probed the runner before deciding');
  assert.equal(h.turns.length, 2, 'known pre-handoff rejection is re-executed');
  assert.equal((await h.runtime.stats()).pendingDeliveries, 0,
    'the re-delivery is acknowledged once the runner accepts it');
  assert.ok(h.logs.some(line => line.includes('persisted but runner never took over')));
  await h.runtime.stop();
});

test('a persisted delivery the runner did take over is acknowledged without re-execution', async t => {
  const h = persistedButRejectedFixture(t, async () => (
    { known: true, handedOff: true, turnId: 'turn-1', at: 1 }
  ));
  await h.runtime.admitSessionWork({
    sessionId: 'wedge-2', text: 'go', idempotencyKey: 'wedge-2', options: { clientMsgId: 'cmid-2' },
  });
  await h.runtime.tick();
  assert.equal(h.turns.length, 1);
  h.clock.value += 2_000;
  await h.runtime.tick();
  assert.equal(h.turns.length, 1, 'handed-off delivery is idempotently acknowledged');
  assert.equal((await h.runtime.stats()).pendingDeliveries, 0);
  await h.runtime.stop();
});

test('an unknown probe (e.g. after restart) keeps the conservative crash-recovery ack', async t => {
  const h = persistedButRejectedFixture(t, async () => null);
  await h.runtime.admitSessionWork({
    sessionId: 'wedge-3', text: 'go', idempotencyKey: 'wedge-3', options: {},
  });
  await h.runtime.tick();
  assert.equal(h.turns.length, 1);
  h.clock.value += 2_000;
  await h.runtime.tick();
  assert.equal(h.turns.length, 1, 'unknown handoff facts must not re-run a possibly executed message');
  assert.equal((await h.runtime.stats()).pendingDeliveries, 0);
  await h.runtime.stop();
});

// --- P0-3: rollback before broadcast ----------------------------------------
// The scheduler's 'claim_released' broadcast must carry the authoritative
// post-rollback queue snapshot: the rejected/deferred item is already back in
// the FIFO when the event fires, instead of reappearing only on a later event.
test('claim_released broadcasts the queue with the rejected item already rolled back', async t => {
  const released = [];
  const h = fixture(t, {
    onSchedulerEvent: event => { if (event.type === 'claim_released') released.push(event); },
    outboxOptions: { backoff: () => 1_000 },
    runChatTurn: async () => false,
  });
  await h.runtime.admitSessionWork({
    sessionId: 'order-1', text: 'go', idempotencyKey: 'order-1', options: {},
  });
  await h.runtime.tick();
  assert.equal(released.length, 1);
  assert.equal(released[0].reason, 'delivery_deferred');
  assert.equal(released[0].queued, 1,
    'the rejected delivery is visible in the broadcast queue snapshot');
  assert.equal(released[0].queuedItems.length, 1);
  assert.equal(released[0].queuedItems[0].entryId, released[0].entryId,
    'the rolled-back item is the one the broadcast reports as released');
  assert.equal((await h.runtime.stats()).pendingDeliveries, 1);
  await h.runtime.stop();
});

test('hibernation activity view grants amnesty to stale durable rows via staleMs', async t => {
  const clock = { value: 1_000_000 };
  const h = fixture(t, { clock });
  await h.runtime.admitSessionWork({
    sessionId: 'bound-stale', text: 'question', idempotencyKey: 'q-1', options: {},
  });
  assert.equal(await h.runtime.hasSessionActivity('bound-stale'), true);
  // Without amnesty a zombie row blocks forever; with staleMs it stops counting.
  assert.equal(await h.runtime.hasSessionActivity('bound-stale', { staleMs: 60_000 }), true);
  clock.value += 120_000;
  assert.equal(await h.runtime.hasSessionActivity('bound-stale'), true, 'default view unchanged');
  assert.equal(await h.runtime.hasSessionActivity('bound-stale', { staleMs: 60_000 }), false, 'stale row earns amnesty');
  await h.runtime.stop();
});

test('permanent dispatch identity failures settle once and return a durable failure to the owner', async t => {
  let attempts = 0;
  const f = fixture(t, { runChatTurn: () => {
    attempts += 1;
    throw Object.assign(new Error('task_identity_mismatch'), { code: 'task_identity_mismatch', retryable: false });
  } });
  const op = await f.runtime.admitDispatch({ ownerSessionId: 'master', idempotencyKey: 'wrong-identity',
    spec: { targetId: 'worker', chatId: 'worker', message: 'review', resultMode: 'async' } });
  await f.runtime.tick();
  const request = await f.runtime.outbox.get(op.requestOutboxId);
  assert.equal(request.state, 'dead-letter');
  const failed = await f.runtime.operations.get(op.id);
  assert.equal(failed.status, 'failed');
  assert.equal(failed.result.error, 'task_identity_mismatch');
  assert.equal(failed.result.retryable, false);
  assert.equal(attempts, 1);
  const schedule = await f.runtime.sessionScheduler.status('worker');
  assert.equal(schedule.active, null);
  assert.equal(schedule.queued.length, 0);
});

// Load one runtime with a wrapped store factory without changing the ordinary
// fixture or the shared module instance. Module replacement is synchronous and
// restored before any asynchronous work begins.
function runtimeWithStoreFactory(factory) {
  const runtimePath = require.resolve('../src/orchestration/host');
  const storeApi = require('../src/native/binding').orchestrationJson;
  const savedRuntime = require.cache[runtimePath];
  const savedFactory = storeApi.createOrchestrationStore;
  try {
    storeApi.createOrchestrationStore = factory;
    delete require.cache[runtimePath];
    return require(runtimePath).createOrchestrationRuntime;
  } finally {
    require.cache[runtimePath] = savedRuntime;
    storeApi.createOrchestrationStore = savedFactory;
  }
}

test('保留维护不占住当前投递轮次，重复轮次不重入且关闭等待维护结束', async t => {
  const { createOrchestrationStore } = require('../src/native/binding').orchestrationJson;
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-retention-lifecycle-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  let release;
  let maintenanceCalls = 0;
  const events = [];
  const gate = new Promise(resolve => { release = resolve; });
  const makeRuntime = runtimeWithStoreFactory(options => {
    const store = createOrchestrationStore(options);
    return { ...store,
      pruneRetained: async () => { maintenanceCalls++; await gate; events.push('pruned'); },
      flush: async () => { events.push('flushed'); return store.flush(); },
    };
  });
  const runtime = makeRuntime({ file: path.join(dir, 'orchestration.json'), runChatTurn: async () => true });
  try {
    await withTimeout(runtime.tick(), 1000, 'maintenance blocked the delivery tick');
    await withTimeout(runtime.tick(), 1000, 'in-flight maintenance blocked another tick');
    assert.equal(maintenanceCalls, 1);
    let stopped = false;
    const stopping = runtime.stop().then(() => { stopped = true; });
    await new Promise(resolve => setImmediate(resolve));
    assert.equal(stopped, false);
    assert.deepEqual(events, []);
    release();
    await withTimeout(stopping, 1000, 'stop did not finish after maintenance');
    assert.deepEqual(events, ['pruned', 'flushed']);
    await runtime.tick();
    assert.equal(maintenanceCalls, 1);
  } finally { release(); await runtime.stop(); }
});

test('编排统计用数据库计数，不读取终态记录或正文', async t => {
  const { createOrchestrationStore } = require('../src/native/binding').orchestrationJson;
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-bounded-stats-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const makeRuntime = runtimeWithStoreFactory(options => {
    const store = createOrchestrationStore(options);
    return { ...store, backend: 'sqlite', read: async selector => selector({
      get waits() { throw new Error('loaded wait history'); },
      get outbox() { throw new Error('loaded outbox history'); },
      count(collection, where) {
        if (collection === 'waits') return where.status === 'pending' ? 2 : 105154;
        return Array.isArray(where.state) ? 3 : 1;
      },
    }) };
  });
  const runtime = makeRuntime({ file: path.join(dir, 'orchestration.json'), runChatTurn: async () => true });
  assert.deepEqual(await runtime.stats(), {
    backend: 'sqlite', waits: 2, resolvedWaits: 105154, pendingDeliveries: 3, deadLetters: 1,
  });
  await runtime.stop();
});

test('删除会话仍取消已完成操作发往其他会话的待投递回执', async t => {
  const { runtime } = fixture(t);
  const operation = await runtime.operations.admitDispatch({
    ownerSessionId: 'departing', resultSessionId: 'recipient',
    spec: { chatId: 'target', targetId: 'target', message: 'work' },
  });
  await runtime.operations.completeDispatch(operation.id, { status: 'completed', text: 'finished' });
  await runtime.outbox.enqueue({ id: 'unrelated', sessionId: 'independent', payload: { message: 'keep me' } });
  const result = await runtime.cancelForSession('departing');
  assert.equal(result.cancelledDeliveries, 2);
  assert.equal(result.cancelledOperations, 0);
  assert.equal((await runtime.outbox.get(`operation:${operation.id}:result`)).state, 'cancelled');
  assert.equal((await runtime.outbox.get('unrelated')).state, 'pending');
  assert.equal((await runtime.operations.get(operation.id)).status, 'completed');
  await runtime.stop();
});

test('passive task.interrupted notice releases scheduler slot without wedging queued FIFO work', async t => {
  const history = new Map();
  const deliveries = [];
  const h = fixture(t, {
    history,
    deliverOutbox: async descriptor => {
      deliveries.push(descriptor);
      const ids = history.get(descriptor.sessionId) || new Set();
      ids.add(descriptor.opts.deliveryId);
      history.set(descriptor.sessionId, ids);
      return true;
    },
  });
  await h.runtime.start();
  await h.runtime.operations.observeTask({
    sessionId: 'programmer',
    taskId: 'codex-tool:01a221b1:exec-1',
    kind: 'tool',
    description: 'long running build',
    status: 'running',
  });
  const interrupted = await h.runtime.operations.interruptActiveTasks();
  assert.equal(interrupted.length, 1);

  await h.runtime.register({
    session: 'programmer',
    mode: 'delay',
    reason: 'resume batch after restart',
    delaySeconds: 1,
  });
  h.clock.value += 1_000;
  await h.runtime.tick();

  // Passive notice must NOT stay pinned in schedule.active; the queued wait
  // continuation behind it must be delivered on the next tick without manual cancel.
  let queue = await h.runtime.sessionScheduler.status('programmer');
  if (deliveries.length < 2) {
    await h.runtime.tick();
    queue = await h.runtime.sessionScheduler.status('programmer');
  }
  assert.equal(deliveries.length, 2);
  assert.equal(deliveries[0].opts.deliveryClass, DELIVERY_CLASS.NOTICE);
  assert.equal(deliveries[1].opts.deliveryClass, DELIVERY_CLASS.CONTINUATION);
  assert.equal(queue.state, 'running');
  assert.notEqual(queue.active?.source, 'task');
  await h.runtime.stop();
});

test('process_outbox initializes missing session_work state before outbox.claim so orphan outbox entries cannot wedge tick', async t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-outbox-ensure-'));
  const deliveries = [];
  const history = new Map();
  let runtime = null;
  let owner = null;
  t.after(async () => {
    try { if (runtime) await runtime.stop(); }
    finally { fs.rmSync(dir, { recursive: true, force: true }); }
  });
  const { createQuestionOwner } = require('../src/native/binding').orchestrationNativeStore;
  runtime = createOrchestrationRuntime({
    file: path.join(dir, 'state.json'),
    databaseFile: path.join(dir, 'state.sqlite'),
    rustQuestionOwner: true,
    getSessionRecoveryState: id => ({
      pendingUserInput: owner.read(id).pendingQuestion,
      turnId: null,
      classifyState: null,
      unattended: null,
      runActive: false,
    }),
    ensureSessionWorkState: id => owner.readAsync(id),
    hasPersistedDelivery: (sid, id) => !!(history.get(sid) && history.get(sid).has(id)),
    runChatTurn: async (sid, text, opts) => {
      deliveries.push({ sid, text });
      if (sid.startsWith('__remote_machine__:')) {
        throw Object.assign(new Error('session_not_found'), { permanent: true });
      }
      const ids = history.get(sid) || new Set();
      ids.add(opts.deliveryId);
      history.set(sid, ids);
      return true;
    },
    outboxOptions: { maxAttempts: 1, backoff: () => 0 },
  });
  owner = createQuestionOwner({
    getStore: () => runtime.store,
    now: () => Date.now(),
    liveTurn: () => null,
    initialState: () => ({ pendingQuestion: null, activeTurn: null, category: null }),
  });

  // Enqueue a poison-pill receipt targeting an uninitialized synthetic session
  // alongside a normal queued item for a real session.
  await runtime.outbox.enqueue({
    id: 'orphan-remote-receipt',
    sessionId: '__remote_machine__:machine_peer_1',
    payload: { type: 'dispatch.result', message: 'orphan receipt' },
  });
  await runtime.outbox.enqueue({
    id: 'healthy-work',
    sessionId: 'real-worker',
    payload: { type: 'session.work', source: 'direct', message: 'hello worker' },
  });

  // Before the fix, outbox.claim entered the draft callback and threw
  // SESSION_WORK_OWNER_UNAVAILABLE ("session work initialization is not allowed
  // inside a draft callback"), blocking every session on the server.
  await runtime.tick();

  assert.equal((await runtime.outbox.get('healthy-work')).state, 'delivered');
  assert.equal((await runtime.outbox.get('orphan-remote-receipt')).state, 'dead-letter');
  assert.equal(runtime.store.sessionWorkStateSync('__remote_machine__:machine_peer_1').exists, true);
  assert.equal(runtime.store.sessionWorkStateSync('real-worker').exists, true);
  assert.ok(deliveries.some(d => d.sid === 'real-worker' && d.text.includes('hello worker')));
});

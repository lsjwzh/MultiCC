'use strict';

const assert = require('assert/strict');
const fs = require('fs');
const os = require('os');
const path = require('path');
const { spawnSync } = require('node:child_process');
const test = require('node:test');
const { createOrchestrationStore } = require('../src/native/binding').orchestrationJson;
const { createOrchestrationSqliteStore } = require('../src/native/binding').orchestrationSqlite;
const { createOutbox } = require('../src/native/binding').outboxRuntime;
const {
  FREEZE_REASON_CLASSIFY,
  createSessionWorkScheduler,
  runStateForFreezeReason,
} = require('../src/native/binding').sessionWork;
const { runStateForClassify } = require('../src/native/binding').classifyVocab;
const { createSessionWorkScheduler: legacyScheduler } = require('./helpers/legacy-session-work-selection');
const { isUserTypedWork: legacyUserTyped } = require('./helpers/legacy-session-work-user-input');
const { addonPath, getNative } = require('../src/native/binding');

test('host scheduler forwards every event even if the receipt update fails', () => {
  const calls = [];
  const onSchedulerEvent = getNative().hostSchedulerEvents({
    updateReceiptText: (...args) => { calls.push(['receipt', ...args]); throw new Error('receipt missing'); },
    onSchedulerEvent: event => calls.push(['forward', event]),
  });
  const edit = { type: 'queued_edited', sessionId: 's', receiptId: 'r', message: '' };
  const invalid = { ...edit, message: false };
  onSchedulerEvent(edit);
  onSchedulerEvent(invalid);
  assert.deepEqual(calls, [['receipt', 's', 'r', ''], ['forward', edit], ['forward', invalid]]);
});

test('user input classification preserves legacy values, lazy reads and errors', () => {
  const classify = payload => getNative().sessionWorkIsUserTyped(payload);
  const values = [undefined, null, false, 0, NaN, '', 1, 'x', Symbol('x'), 1n,
    {}, { type: 'other', source: 'direct' },
    { type: 'session.work', source: 'direct' },
    ...[undefined, null, false, 0, '', 'receipt', {}, [], 1n].map(receipt => ({
      type: 'session.work', source: 'task-shell', options: { taskShellReceiptId: receipt },
    })),
    { type: 'session.work', source: 'task-shell', options: null },
    { type: 'session.work', source: 'machine', options: { taskShellReceiptId: 'receipt' } },
  ];
  for (const value of values) assert.equal(classify(value), legacyUserTyped(value));

  for (const variant of ['direct', 'task-shell', 'other', 'throws']) {
    const run = fn => {
      const reads = [];
      const payload = {
        get type() { reads.push('type'); return 'session.work'; },
        get source() { reads.push('source'); if (variant === 'throws') throw new Error('source failed'); return variant; },
        get options() { reads.push('options'); return { get taskShellReceiptId() { reads.push('receipt'); return 'id'; } }; },
      };
      try { return { value: fn(payload), reads }; }
      catch (error) { return { error: error.message, reads }; }
    };
    assert.deepEqual(run(classify), run(legacyUserTyped), variant);
  }
  for (const variant of ['changing-source', 'throwing-options', 'throwing-receipt']) {
    const run = fn => {
      const reads = [];
      let sources = 0;
      const payload = {
        get type() { reads.push('type'); return 'session.work'; },
        get source() { reads.push('source'); return variant === 'changing-source' && ++sources === 1 ? 'other' : 'task-shell'; },
        get options() {
          reads.push('options');
          if (variant === 'throwing-options') throw new Error('options failed');
          return { get taskShellReceiptId() {
            reads.push('receipt');
            if (variant === 'throwing-receipt') throw new Error('receipt failed');
            return 'id';
          } };
        },
      };
      try { return { value: fn(payload), reads }; }
      catch (error) { return { error: error.message, reads }; }
    };
    assert.deepEqual(run(classify), run(legacyUserTyped), variant);
  }
});

const loadDomainMigrationOracle = require('./helpers/frozen-session-work-scheduler');

async function exerciseDomainMigration(factory, scenario, realStore = null) {
  let draft = {
    nextOutboxSequence: 4,
    sessionSchedules: { s: { sessionId: 's', state: 'running', classifyState: 'P',
      active: { entryId: 'active', deliveryId: 'active', taskId: 'task', startedAt: 50 },
      priorityEntryId: scenario.priority ? 'b' : null, updatedAt: 50 } },
    outbox: Object.fromEntries(['a', 'b', 'c'].map((id, index) => [id, {
      id, sessionId: 's', state: 'pending', sequence: index + 1, createdAt: 70 + index,
      payload: { type: 'session.work', workKind: 'task', message: `message-${id}` },
    }])),
  };
  if (realStore) {
    await realStore.mutate(target => {
      target.nextOutboxSequence = draft.nextOutboxSequence;
      Object.assign(target.sessionSchedules, draft.sessionSchedules);
      Object.assign(target.outbox, draft.outbox);
      if (scenario.kind === 'recover' && scenario.missing) delete target.sessionSchedules.s;
    });
  } else if (scenario.kind === 'recover' && scenario.missing) {
    delete draft.sessionSchedules.s;
  }
  const calls = [];
  let clock = 1000;
  const scheduler = factory({
    store: realStore || { mutate: async fn => fn(draft), read: async fn => fn(draft) },
    now: () => { calls.push('clock'); return clock++; },
    getPendingUserInput: () => { calls.push('pending'); return scenario.pending ? { requestId: scenario.questionId || 'q', taskId: 'task' } : null; },
    onEvent: event => calls.push(['event', structuredClone(event)]),
    log: () => {},
  });
  let result;
  if (scenario.kind === 'admit') {
    result = await scheduler.admit({ sessionId: 's', text: ' text ', idempotencyKey: 'key',
      ...(scenario.pending ? { requestId: 'q' } : {}) });
  } else if (scenario.kind === 'complete') {
    result = await scheduler.complete('s', { expectedTaskId: scenario.mismatch ? 'other' : 'task',
      classifyState: scenario.classify, awaitingRequestId: 'q' });
  } else if (scenario.kind === 'reorder') {
    result = await scheduler.reorderQueued('s', 'c', { toIndex: scenario.index, direction: scenario.direction });
  } else {
    result = await scheduler.recover({ stateForSession: id => {
      calls.push(['state', id]);
      return { classifyState: scenario.classify, taskId: 'task', startedAt: 50, endedAt: 80 };
    } });
  }
  if (realStore) {
    const state = await realStore.snapshot();
    draft = { nextOutboxSequence: state.nextOutboxSequence,
      sessionSchedules: state.sessionSchedules, outbox: state.outbox };
  }
  return { result, draft, calls };
}

async function exerciseRustDomainMigration(scenario) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-domain-oracle-rust-'));
  const store = createOrchestrationSqliteStore({ file: path.join(dir, 'state.sqlite'), now: () => 2000 });
  try {
    await store.sessionWorkState({ action: 'readOrInitialize', sessionId: 's', initial: {
      pendingQuestion: scenario.pending ? { requestId: 'q', taskId: 'task' } : null,
      activeTurn: null, category: null,
    } });
    const observed = await exerciseDomainMigration(createSessionWorkScheduler, scenario, store);
    return { ...observed, workState: await store.sessionWorkState({ action: 'read', sessionId: 's' }) };
  } finally {
    await store.close({ exportRollback: false });
    fs.rmSync(dir, { recursive: true, force: true });
  }
}

function assertAdmissionMatchesOracle(current, previous, scenario) {
  const { snapshot, notification, answerConsumed, ...result } = current.result;
  assert.deepEqual(answerConsumed, scenario.pending ? { requestId: 'q', taskId: 'task', at: 1000 } : null);
  assert.deepEqual(notification, scenario.pending
    ? { type: 'user_input_resolved', requestId: 'q', taskId: 'task' } : null);
  assert.deepEqual(JSON.parse(snapshot.pendingQuestionJson), scenario.pending
    ? { requestId: 'q', taskId: 'task', resolved: true, resolvedAt: 1000, resolvedNotification: notification } : null);
  assert.equal(snapshot.version, 2);
  assert.deepEqual(current.workState, {
    sessionId: 's', exists: true, version: snapshot.version,
    pendingQuestion: JSON.parse(snapshot.pendingQuestionJson),
    activeTurn: JSON.parse(snapshot.activeTurnJson), category: JSON.parse(snapshot.categoryJson),
  });
  assert.equal(current.calls.filter(call => call === 'pending').length, 0);
  assert.equal(previous.calls.filter(call => call === 'pending').length, scenario.pending ? 2 : 1);
  assert.deepEqual({ result, draft: current.draft, calls: current.calls }, {
    ...previous, calls: previous.calls.filter(call => call !== 'pending'),
  }, JSON.stringify(scenario));
}

test('four scheduler transitions retain a frozen pre-migration oracle', async () => {
  const oracle = loadDomainMigrationOracle();
  const cases = [
    { kind: 'admit' }, { kind: 'admit', pending: true },
    ...['D', 'W', 'B', 'E'].map(classify => ({ kind: 'complete', classify, pending: true })),
    { kind: 'complete', classify: 'D', mismatch: true },
    { kind: 'reorder', index: 0 }, { kind: 'reorder', index: 0, priority: true },
    { kind: 'reorder', direction: 'down' },
    ...['D', 'W', 'E', 'P'].flatMap(classify => [
      { kind: 'recover', classify }, { kind: 'recover', classify, missing: true },
    ]),
  ];
  for (const scenario of cases) {
    const current = await exerciseRustDomainMigration(scenario);
    const previous = await exerciseDomainMigration(oracle, scenario);
    if (scenario.kind === 'admit') assertAdmissionMatchesOracle(current, previous, scenario);
    else {
      const { workState, ...comparable } = current;
      assert.deepEqual(comparable, scenario.kind === 'complete'
        ? { ...previous, calls: previous.calls.filter(call => call !== 'pending') } : previous, JSON.stringify(scenario));
    }
  }
  // Prove that the oracle notices a real queue-order regression, rather than
  // accidentally exercising the production implementation on both sides.
  const mutant = loadDomainMigrationOracle(source => {
    const original = "direction === 'up' ? from - 1";
    assert.ok(source.includes(original));
    return source.replace(original, "direction === 'up' ? from + 1");
  });
  const witness = { kind: 'reorder', direction: 'up' };
  const { workState, ...actual } = await exerciseRustDomainMigration(witness);
  assert.notDeepEqual(actual,
    await exerciseDomainMigration(mutant, witness));
});

test('frozen scheduler transitions agree through separate SQLite owners', async t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-scheduler-domain-oracle-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const oracle = loadDomainMigrationOracle();
  const cases = [
    { kind: 'admit', pending: true }, { kind: 'complete', classify: 'W', pending: true },
    { kind: 'reorder', index: 0, priority: true }, { kind: 'recover', classify: 'E' },
    { kind: 'recover', classify: 'W', missing: true },
  ];
  for (const [index, scenario] of cases.entries()) {
    const stores = ['current', 'oracle'].map(name => createOrchestrationSqliteStore({
      file: path.join(dir, `${index}-${name}.sqlite`), now: () => 2000,
    }));
    try {
      await stores[0].sessionWorkState({ action: 'readOrInitialize', sessionId: 's', initial: {
        pendingQuestion: scenario.pending ? { requestId: 'q', taskId: 'task' } : null,
        activeTurn: null, category: null,
      } });
      const current = await exerciseDomainMigration(createSessionWorkScheduler, scenario, stores[0]);
      const previous = await exerciseDomainMigration(oracle, scenario, stores[1]);
      if (scenario.kind === 'admit') {
        current.workState = await stores[0].sessionWorkState({ action: 'read', sessionId: 's' });
        assertAdmissionMatchesOracle(current, previous, scenario);
      }
      else assert.deepEqual(current, scenario.kind === 'complete'
        ? { ...previous, calls: previous.calls.filter(call => call !== 'pending') } : previous, JSON.stringify(scenario));
    } finally {
      for (const store of stores) await store.close({ exportRollback: false });
    }
  }
});

test('experimental Rust completion matches frozen state and results through the isolated owner', async t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-complete-domain-diff-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const oracle = loadDomainMigrationOracle();
  const cases = [
    ...['D', 'W', 'B', 'E', 'P', 'future'].flatMap(classify => [
      { kind: 'complete', classify, pending: true },
      { kind: 'complete', classify, pending: false },
    ]),
    { kind: 'complete', classify: 'W', pending: true, mismatch: true },
  ];
  for (const [index, scenario] of cases.entries()) {
    const file = path.join(dir, `${index}.sqlite`);
    const store = createOrchestrationSqliteStore({ file, now: () => 2000 });
    const native = new (getNative().RustIsolatedOrchestrationStore)(file, null, 2000,
      { env: {}, policy: {} }, path.join(path.dirname(addonPath()),
        process.platform === 'win32' ? 'multicc-gateway.exe' : 'multicc-gateway'));
    try {
      await store.sessionWorkState({ action: 'readOrInitialize', sessionId: 's', initial: {
        pendingQuestion: scenario.pending ? { requestId: 'q', taskId: 'task' } : null,
        activeTurn: null, category: null,
      } });
      const experimental = ({ now }) => ({
        async complete(sessionId, { expectedTaskId = null, reason = 'successful',
          classifyState = 'D', awaitingRequestId = null } = {}) {
          const expectedTaskIdJson = JSON.stringify(expectedTaskId);
          const token = native.request('scheduleCompleteTokenExperimental', { sessionId, expectedTaskIdJson });
          if (!token.guard.ok) return token.guard;
          const response = await native.requestAsync('scheduleCompleteExperimental', {
            sessionId, expectedRevision: token.state.revision, expectedVersion: token.snapshot.version,
            expectedDataVersion: token.dataVersion, at: Number(now()), updatedAt: 2000,
            expectedTaskIdJson, reasonJson: JSON.stringify(reason),
            classifyStateJson: JSON.stringify(classifyState), awaitingRequestIdJson: JSON.stringify(awaitingRequestId),
          });
          return JSON.parse(response.resultJson);
        },
      });
      const actual = await exerciseDomainMigration(experimental, scenario, store);
      const previous = await exerciseDomainMigration(oracle, scenario);
      assert.deepEqual({ result: actual.result, draft: actual.draft },
        { result: previous.result, draft: previous.draft }, JSON.stringify(scenario));
      assert.deepEqual(actual.calls, scenario.mismatch ? [] : ['clock']);
      assert.equal(previous.calls.filter(call => call === 'pending').length, scenario.mismatch ? 0 : 1);
      assert.equal(previous.calls.filter(call => Array.isArray(call) && call[0] === 'event').length,
        scenario.mismatch ? 0 : 1);
    } finally {
      native.request('close', {});
      await store.close({ exportRollback: false });
    }
  }
});

test('scheduler with a Rust question owner matches frozen completion outcomes', async t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-owned-complete-diff-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const oracle = loadDomainMigrationOracle();
  const scenarios = [
    ...['D', 'W', 'B', 'E', 'P', 'future'].flatMap(classify => [
      { kind: 'complete', classify, pending: true },
      { kind: 'complete', classify, pending: false },
    ]),
    { kind: 'complete', classify: 'W', pending: true, mismatch: true },
  ];
  for (const [index, scenario] of scenarios.entries()) {
    const store = createOrchestrationSqliteStore({ file: path.join(dir, `${index}.sqlite`), now: () => 2000 });
    try {
      await store.sessionWorkState({ action: 'readOrInitialize', sessionId: 's', initial: {
        pendingQuestion: scenario.pending ? { requestId: 'q', taskId: 'task' } : null,
        activeTurn: null, category: null,
      } });
      const actual = await exerciseDomainMigration(options => createSessionWorkScheduler({
        ...options, rustQuestionOwner: true,
      }), scenario, store);
      const previous = await exerciseDomainMigration(oracle, scenario);
      assert.deepEqual({ result: actual.result, draft: actual.draft },
        { result: previous.result, draft: previous.draft }, JSON.stringify(scenario));
      assert.deepEqual(actual.calls, previous.calls.filter(call => call !== 'pending'), JSON.stringify(scenario));
    } finally { await store.close({ exportRollback: false }); }
  }
});

test('Rust completion owners match frozen state after a prior external question update', async t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-atomic-complete-diff-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const oracle = loadDomainMigrationOracle();
  const cases = [
    ...['D', 'W', 'B', 'E', 'P', 'future'].flatMap(classify => [
      { kind: 'complete', classify, pending: true },
      { kind: 'complete', classify, pending: false },
    ]),
    { kind: 'complete', classify: 'W', pending: true, questionId: 'external-question' },
  ];
  const runs = ['scheduleCompleteAtomicExperimental', 'scheduleCompleteFrozenExperimental']
    .flatMap(op => cases.map((scenario, index) => ({ op, scenario, index })));
  runs.push(...[...cases, { kind: 'complete', classify: 'W', pending: true, mismatch: true }]
    .map((scenario, index) => ({ op: 'bridge', scenario, index })));
  for (const { op, scenario, index } of runs) {
    const file = path.join(dir, `${op}-${index}.sqlite`);
    const store = createOrchestrationSqliteStore({ file, now: () => 2000 });
    const native = new (getNative().RustIsolatedOrchestrationStore)(file, null, 2000,
      { env: {}, policy: {} }, path.join(path.dirname(addonPath()),
        process.platform === 'win32' ? 'multicc-gateway.exe' : 'multicc-gateway'));
    try {
      await store.sessionWorkState({ action: 'readOrInitialize', sessionId: 's', initial: {
        pendingQuestion: scenario.pending ? { requestId: 'q', taskId: 'task' } : null,
        activeTurn: null, category: null,
      } });
      if (scenario.questionId) {
        native.request('sessionWorkState', { action: 'patch', encoding: 'json', sessionId: 's',
          patch: { expectedVersion: 1, pendingQuestionJson: JSON.stringify({
            requestId: scenario.questionId, taskId: 'task',
          }) } });
      }
      const atomic = ({ now }) => ({
        async complete(sessionId, { expectedTaskId = null, reason = 'successful',
          classifyState = 'D', awaitingRequestId = null } = {}) {
          if (op === 'bridge') {
            return store.executeScheduleComplete({ sessionId, expectedTaskId, reason,
              classifyState, awaitingRequestId, clock: now });
          }
          const response = await native.requestAsync(op, {
            sessionId, at: Number(now()), updatedAt: 2000,
            expectedTaskIdJson: JSON.stringify(expectedTaskId), reasonJson: JSON.stringify(reason),
            classifyStateJson: JSON.stringify(classifyState), awaitingRequestIdJson: JSON.stringify(awaitingRequestId),
          });
          return JSON.parse(response.resultJson);
        },
      });
      const actual = await exerciseDomainMigration(atomic, scenario, store);
      const previous = await exerciseDomainMigration(oracle, scenario);
      assert.deepEqual({ result: actual.result, draft: actual.draft },
        { result: previous.result, draft: previous.draft }, `${op}: ${JSON.stringify(scenario)}`);
      assert.deepEqual(actual.calls, scenario.mismatch ? [] : ['clock']);
      assert.equal(previous.calls.filter(call => call === 'pending').length, scenario.mismatch ? 0 : 1);
      assert.equal(previous.calls.filter(call => Array.isArray(call) && call[0] === 'event').length,
        scenario.mismatch ? 0 : 1);
    } finally {
      native.request('close', {});
      await store.close({ exportRollback: false });
    }
  }
});

test('frozen completion rejects an external SQLite write during its observation callback', async t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-frozen-complete-race-'));
  const file = path.join(dir, 'state.sqlite');
  const store = createOrchestrationSqliteStore({ file, now: () => 2000 });
  t.after(async () => {
    try { await store.close({ exportRollback: false }); }
    finally { fs.rmSync(dir, { recursive: true, force: true }); }
  });
  await store.mutate(draft => {
    draft.sessionSchedules.s = { sessionId: 's', state: 'running', classifyState: 'P',
      active: { entryId: 'active', taskId: 'task' } };
    draft.outbox.a = { id: 'a', sessionId: 's', state: 'pending', sequence: 1,
      payload: { type: 'session.work', message: 'queued' } };
    draft.nextOutboxSequence = 2;
  });
  let observations = 0;
  const scheduler = loadDomainMigrationOracle()({ store, now: () => 1000,
    getPendingUserInput() {
      observations++;
      const script = `const D = require(process.argv[1]);
        const db = new D(process.argv[2]);
        db.prepare("UPDATE orchestration_outbox SET data_json=json_set(data_json,'$.external',7) WHERE id='a'").run();
        db.close();`;
      const child = spawnSync(process.execPath, ['-e', script, require.resolve('better-sqlite3'), file],
        { encoding: 'utf8', timeout: 10000 });
      assert.equal(child.status, 0, child.stderr);
      return { requestId: 'q', taskId: 'task' };
    },
  });
  await assert.rejects(scheduler.complete('s', { expectedTaskId: 'task', classifyState: 'W' }),
    error => error.code === 'ORCHESTRATION_SQLITE_CONFLICT');
  assert.equal(observations, 1);
  const state = await store.snapshot();
  assert.equal(state.sessionSchedules.s.active.entryId, 'active');
  assert.equal(state.outbox.a.external, 7);
  assert.equal(state.outbox.a.blockedByUserInput, undefined);
});

test('Rust completion bridge preserves rollback after an external write during observation', async t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-rust-complete-race-'));
  const file = path.join(dir, 'state.sqlite');
  const store = createOrchestrationSqliteStore({ file, now: () => 2000 });
  t.after(async () => {
    try { await store.close({ exportRollback: false }); }
    finally { fs.rmSync(dir, { recursive: true, force: true }); }
  });
  await store.sessionWorkState({ action: 'readOrInitialize', sessionId: 's', initial: {
    pendingQuestion: { requestId: 'q', taskId: 'task' }, activeTurn: null, category: null,
  } });
  await store.mutate(draft => {
    draft.sessionSchedules.s = { sessionId: 's', state: 'running', classifyState: 'P',
      active: { entryId: 'active', taskId: 'task' } };
    draft.outbox.a = { id: 'a', sessionId: 's', state: 'pending', sequence: 1,
      payload: { type: 'session.work', message: 'queued' } };
    draft.nextOutboxSequence = 2;
  });
  let observations = 0;
  await assert.rejects(store.executeScheduleComplete({ sessionId: 's', expectedTaskId: 'task',
    classifyState: 'W', clock() {
      observations++;
      const script = `const D = require(process.argv[1]);
        const db = new D(process.argv[2]);
        db.prepare("UPDATE orchestration_outbox SET data_json=json_set(data_json,'$.external',7) WHERE id='a'").run();
        db.close();`;
      const child = spawnSync(process.execPath, ['-e', script, require.resolve('better-sqlite3'), file],
        { encoding: 'utf8', timeout: 10000 });
      assert.equal(child.status, 0, child.stderr);
      return 1000;
    } }), error => error.code === 'ORCHESTRATION_SQLITE_CONFLICT');
  assert.equal(observations, 1);
  const state = await store.snapshot();
  assert.equal(state.sessionSchedules.s.active.entryId, 'active');
  assert.equal(state.outbox.a.external, 7);
  assert.equal(state.outbox.a.blockedByUserInput, undefined);
});

test('Rust completion rejects a question replaced by another owner session during observation', async t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-owned-question-race-'));
  const file = path.join(dir, 'state.sqlite');
  const schedulerStore = createOrchestrationSqliteStore({ file, now: () => 2000 });
  const questionStore = createOrchestrationSqliteStore({ file, now: () => 2000 });
  t.after(async () => {
    try {
      await questionStore.close({ exportRollback: false });
      await schedulerStore.close({ exportRollback: false });
    } finally { fs.rmSync(dir, { recursive: true, force: true }); }
  });
  const activeTurn = { _activeTurn: { turnId: 'turn' }, isStreaming: true, _currentTaskId: 'task' };
  await schedulerStore.sessionWorkState({ action: 'readOrInitialize', sessionId: 's', initial: {
    pendingQuestion: { requestId: 'old', taskId: 'task', turnId: 'turn', resolved: false },
    activeTurn, category: 'W',
  } });
  await schedulerStore.mutate(draft => {
    draft.sessionSchedules.s = { sessionId: 's', state: 'running', classifyState: 'P',
      active: { entryId: 'active', taskId: 'task' } };
  });
  let calls = 0;
  const scheduler = createSessionWorkScheduler({ store: schedulerStore, rustQuestionOwner: true,
    now() {
      if (calls++ === 0) {
        assert.equal(questionStore.sessionWorkQuestionSync({ action: 'resolve', sessionId: 's',
          at: 10, requestId: 'old' }).result.ok, true);
        assert.equal(questionStore.sessionWorkQuestionSync({ action: 'record', sessionId: 's',
          at: 11, liveActiveTurn: activeTurn,
          signal: { sessionId: 's', turnId: 'turn', requestId: 'new', question: 'Q' } }).result.ok, true);
      }
      return 1000;
    },
  });
  await assert.rejects(scheduler.complete('s', { expectedTaskId: 'task', classifyState: 'W' }),
    error => error.code === 'ORCHESTRATION_SQLITE_CONFLICT');
  assert.equal((await schedulerStore.snapshot()).sessionSchedules.s.active.entryId, 'active');
  assert.equal(questionStore.sessionWorkStateSync('s').pendingQuestion.requestId, 'new');
});

test('a missing Rust question snapshot fails closed inside a scheduler draft', async t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-question-uninitialized-'));
  const store = createOrchestrationSqliteStore({ file: path.join(dir, 'state.sqlite') });
  t.after(async () => {
    try { await store.close({ exportRollback: false }); }
    finally { fs.rmSync(dir, { recursive: true, force: true }); }
  });
  await store.mutate(draft => {
    draft.sessionSchedules.s = { sessionId: 's', state: 'running', classifyState: 'P',
      active: { entryId: 'active', taskId: 'task' } };
  });
  const { createQuestionOwner } = require('../src/native/binding').orchestrationNativeStore;
  const owner = createQuestionOwner({ getStore: () => store, now: () => 10, liveTurn: () => null,
    initialState: () => ({ pendingQuestion: { requestId: 'q', taskId: 'task' },
      activeTurn: null, category: 'W' }) });
  const scheduler = createSessionWorkScheduler({ store, now: () => 10,
    getPendingUserInput: id => owner.read(id).pendingQuestion });
  await assert.rejects(scheduler.complete('s', { expectedTaskId: 'task', classifyState: 'W' }),
    error => error.code === 'ORCHESTRATION_SQLITE_ERROR' && /trusted snapshot/.test(error.message));
  assert.equal((await store.snapshot()).sessionSchedules.s.active.entryId, 'active');
  assert.equal(store.sessionWorkStateSync('s').exists, false);
  assert.equal(owner.read('s').pendingQuestion.requestId, 'q');
  assert.equal((await scheduler.complete('s', { expectedTaskId: 'task', classifyState: 'W' })).ok, true);
});

test('frozen recovery rejects an external SQLite write during classify observation', async t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-frozen-recover-race-'));
  const file = path.join(dir, 'state.sqlite');
  const store = createOrchestrationSqliteStore({ file, now: () => 2000 });
  t.after(async () => {
    try { await store.close({ exportRollback: false }); }
    finally { fs.rmSync(dir, { recursive: true, force: true }); }
  });
  await store.mutate(draft => {
    draft.sessionSchedules.s = { sessionId: 's', state: 'running', classifyState: 'P',
      active: { entryId: 'active', taskId: 'task', startedAt: 50 } };
    draft.outbox.a = { id: 'a', sessionId: 's', state: 'pending', sequence: 1,
      payload: { type: 'session.work', message: 'queued' } };
    draft.nextOutboxSequence = 2;
  });
  let observations = 0;
  const scheduler = loadDomainMigrationOracle()({ store, now: () => 1000 });
  await assert.rejects(scheduler.recover({ stateForSession() {
    observations++;
    const script = `const D = require(process.argv[1]);
      const db = new D(process.argv[2]);
      db.prepare("UPDATE orchestration_outbox SET data_json=json_set(data_json,'$.external',7) WHERE id='a'").run();
      db.close();`;
    const child = spawnSync(process.execPath, ['-e', script, require.resolve('better-sqlite3'), file],
      { encoding: 'utf8', timeout: 10000 });
    assert.equal(child.status, 0, child.stderr);
    return { classifyState: 'W', taskId: 'task' };
  } }), error => error.code === 'ORCHESTRATION_SQLITE_CONFLICT');
  assert.equal(observations, 1);
  const state = await store.snapshot();
  assert.equal(state.sessionSchedules.s.state, 'running');
  assert.equal(state.sessionSchedules.s.classifyState, 'P');
  assert.equal(state.outbox.a.external, 7);
});

test('SQLite input dismissal matches the legacy transition and rejects stale classifications', async t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-schedule-settle-'));
  const now = () => 1700;
  const legacy = createOrchestrationStore({ file: path.join(dir, 'state.json'), now });
  const native = createOrchestrationSqliteStore({ file: path.join(dir, 'state.sqlite'), now });
  t.after(async () => { await native.close({ exportRollback: false }); fs.rmSync(dir, { recursive: true, force: true }); });
  const results = [];
  for (const store of [legacy, native]) {
    await store.mutate(draft => {
      draft.sessionSchedules.s = { sessionId: 's', active: null, state: 'frozen',
        awaitingRequestId: 'q', freezeReason: 'waiting', classifyState: 'W',
        lastDecision: { old: '保留', action: 'prior' }, updatedAt: 1200 };
      draft.sessionSchedules.active = { sessionId: 'active', active: { entryId: 'e' }, state: 'running' };
    });
    const scheduler = createSessionWorkScheduler({ store, now });
    results.push([
      await scheduler.settleUserInput('missing', 'q'),
      await scheduler.settleUserInput('active', 'q'),
      await scheduler.settleUserInput('s', 'wrong'),
      await scheduler.settleUserInput('s', 'q'),
      await store.snapshot(),
    ]);
  }
  assert.deepEqual(results[1], results[0]);
  assert.equal(results[1][4].sessionSchedules.s.lastDecision.old, '保留');
});

test('SQLite input dismissal rolls back writes and rejects an outdated revision', async t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-schedule-settle-atomic-'));
  const file = path.join(dir, 'state.sqlite');
  const now = () => 1700;
  const store = createOrchestrationSqliteStore({ file, now });
  const stale = createOrchestrationSqliteStore({ file, now });
  t.after(async () => { await store.close({ exportRollback: false }); await stale.close({ exportRollback: false }); fs.rmSync(dir, { recursive: true, force: true }); });
  await store.mutate(draft => { draft.sessionSchedules.s = { sessionId: 's', active: null, state: 'frozen', awaitingRequestId: 'q' }; });
  const before = await store.snapshot();
  const db = new (require('better-sqlite3'))(file);
  t.after(() => db.close());
  db.exec("CREATE TRIGGER fail_settlement BEFORE UPDATE ON orchestration_session_schedules BEGIN SELECT RAISE(ABORT, 'blocked settlement'); END");
  await assert.rejects(createSessionWorkScheduler({ store, now }).settleUserInput('s', 'q'), /blocked settlement/);
  assert.deepEqual(await store.snapshot(), before);
  db.exec('DROP TRIGGER fail_settlement');
  await assert.rejects(createSessionWorkScheduler({ store: stale, now }).settleUserInput('s', 'q'),
    error => error.code === 'ORCHESTRATION_SQLITE_CONFLICT');
  assert.deepEqual(await store.snapshot(), before);
});

test('Rust lifecycle transitions preserve active ownership and queue projection', async () => {
  for (const action of ['started', 'releaseClaim', 'turnEnded']) {
    for (const started of [null, 950]) {
      const draft = { outbox: {}, sessionSchedules: { s: { sessionId: 's', state: 'starting',
        active: { entryId: 'entry', deliveryId: 'entry', taskId: 'task', startedAt: started },
        classifyState: 'W', freezeReason: 'waiting', awaitingRequestId: 'q', priorityEntryId: 'entry' } } };
      const store = { mutate: async fn => fn(draft), read: async fn => fn(draft) };
      const scheduler = createSessionWorkScheduler({ store, now: () => 1000 });
      const item = { id: 'entry', sessionId: 's', attempts: 2 };
      const result = action === 'turnEnded' ? await scheduler.turnEnded('s') : await scheduler[action](item);
      assert.equal(result.ok, true);
      assert.deepEqual(result.schedule.queued, []);
      const schedule = draft.sessionSchedules.s;
      if (action === 'started') {
        assert.equal(schedule.state, 'running');
        assert.equal(schedule.active.startedAt, started || 1000);
        assert.equal(schedule.active.attempt, 2);
      } else if (action === 'releaseClaim' && !started) {
        assert.equal(schedule.state, 'idle');
        assert.equal(schedule.active, null);
        assert.equal(schedule.priorityEntryId, null);
      } else if (action === 'releaseClaim') {
        assert.equal(schedule.state, 'frozen');
        assert.equal(schedule.freezeReason, 'incomplete_requires_resume');
      } else {
        assert.equal(schedule.state, 'assessing');
        assert.equal(schedule.classifyState, 'P');
      }
    }
  }
});

test('late delivery acknowledgement cannot rewind assessment or frozen work', async t => {
  for (const state of ['assessing', 'frozen']) {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-late-ack-'));
    const store = createOrchestrationSqliteStore({ file: path.join(dir, 'state.sqlite'), now: () => 1000 });
    t.after(async () => { await store.close({ exportRollback: false }); fs.rmSync(dir, { recursive: true, force: true }); });
    const initial = { sessionId: 's', state: 'starting',
      active: { entryId: 'entry', deliveryId: 'delivery', taskId: 'task', startedAt: null },
      classifyState: 'P', freezeReason: null, awaitingRequestId: null };
    await store.mutate(draft => { draft.sessionSchedules.s = initial; });
    await store.sessionWorkState({ action: 'readOrInitialize', sessionId: 's', initial: {
      pendingQuestion: null, activeTurn: null, category: null,
    } });
    const events = [];
    const scheduler = createSessionWorkScheduler({ store, now: () => 1000, onEvent: e => events.push(e) });
    assert.equal((await scheduler.turnEnded('s')).ok, true);
    if (state === 'frozen') {
      assert.equal((await scheduler.freeze('s', 'waiting', { requestId: 'request', classifyState: 'W' })).ok, true);
    }
    const stale = await scheduler.started({ id: 'old', sessionId: 's', attempts: 2 });
    assert.equal(stale.code, 'active_delivery_mismatch');
    const result = await scheduler.started({ id: 'delivery', sessionId: 's', attempts: 2 });
    assert.equal(result.ok, true);
    assert.equal(result.late, true);
    const schedule = (await store.snapshot()).sessionSchedules.s;
    assert.equal(schedule.state, state);
    assert.equal(schedule.active.startedAt, null);
    assert.equal(schedule.active.attempt, undefined);
    assert.equal(schedule.freezeReason, state === 'frozen' ? 'waiting' : null);
    assert.equal(schedule.awaitingRequestId, state === 'frozen' ? 'request' : null);
    assert.equal(events.some(e => e.type === 'started'), false);
    const completed = await scheduler.complete('s', { expectedTaskId: 'task', classifyState: 'D' });
    assert.equal(completed.ok, true);
    assert.equal(completed.completed.entryId, 'entry');
    assert.equal((await scheduler.complete('s')).code, 'no_active_task');
    assert.equal(events.filter(e => e.type === 'completed').length, 1);
    assert.equal((await scheduler.started({ id: 'delivery', sessionId: 's' })).code, 'active_delivery_mismatch');
  }
});

test('a late acknowledgement from an older attempt cannot start a retried delivery', async () => {
  const draft = { outbox: {}, sessionSchedules: { s: { sessionId: 's', state: 'starting',
    active: { entryId: 'entry', deliveryId: 'delivery', taskId: 'task', startedAt: null, attempt: 3 },
    classifyState: 'P', freezeReason: null, awaitingRequestId: null } } };
  const events = [];
  const store = { mutate: async fn => fn(draft), read: async fn => fn(draft) };
  const scheduler = createSessionWorkScheduler({ store, now: () => 1000, onEvent: e => events.push(e) });
  const stale = await scheduler.started({ id: 'delivery', sessionId: 's', attempts: 2 });
  assert.equal(stale.code, 'active_delivery_mismatch');
  assert.equal(draft.sessionSchedules.s.state, 'starting');
  assert.equal(draft.sessionSchedules.s.active.attempt, 3);
  assert.equal(draft.sessionSchedules.s.active.startedAt, null);
  assert.equal(events.length, 0);
  const current = await scheduler.started({ id: 'delivery', sessionId: 's', attempts: 3 });
  assert.equal(current.ok, true);
  assert.equal(current.schedule.state, 'running');
  assert.equal(draft.sessionSchedules.s.active.startedAt, 1000);
  assert.equal(events.filter(e => e.type === 'started').length, 1);
});

test('Rust lifecycle transitions persist through SQLite draft proxies', async t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-schedule-lifecycle-'));
  const store = createOrchestrationSqliteStore({ file: path.join(dir, 'state.sqlite'), now: () => 1000 });
  t.after(async () => { await store.close({ exportRollback: false }); fs.rmSync(dir, { recursive: true, force: true }); });
  await store.mutate(draft => {
    draft.sessionSchedules.s = { sessionId: 's', state: 'starting', active: { entryId: 'e', deliveryId: 'e', taskId: 't', startedAt: null }, classifyState: 'D' };
    draft.outbox.q = { id: 'q', sessionId: 's', state: 'pending', sequence: 1, payload: { type: 'session.work', message: 'queued' } };
    draft.outbox.q2 = { id: 'q2', sessionId: 's', state: 'pending', sequence: 2, payload: { type: 'session.work', message: 'old' } };
  });
  const scheduler = createSessionWorkScheduler({ store, now: () => 1000 });
  assert.equal((await scheduler.started({ id: 'e', sessionId: 's', attempts: 2 })).schedule.state, 'running');
  assert.equal((await store.snapshot()).sessionSchedules.s.active.startedAt, 1000);
  assert.equal((await scheduler.turnEnded('s')).schedule.state, 'assessing');
  assert.equal((await scheduler.freeze('s', 'awaiting_user_input', { requestId: 'q1' })).schedule.classifyState, 'W');
  assert.equal((await scheduler.resolve('s', { action: 'skip' })).ok, true);
  assert.equal((await store.snapshot()).sessionSchedules.s.active, null);
  assert.equal((await scheduler.cancelQueued('s', 'q')).ok, true);
  assert.equal((await scheduler.editQueued('s', 'q2', { text: 'new' })).edited.previous, 'old');
  const final = await store.snapshot();
  assert.equal(final.outbox.q.state, 'cancelled');
  assert.equal(final.outbox.q2.payload.message, 'new');
  assert.equal(final.sessionSchedules.s.lastDecision.action, 'skip');
});

test('Rust selection matches legacy decisions and lazy host fact reads', () => {
  const states = ['D', 'W', 'B', 'E', 'P', null];
  for (const classify of states) for (const active of [false, true]) {
    for (const unattended of [false, true]) for (const hasPending of [false, true]) {
      for (let variant = 0; variant < 12; variant++) {
        const items = [
          { id: 'first', sessionId: 's', sequence: 1, createdAt: 20, queueOrder: variant % 3 === 0 ? 4 : undefined,
            directRun: variant % 4 === 0, blockedByUserInput: variant % 5 === 0 ? 'question' : undefined,
            payload: { type: 'session.work', workKind: 'task', message: 'queued' } },
          { id: 'second', sessionId: 's', sequence: 2, createdAt: 40,
            userInputOverrideId: variant % 5 === 1 ? 'question' : undefined,
            payload: { type: variant % 3 === 1 ? 'dispatch.result' : 'session.work',
              workKind: variant % 3 === 0 ? 'answer' : 'continuation', requestId: 'question',
              message: variant % 4 === 0 ? '🔇【无人值守】auto' : 'answer',
              options: { unattendedRecovery: variant % 6 === 0 } } },
          { id: 'third', sessionId: 's', sequence: 3, createdAt: 60,
            payload: { type: 'wait.resolved', activeEntryId: variant % 2 ? 'active' : 'other' } },
        ];
        const schedule = { sessionId: 's', state: active ? 'running' : 'idle',
          active: active ? { entryId: 'active', deliveryId: variant % 4 === 0 ? 'first' : 'other', taskId: 'task' } : null,
          classifyState: 'D', priorityEntryId: variant % 5 === 2 ? 'third' : null,
          awaitingRequestId: 'question' };
        const draft = { sessionSchedules: { s: schedule } };
        const results = [];
        for (const factory of [legacyScheduler, createSessionWorkScheduler]) {
          const calls = [];
          const scheduler = factory({ store: { read() {}, mutate() {} },
            getClassifyState: () => { calls.push('classify'); return classify; },
            getPendingUserInput: () => { calls.push('pending'); return hasPending
              ? { requestId: 'question', createdAt: 30 } : null; },
            ...(unattended ? { getUnattendedState: () => { calls.push('unattended');
              return { status: 'active', deadlineAt: 5000 }; } } : {}),
          });
          const selected = scheduler.selectSessionItem(items, draft, 1000);
          results.push({ id: selected?.id ?? null, calls });
        }
        assert.deepEqual(results[1], results[0], JSON.stringify({ classify, active, unattended, hasPending, variant }));
      }
    }
  }
});

test('Rust selection preserves lazy payload access and classify-time queue changes', () => {
  const draft = { sessionSchedules: { s: { sessionId: 's', state: 'idle', active: null } } };
  for (const factory of [legacyScheduler, createSessionWorkScheduler]) {
    const payload = { type: 'session.work', workKind: 'task' };
    Object.defineProperty(payload, 'options', { get() { throw Error('options accessed'); } });
    const direct = { id: 'a', sessionId: 's', sequence: 1, directRun: true, payload };
    const scheduler = factory({ store: { read() {}, mutate() {} }, getClassifyState: () => 'D' });
    assert.equal(scheduler.selectSessionItem([direct], draft, 1), direct);

    const first = { id: 'a', sessionId: 's', sequence: 1, payload: { type: 'session.work', workKind: 'task' } };
    const second = { id: 'b', sessionId: 's', sequence: 2, payload: { type: 'session.work', workKind: 'task' } };
    const changed = factory({ store: { read() {}, mutate() {} },
      getClassifyState: () => { second.directRun = true; return 'W'; } });
    assert.equal(changed.selectSessionItem([first, second], draft, 1), second);
  }
});

test('Rust selection propagates the original exception from the sort comparator', () => {
  const expected = new Error('id getter failed');
  const a = { sessionId: 's', sequence: 1 };
  const b = { sessionId: 's', sequence: 2 };
  Object.defineProperty(a, 'id', { get() { throw expected; } });
  const draft = { sessionSchedules: { s: { sessionId: 's', state: 'idle', active: null } } };
  for (const factory of [legacyScheduler, createSessionWorkScheduler]) {
    const scheduler = factory({ store: { read() {}, mutate() {} }, getClassifyState: () => 'D' });
    assert.throws(() => scheduler.selectSessionItem([a, b], draft, 1), error => error === expected);
  }
});

test('native queue views and recovery never enumerate historical outbox rows', async () => {
  const item = { id: 'queued-live', sessionId: 's1', state: 'pending', sequence: 1,
    createdAt: 10, payload: { type: 'session.work', workKind: 'task', message: 'keep this message' } };
  const queries = [];
  const draft = {
    outbox: new Proxy({ [item.id]: item }, {
      ownKeys() { throw new Error('historical outbox must stay in SQLite'); },
    }),
    sessionSchedules: { s1: { sessionId: 's1', state: 'idle', active: null,
      classifyState: 'D', updatedAt: 10 } },
    select(collection, query) {
      assert.equal(collection, 'outbox');
      assert.deepEqual(query.where.state, ['pending', 'leased']);
      queries.push(query);
      return [item];
    },
  };
  const scheduler = createSessionWorkScheduler({
    store: { read: async fn => fn(draft), mutate: async fn => fn(draft) }, now: () => 100,
  });
  assert.deepEqual((await scheduler.status('s1')).queued.map(row => row.text), ['keep this message']);
  assert.equal((await scheduler.queueSummaries())[0].depth, 1);
  assert.equal((await scheduler.recover()).ok, true);
  assert.equal(draft.outbox[item.id].payload.message, 'keep this message');
  assert.ok(queries.some(query => query.where.sessionId === 's1'));
  assert.ok(queries.some(query => query.where.sessionId === undefined));
});

test('runStateForFreezeReason maps each freeze reason to a truthful runState', () => {
  // User hand-off → waiting (the only reason that means "act now").
  assert.equal(runStateForFreezeReason('awaiting_user_input'), 'waiting');
  assert.equal(runStateForFreezeReason('waiting'), 'waiting');
  // A callback is in someone else's hands: a BACKGROUND wait, not a question.
  // Folding it into `waiting` made every Air card and session row answer
  // 「等待回答」 about work the user cannot answer.
  assert.equal(runStateForFreezeReason('awaiting_callback'), 'background');
  assert.equal(runStateForFreezeReason('classify_background'), 'background');
  // Faults / interruptions → error, NOT a false "waiting on you".
  assert.equal(runStateForFreezeReason('error'), 'error');
  assert.equal(runStateForFreezeReason('classification_error'), 'error');
  assert.equal(runStateForFreezeReason('unknown_interruption'), 'error');
  assert.equal(runStateForFreezeReason('legacy_unresolved'), 'error');
  // Live work the scheduler will drive forward → running.
  assert.equal(runStateForFreezeReason('delivery_recovery'), 'running');
  assert.equal(runStateForFreezeReason('continuation_ready'), 'running');
  assert.equal(runStateForFreezeReason('incomplete_requires_resume'), 'running');
  assert.equal(runStateForFreezeReason('classify_waiting'), 'waiting');
  assert.equal(runStateForFreezeReason('classify_error'), 'error');
  assert.equal(runStateForFreezeReason('classify_running'), 'running');
  // Deferred claim → queued.
  assert.equal(runStateForFreezeReason('prelaunch_deferred'), 'queued');
  // Unknown reason falls back to the legacy heuristic (safe backstop).
  assert.equal(runStateForFreezeReason('some_future_error_state'), 'error');
  assert.equal(runStateForFreezeReason('something_new'), 'waiting');
  assert.equal(runStateForFreezeReason(null), 'waiting');
  assert.equal(runStateForFreezeReason(undefined), 'waiting');
  // The table is derived from the classify letters, not hand-copied: every
  // freeze reason that owes its run state to a letter must agree with the letter.
  for (const [reason, letter] of Object.entries(FREEZE_REASON_CLASSIFY)) {
    assert.equal(
      runStateForFreezeReason(reason),
      runStateForClassify(letter),
      `freeze reason ${reason} drifted from classify letter ${letter}`,
    );
  }
});

function fixture(t, options = {}) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-session-scheduler-'));
  let clock = options.now || 1_000;
  const store = createOrchestrationSqliteStore({
    file: path.join(dir, 'orchestration.sqlite'),
    now: () => clock,
  });
  t.after(async () => {
    try { await ready; }
    finally {
      try { await store.close({ exportRollback: false }); }
      finally { fs.rmSync(dir, { recursive: true, force: true }); }
    }
  });
  // These are new test sessions; their initial state is known explicitly.
  // Later changes must use the Rust snapshot writer rather than a host closure.
  const ready = Promise.all(['s1', 's2', 'callback', 'failed', 'waiting', 'stale', 'legacy', 'slot-1'].map(sessionId =>
    store.sessionWorkState({ action: 'readOrInitialize', sessionId, initial: {
      pendingQuestion: null, activeTurn: null, category: null, ...options.initialState,
    } })));
  ready.catch(() => {});
  const outbox = createOutbox({
    store,
    now: () => clock,
    leaseTokenFactory: (() => {
      let sequence = 0;
      return () => `lease-${++sequence}`;
    })(),
  });
  const events = [];
  const scheduler = createSessionWorkScheduler({
    store,
    now: () => clock,
    onEvent: event => events.push(event),
    getClassifyState: options.getClassifyState,
    getPendingUserInput: options.getPendingUserInput,
    getTurnId: options.getTurnId,
  });
  return {
    store,
    outbox,
    scheduler,
    events,
    ready,
    async updateState(patch, sessionId = 's1') {
      await ready;
      const current = await store.sessionWorkState({ action: 'read', sessionId });
      const { snapshots } = await store.sessionWorkState({ action: 'write', updates: [{
        sessionId, expectedVersion: current.version,
        pendingQuestion: current.pendingQuestion, activeTurn: current.activeTurn,
        category: current.category, ...patch,
      }] });
      return snapshots[0];
    },
    advance(ms = 1) { clock += ms; },
  };
}

async function claimOne(harness, sessionId = 's1') {
  const claims = await harness.outbox.claim({
    workerId: 'test-worker',
    limit: 8,
    selectSessionItem: harness.scheduler.selectSessionItem,
  });
  const item = claims.find(candidate => candidate.sessionId === sessionId) || null;
  if (!item) return null;
  const claimed = await harness.scheduler.claim(item);
  assert.equal(claimed.ok, true);
  return item;
}

async function startClaim(harness, item) {
  assert.equal((await harness.outbox.ack(item.id, item.leaseToken)).ok, true);
  assert.equal((await harness.scheduler.started(item)).ok, true);
}

test('task-shell controls reject stale turns atomically; an admitted answer replays after the next turn', async t => {
  const f = fixture(t, { initialState: {
    activeTurn: { turnId: 'turn1' }, pendingQuestion: { requestId: 'q1', taskId: 'task1' },
  } });
  const input = { sessionId: 's1', text: 'yes', requestId: 'q1', workKind: 'answer', idempotencyKey: 'r1',
    options: { taskId: 'task1', taskShellReceiptId: 'r1', taskShellControl: { intent: 'answer', turnId: 'turn1' } } };
  const first = await f.scheduler.admit(input);
  assert.equal(first.ok, true);
  await f.updateState({ activeTurn: { turnId: 'turn2' }, pendingQuestion: { requestId: 'q2', taskId: 'task1' } });
  const beforeReplay = await f.store.snapshot();
  const workBeforeReplay = await f.store.sessionWorkState({ action: 'read', sessionId: 's1' });
  const replay = await f.scheduler.admit({ ...input, requestId: null });
  assert.equal(replay.ok, true); assert.equal(replay.duplicate, true);
  assert.equal(replay.entry.id, first.entry.id);
  assert.deepEqual(await f.store.snapshot(), beforeReplay);
  assert.deepEqual(await f.store.sessionWorkState({ action: 'read', sessionId: 's1' }), workBeforeReplay);
  const stale = await f.scheduler.admit({ ...input, idempotencyKey: 'r2', options: { ...input.options, taskShellReceiptId: 'r2' } });
  assert.equal(stale.ok, false); assert.equal(stale.code, 'stale_control');
  assert.equal((await f.outbox.list()).length, 1);
});

test('an answer stays correlated after a background continuation advances the signal turn', async t => {
  // The asking turn was turn1; a background-result continuation kept the open
  // question but moved the signal turn to turn2. The answer targets turn1.
  const pending = { requestId: 'q1', taskId: 'task1', turnId: 'turn1' };
  const f = fixture(t, { initialState: { activeTurn: { turnId: 'turn2' }, pendingQuestion: pending } });
  const answer = await f.scheduler.admit({ sessionId: 's1', text: 'A', requestId: 'q1', workKind: 'answer', idempotencyKey: 'r1',
    options: { taskId: 'task1', taskShellReceiptId: 'r1', taskShellControl: { intent: 'answer', turnId: 'turn1' } } });
  assert.equal(answer.ok, true);
  const wrongTurn = await f.scheduler.admit({ sessionId: 's1', text: 'B', requestId: 'q1', workKind: 'answer', idempotencyKey: 'r2',
    options: { taskId: 'task1', taskShellReceiptId: 'r2', taskShellControl: { intent: 'answer', turnId: 'turn0' } } });
  assert.equal(wrongTurn.ok, false); assert.equal(wrongTurn.code, 'stale_control');
});

test('idle starts one item and running work keeps later messages in strict FIFO order', async t => {
  const h = fixture(t);
  const first = await h.scheduler.admit({
    sessionId: 's1', text: 'first', idempotencyKey: 'first',
  });
  const firstClaim = await claimOne(h);
  assert.equal(firstClaim.id, first.entry.id);
  await startClaim(h, firstClaim);

  const second = await h.scheduler.admit({
    sessionId: 's1', text: 'second', idempotencyKey: 'second',
  });
  const third = await h.scheduler.admit({
    sessionId: 's1', text: 'third', idempotencyKey: 'third',
  });
  assert.deepEqual(
    (await h.scheduler.status('s1')).queued.map(item => item.text),
    ['second', 'third'],
  );
  assert.deepEqual(
    h.events.find(event => event.entryId === third.entry.id)?.queuedItems.map(item => item.text),
    ['second', 'third'],
  );
  assert.equal(h.events.find(event => event.entryId === second.entry.id)?.schedulerState, 'running');
  assert.equal(await claimOne(h), null, 'an active task closes normal delivery admission');

  assert.equal((await h.scheduler.complete('s1')).ok, true);
  const secondClaim = await claimOne(h);
  assert.equal(secondClaim.id, second.entry.id);
  await startClaim(h, secondClaim);
  assert.equal(await claimOne(h), null);

  assert.equal((await h.scheduler.complete('s1')).ok, true);
  const thirdClaim = await claimOne(h);
  assert.equal(thirdClaim.id, third.entry.id);
});

test('a queued entry in retry backoff carries its failure into the queue view', async t => {
  // The blind spot the report hit: a queue that looked healthy while every
  // attempt failed in private. attempts/lastError already live on the outbox
  // entry — this only has to project them so the card can say "failing, why".
  const h = fixture(t);
  const failing = await h.scheduler.admit({
    sessionId: 's1', text: 'retry me', idempotencyKey: 'retry-1',
  });
  await h.store.mutate(draft => {
    const item = draft.outbox[failing.entry.id];
    item.attempts = 3;
    item.lastError = 'workspace_directory_missing: 该目录不存在\n第二行与完整补救属于死信通知，不进卡片';
  });
  const healthy = await h.scheduler.admit({
    sessionId: 's1', text: 'healthy', idempotencyKey: 'retry-2',
  });
  const queued = (await h.scheduler.status('s1')).queued;
  assert.equal(queued.length, 2);
  assert.equal(queued[0].attempts, 3);
  assert.equal(queued[0].lastError, 'workspace_directory_missing: 该目录不存在',
    'one line, first line — the card is a badge, not a log viewer');
  assert.equal(queued[1].attempts, 0);
  assert.equal(queued[1].lastError, null, 'a healthy entry carries no failure noise');
  assert.equal(healthy.ok, true);
});

test('a claimed but not started typed message stays renderable on the active snapshot', async t => {
  const h = fixture(t);
  await h.scheduler.admit({
    sessionId: 's1',
    text: 'please continue',
    options: { clientMsgId: 'cmid-1' },
    idempotencyKey: 'k1',
  });
  const item = await claimOne(h);
  // Claimed (left `queued`) but not yet started: the snapshot's `active` must
  // carry the sender's correlation id and text so a reload can re-render the
  // user bubble that the optimistic send copy lost.
  const claimed = await h.scheduler.status('s1');
  assert.equal(claimed.active.clientMsgId, 'cmid-1');
  assert.equal(claimed.active.text, 'please continue');
  assert.deepEqual(claimed.queued.map(entry => entry.clientMsgId), []);
  await startClaim(h, item);
  // Once the turn owns the message, history is the source: stop shipping text.
  const started = await h.scheduler.status('s1');
  assert.equal(started.active.clientMsgId, undefined);
  assert.equal(started.active.text, undefined);
});

test('claim release publishes the same bounded FIFO summary used by snapshots', async t => {
  const h = fixture(t);
  await h.scheduler.admit({
    sessionId: 's1',
    text: 'sensitive delivery body',
    options: { taskId: 'private-task' },
    idempotencyKey: 'release-me',
  });
  const item = await claimOne(h);
  h.advance();
  const released = await h.scheduler.releaseClaim(item, 'delivery_deferred');
  assert.equal(released.ok, true);
  const event = h.events.at(-1);
  assert.equal(event.type, 'claim_released');
  assert.deepEqual(event.queueSummary, (await h.scheduler.queueSummaries(['s1']))[0]);
  assert.equal(event.queueSummary.state, 'idle');
  assert.equal(event.queueSummary.depth, 1);
  assert.doesNotMatch(
    JSON.stringify(event.queueSummary),
    /sensitive delivery body|private-task|entryId|taskId|source/,
  );
});

test('direct input staged during P starts as soon as classify leaves P', async t => {
  const h = fixture(t);
  // A is active (P).
  const a = await h.scheduler.admit({ sessionId: 's1', text: 'A', idempotencyKey: 'A' });
  const aClaim = await claimOne(h);
  assert.equal(aClaim.id, a.entry.id);
  await startClaim(h, aClaim);
  // B is durably staged behind A while P is still running.
  const b = await h.scheduler.admit({ sessionId: 's1', text: 'B', idempotencyKey: 'B' });
  assert.equal(b.queued, true);
  assert.equal(await claimOne(h), null);

  // A leaves P for W. B is a user message, so it starts a fresh native turn;
  // the released -p process is not an admission gate.
  await h.scheduler.complete('s1', { classifyState: 'W' });
  const bClaim = await claimOne(h);
  assert.equal(bClaim && bClaim.id, b.entry.id);
});

test('released W with an unanswered question holds staged work until the user acts', async t => {
  let pending = { requestId: 'usrq-1', resolved: false };
  const h = fixture(t, {
    getPendingUserInput: () => pending,
  });
  // A is active (P); B is staged behind it while it runs.
  const a = await h.scheduler.admit({ sessionId: 's1', text: 'A', idempotencyKey: 'A' });
  await startClaim(h, await claimOne(h));
  const b = await h.scheduler.admit({ sessionId: 's1', text: 'B', idempotencyKey: 'B' });
  assert.equal(b.queued, true);
  await h.updateState({ pendingQuestion: pending });

  // A ends on an unanswered question: B must not fire ahead of the answer —
  // otherwise the fresh turn's beginTurn discards the pending question and the
  // user's answer lands on a busy session as plain FIFO work.
  await h.scheduler.complete('s1', { classifyState: 'W', awaitingRequestId: 'usrq-1' });
  assert.equal(await claimOne(h), null, 'staged work holds at rest behind the open question');
  assert.equal((await h.outbox.get(b.entry.id)).directRun, false);

  // A message admitted while the session is ALREADY waiting still runs at once.
  const c = await h.scheduler.admit({ sessionId: 's1', text: 'C', idempotencyKey: 'C' });
  const cClaim = await claimOne(h);
  assert.equal(cClaim && cClaim.id, c.entry.id);

  // Once that turn finishes done, the staged item drains in order.
  pending = null; // a genuine new user turn supersedes the old question
  await startClaim(h, cClaim);
  await h.scheduler.complete('s1', { classifyState: 'D' });
  const bClaim = await claimOne(h);
  assert.equal(bClaim && bClaim.id, b.entry.id);
});

test('an unanswered question parks shell continuations before and after the ask, including the W publication gap', async t => {
  let pending = null, state = 'D';
  const h = fixture(t, { getPendingUserInput: () => pending, getClassifyState: () => state });
  await h.scheduler.admit({ sessionId: 's1', text: 'prepare listing', idempotencyKey: 'ask' });
  await startClaim(h, await claimOne(h));
  state = 'P'; h.advance();
  const before = await h.scheduler.admit({ sessionId: 's1', text: 'change price', source: 'task-shell',
    options: { originContinue: true, taskShellReceiptId: 'receipt-before' }, idempotencyKey: 'before' });
  h.advance();
  pending = { requestId: 'login', createdAt: 1002, resolved: false };
  await h.updateState({ pendingQuestion: pending });
  h.advance();
  const after = await h.scheduler.admit({ sessionId: 's1', text: 'update description', source: 'task-shell',
    options: { originContinue: true, taskShellReceiptId: 'receipt-after' }, idempotencyKey: 'after' });
  assert.equal(before.entry.payload.workKind, 'continuation');
  assert.equal(after.queued, true);
  state = 'W';
  // Classify publishes W before the asynchronous scheduler completion.
  // Only the first queued item predates the question; neither may run here.
  assert.equal(await claimOne(h), null);
  await h.scheduler.complete('s1', { classifyState: 'W', awaitingRequestId: 'login' });
  assert.equal(await claimOne(h), null);
  // The gate is persisted, not a transient in-memory queue flag.
  const draft = await h.store.read(value => JSON.parse(JSON.stringify(value)));
  const reloaded = createSessionWorkScheduler({ store: h.store, getClassifyState: () => state,
    getPendingUserInput: () => pending });
  assert.equal(reloaded.selectSessionItem([draft.outbox[before.entry.id], draft.outbox[after.entry.id]], draft, 1003), null);
  const answer = await h.scheduler.admit({ sessionId: 's1', text: 'logged in', workKind: 'answer',
    requestId: 'login', source: 'task-shell', idempotencyKey: 'answer' });
  assert.equal(answer.queued, false);
  const selected = await claimOne(h);
  assert.equal(selected.id, answer.entry.id);
  pending = null; state = 'P';
  await startClaim(h, selected);
  state = 'D'; await h.scheduler.complete('s1');
  const resumed = await claimOne(h);
  assert.equal(resumed.id, before.entry.id);
  await startClaim(h, resumed); await h.scheduler.complete('s1');
  assert.equal((await claimOne(h)).id, after.entry.id);
});

test('explicitly inserting a parked shell message overrides only the current question', async t => {
  let pending = null;
  const h = fixture(t, { getPendingUserInput: () => pending });
  await h.scheduler.admit({ sessionId: 's1', text: 'ask', idempotencyKey: 'ask' });
  await startClaim(h, await claimOne(h));
  const queued = await h.scheduler.admit({ sessionId: 's1', text: 'steer', source: 'task-shell',
    options: { originContinue: true }, idempotencyKey: 'steer' });
  pending = { requestId: 'q1', createdAt: 1001 };
  await h.scheduler.complete('s1', { classifyState: 'W', awaitingRequestId: 'q1' });
  assert.equal(await claimOne(h), null);
  assert.equal((await h.scheduler.insertQueued('s1', queued.entry.id)).ok, true);
  const draft = await h.store.read(value => JSON.parse(JSON.stringify(value)));
  pending = { requestId: 'q2', createdAt: 1002 };
  assert.equal(h.scheduler.selectSessionItem([draft.outbox[queued.entry.id]], draft, 1002), null);
  pending = { requestId: 'q1', createdAt: 1001 };
  assert.equal((await claimOne(h)).id, queued.entry.id);
});

test('released W keeps ordinary FIFO staged but runs a correlated answer control entry', async t => {
  const h = fixture(t);
  const active = await h.scheduler.admit({
    sessionId: 's1',
    text: 'ask',
    options: { taskId: 'task-a' },
    idempotencyKey: 'ask',
  });
  await startClaim(h, await claimOne(h));
  const future = await h.scheduler.admit({
    sessionId: 's1',
    text: 'future queued task',
    source: 'operation',
    idempotencyKey: 'future',
  });

  await h.scheduler.complete('s1', {
    classifyState: 'W',
    awaitingRequestId: 'usrq-1',
  });
  const waiting = await h.scheduler.status('s1');
  assert.equal(waiting.active, null);
  assert.equal(waiting.awaitingRequestId, 'usrq-1');
  assert.equal(await claimOne(h), null, 'ordinary queued work stays gated by W');

  const answer = await h.scheduler.admit({
    sessionId: 's1',
    text: 'approved',
    workKind: 'answer',
    requestId: 'usrq-1',
    options: { taskId: 'task-a' },
    idempotencyKey: 'answer',
  });
  assert.equal(answer.ok, true);
  assert.equal(answer.queued, false);
  const answerClaim = await claimOne(h);
  assert.equal(answerClaim.id, answer.entry.id);
  assert.equal(answerClaim.payload.workKind, 'answer');
  assert.equal(answerClaim.payload.activeEntryId, null);
  await startClaim(h, answerClaim);

  await h.scheduler.complete('s1', { classifyState: 'D' });
  const futureClaim = await claimOne(h);
  assert.equal(futureClaim.id, future.entry.id);
  assert.notEqual(futureClaim.id, active.entry.id);
});

test('async dispatch result waits during P then wakes D/W/E without manufacturing B', async t => {
  for (const classifyState of ['D', 'W', 'E']) {
    const h = fixture(t);
    await h.scheduler.admit({ sessionId: 's1', text: 'active', idempotencyKey: 'active' });
    await startClaim(h, await claimOne(h));
    await h.scheduler.admit({
      sessionId: 's1', text: 'ordinary queued task', source: 'operation',
      idempotencyKey: 'ordinary',
    });
    const callback = await h.outbox.enqueue({
      id: 'operation:dispatch-1:result',
      sessionId: 's1',
      payload: {
        type: 'dispatch.result', operationId: 'dispatch-1',
        deliveryText: 'worker result', result: { status: 'completed', text: 'done' },
      },
      source: { type: 'operation', kind: 'dispatch', operationId: 'dispatch-1' },
    });
    assert.equal(await claimOne(h), null, `callback cannot interrupt classify P (${classifyState})`);

    await h.scheduler.complete('s1', { classifyState });
    const claim = await claimOne(h);
    assert.equal(claim.id, callback.id, `dispatch result must wake classify ${classifyState}`);
    assert.equal(claim.payload.type, 'dispatch.result');
    assert.notEqual((await h.scheduler.status('s1')).classifyState, 'B');
  }
});

test('a dispatch result never lends the dispatched task identity to the owner turn', async t => {
  const h = fixture(t);
  await h.outbox.enqueue({
    id: 'operation:dispatch-2:result',
    sessionId: 's1',
    payload: {
      type: 'dispatch.result', operationId: 'dispatch-2',
      taskId: 'tsk-worker',
      deliveryText: 'worker result', result: { status: 'completed', text: 'done' },
    },
    source: { type: 'operation', kind: 'dispatch', operationId: 'dispatch-2' },
  });
  const claim = await claimOne(h);
  assert.equal(claim.id, 'operation:dispatch-2:result');
  const active = (await h.scheduler.status('s1')).active;
  assert.equal(active.taskId, null, 'owner turn must not run as the worker task');
  assert.ok(h.events.filter(e => e.entryId === claim.id).every(e => !e.taskId), 'no claimed/started event may mark the worker card');
});

test('an early structured answer stays off the public FIFO then runs first after the asking turn releases', async t => {
  const h = fixture(t);
  const asking = await h.scheduler.admit({
    sessionId: 's1',
    text: 'ask',
    options: { taskId: 'task-a' },
    idempotencyKey: 'asking',
  });
  await startClaim(h, await claimOne(h));
  const ordinary = await h.scheduler.admit({
    sessionId: 's1',
    text: 'ordinary future work',
    source: 'operation',
    idempotencyKey: 'ordinary',
  });
  const answer = await h.scheduler.admit({
    sessionId: 's1',
    text: 'answer before stream_end',
    workKind: 'answer',
    requestId: 'usrq-early',
    activeEntryId: asking.entry.id,
    idempotencyKey: 'answer-early',
  });
  assert.equal(answer.ok, true);
  assert.equal(answer.queued, false);
  assert.deepEqual(
    answer.schedule.queued.map(item => item.entryId),
    [ordinary.entry.id],
    'the crash-safe answer hand-off is not projected as ordinary staged work',
  );
  assert.equal(await claimOne(h), null, 'the answer does not overlap the live asking process');

  await h.scheduler.complete('s1', {
    classifyState: 'W',
    awaitingRequestId: 'usrq-early',
  });
  const answerClaim = await claimOne(h);
  assert.equal(answerClaim.id, answer.entry.id);
  assert.equal(answerClaim.payload.activeEntryId, null);
  await startClaim(h, answerClaim);

  await h.scheduler.complete('s1', { classifyState: 'D' });
  assert.equal((await claimOne(h)).id, ordinary.entry.id);
});

test('structured input remains deliverable even when its old request correlation is stale', async t => {
  const h = fixture(t);
  await h.scheduler.admit({ sessionId: 's1', text: 'ask', idempotencyKey: 'ask' });
  await startClaim(h, await claimOne(h));
  await h.scheduler.complete('s1', {
    classifyState: 'E',
    awaitingRequestId: 'usrq-e',
  });
  const answer = await h.scheduler.admit({
    sessionId: 's1',
    text: 'repair choice',
    workKind: 'answer',
    requestId: 'usrq-e',
    idempotencyKey: 'answer-e',
  });
  assert.equal(answer.ok, true);
  assert.equal((await claimOne(h)).id, answer.entry.id);

  const done = fixture(t);
  await done.scheduler.admit({ sessionId: 's2', text: 'done', idempotencyKey: 'done' });
  await startClaim(done, await claimOne(done, 's2'));
  await done.scheduler.complete('s2', {
    classifyState: 'D',
    awaitingRequestId: 'usrq-stale',
  });
  const late = await done.scheduler.admit({
    sessionId: 's2',
    text: 'late answer',
    workKind: 'answer',
    requestId: 'usrq-stale',
    idempotencyKey: 'late',
  });
  assert.equal(late.ok, true);
  assert.equal(late.queued, false);
  assert.equal((await claimOne(done, 's2')).id, late.entry.id);
});

test('canonical pending request admits option and free-text answers despite a stale idle scheduler mirror', async t => {
  for (const [suffix, text] of [
    ['option', '生产环境'],
    ['free-text', '请改为下周一发布'],
  ]) {
    const requestId = `usrq-${suffix}`;
    const taskId = `task-${suffix}`;
    const h = fixture(t, {
      // Reproduces the field split from the bug: the task-state owner has an
      // unresolved request, while the scheduler mirror has no active entry and
      // still reads D.
      getClassifyState: () => 'D',
      getPendingUserInput: () => ({ requestId, taskId, resolved: false }),
    });
    await h.store.sessionWorkState({ action: 'readOrInitialize', sessionId: `s-${suffix}`, initial: {
      pendingQuestion: { requestId, taskId, resolved: false }, activeTurn: null, category: 'D',
    } });
    const answer = await h.scheduler.admit({
      sessionId: `s-${suffix}`,
      text,
      workKind: 'answer',
      requestId,
      idempotencyKey: `answer-${suffix}`,
    });
    assert.equal(answer.ok, true, suffix);
    assert.equal(answer.queued, false, suffix);
    assert.equal(answer.entry.payload.taskId, taskId, suffix);
    assert.equal(answer.entry.payload.requestId, requestId, suffix);
    const claim = await claimOne(h, `s-${suffix}`);
    assert.equal(claim.id, answer.entry.id, suffix);
    assert.equal(claim.payload.workKind, 'answer', suffix);
  }
});

test('stale answer correlation never rejects or drops the user message', async t => {
  const h = fixture(t, {
    getClassifyState: () => 'W',
    getPendingUserInput: () => ({
      requestId: 'usrq-current',
      taskId: 'task-current',
      resolved: false,
    }),
  });
  const stale = await h.scheduler.admit({
    sessionId: 's1',
    text: 'stale choice',
    workKind: 'answer',
    requestId: 'usrq-old',
    idempotencyKey: 'stale-answer',
  });
  assert.equal(stale.ok, true);
  assert.equal(stale.entry.payload.taskId, null);
  assert.equal((await claimOne(h)).id, stale.entry.id);
});

test('error and user-input waiting freeze future work while a correlated control resumes active', async t => {
  const h = fixture(t);
  const active = await h.scheduler.admit({
    sessionId: 's1',
    text: 'active',
    options: { taskId: 'task-a' },
    idempotencyKey: 'active',
  });
  const activeClaim = await claimOne(h);
  await startClaim(h, activeClaim);
  const future = await h.scheduler.admit({
    sessionId: 's1', text: 'future', idempotencyKey: 'future',
  });

  await h.scheduler.freeze('s1', 'error');
  assert.equal(await claimOne(h), null);
  const retry = await h.scheduler.resolve('s1', {
    action: 'retry',
    text: 'retry active',
    idempotencyKey: 'retry-a',
  });
  assert.equal(retry.ok, true);
  const retryClaim = await claimOne(h);
  assert.equal(retryClaim.payload.workKind, 'retry');
  assert.notEqual(retryClaim.id, future.entry.id);
  await startClaim(h, retryClaim);

  await h.scheduler.freeze('s1', 'awaiting_user_input', {
    requestId: 'question-1',
    expectedTaskId: 'task-a',
  });
  const answer = await h.scheduler.admit({
    sessionId: 's1',
    text: 'approved',
    workKind: 'answer',
    requestId: 'question-1',
    activeEntryId: active.entry.id,
    idempotencyKey: 'answer',
  });
  assert.equal(answer.ok, true);
  assert.equal(h.events.find(event => event.entryId === answer.entry.id)?.schedulerState, 'frozen');
  const answerClaim = await claimOne(h);
  assert.equal(answerClaim.payload.workKind, 'answer');
  await startClaim(h, answerClaim);

  await h.scheduler.complete('s1', { expectedTaskId: 'task-a' });
  assert.equal((await claimOne(h)).id, future.entry.id);
});

test('idempotency keys deduplicate admission and concurrent completion cannot double-claim', async t => {
  const h = fixture(t);
  const first = await h.scheduler.admit({
    sessionId: 's1', text: 'same', idempotencyKey: 'stable-key',
  });
  const duplicate = await h.scheduler.admit({
    sessionId: 's1', text: 'same', idempotencyKey: 'stable-key',
  });
  assert.equal(duplicate.duplicate, true);
  assert.equal(duplicate.entry.id, first.entry.id);

  const firstClaim = await claimOne(h);
  await startClaim(h, firstClaim);
  await Promise.all([
    h.scheduler.admit({ sessionId: 's1', text: 'next', idempotencyKey: 'next' }),
    h.scheduler.complete('s1'),
    h.scheduler.complete('s1'),
  ]);
  const claims = await Promise.all([claimOne(h), claimOne(h)]);
  assert.equal(claims.filter(Boolean).length, 1);
});

test('identical messages without an idempotency key remain distinct FIFO entries', async t => {
  const h = fixture(t);
  const first = await h.scheduler.admit({ sessionId: 's1', text: 'same body' });
  const second = await h.scheduler.admit({ sessionId: 's1', text: 'same body' });
  assert.equal(first.duplicate, false);
  assert.equal(second.duplicate, false);
  assert.notEqual(first.entry.id, second.entry.id);
  assert.deepEqual(
    (await h.scheduler.status('s1')).queued.map(item => item.entryId),
    [first.entry.id, second.entry.id],
  );
});

test('public FIFO exposes every pending kind and insertQueued marks exactly one direct run', async t => {
  const h = fixture(t);
  const active = await h.scheduler.admit({
    sessionId: 's1', text: 'active', idempotencyKey: 'active',
  });
  await startClaim(h, await claimOne(h));
  const first = await h.scheduler.admit({
    sessionId: 's1', text: 'first normal', idempotencyKey: 'first',
  });
  const control = await h.scheduler.admit({
    sessionId: 's1',
    text: 'related continuation',
    workKind: 'continuation',
    activeEntryId: active.entry.id,
    idempotencyKey: 'control',
  });
  const last = await h.scheduler.admit({
    sessionId: 's1', text: 'last normal', idempotencyKey: 'last',
  });

  assert.deepEqual(
    (await h.scheduler.status('s1')).queued.map(item => [item.text, item.workKind]),
    [
      ['first normal', 'task'],
      ['related continuation', 'continuation'],
      ['last normal', 'task'],
    ],
  );
  const inserted = await h.scheduler.insertQueued('s1', last.entry.id);
  assert.equal(inserted.ok, true);
  assert.deepEqual(inserted.schedule.queued.map(item => item.entryId), [
    last.entry.id, first.entry.id, control.entry.id,
  ]);
  assert.equal(inserted.schedule.queued[0].priority, true);
  assert.equal((await h.outbox.get(last.entry.id)).directRun, true);
  assert.equal(await claimOne(h), null, 'the route must release the active turn first');

  await h.scheduler.complete('s1', {
    reason: 'user_cancelled_for_immediate_insert',
    classifyState: 'E',
  });
  assert.equal((await claimOne(h)).id, last.entry.id);
});

test('insertQueued transfers task and dispatch lineage to the replacement turn atomically', async t => {
  const h = fixture(t);
  await h.outbox.enqueue({
    id: 'operation:op-live:request',
    sessionId: 's1',
    payload: {
      type: 'dispatch.request',
      operationId: 'op-live',
      message: 'dispatch body',
      taskId: 'task-live',
      taskStart: true,
    },
  });
  await startClaim(h, await claimOne(h));

  const queued = await h.scheduler.admit({
    sessionId: 's1',
    text: '立即继续',
    idempotencyKey: 'replacement',
  });
  const inserted = await h.scheduler.insertQueued('s1', queued.entry.id);
  assert.equal(inserted.ok, true);
  assert.equal(inserted.inserted.inheritedLineage, true);
  assert.equal(inserted.inserted.taskId, 'task-live');
  assert.equal(inserted.inserted.originDispatchId, 'op-live');

  const durable = await h.outbox.get(queued.entry.id);
  assert.equal(durable.payload.taskId, null, 'the admitted payload hash remains unchanged');
  assert.equal(Object.hasOwn(durable.payload, 'originDispatchId'), false,
    'an empty lineage field must not change the legacy payload hash');
  assert.deepEqual(
    {
      taskId: durable.turnLineage.taskId,
      originDispatchId: durable.turnLineage.originDispatchId,
      workKind: durable.turnLineage.workKind,
      activeEntryId: durable.turnLineage.activeEntryId,
    },
    {
      taskId: 'task-live',
      originDispatchId: 'op-live',
      workKind: 'continuation',
      activeEntryId: 'operation:op-live:request',
    },
  );
  const active = (await h.scheduler.status('s1')).active;
  assert.equal(active.supersededByEntryId, queued.entry.id);
  assert.equal(active.supersededOriginTransferred, true);

  await h.scheduler.complete('s1', { classifyState: 'E' });
  const released = await h.scheduler.status('s1');
  assert.equal(released.lastDecision.action, 'superseded');
  assert.equal(released.lastDecision.supersededByEntryId, queued.entry.id);
  const replacement = await claimOne(h);
  assert.equal(replacement.id, queued.entry.id);
  const replacementActive = (await h.scheduler.status('s1')).active;
  assert.equal(replacementActive.taskId, 'task-live');
  assert.equal(replacementActive.originDispatchId, 'op-live');
  assert.equal(replacementActive.workKind, 'continuation');
});

test('insertQueued never attaches an explicitly different task to the active dispatch', async t => {
  const h = fixture(t);
  await h.outbox.enqueue({
    id: 'operation:op-old:request',
    sessionId: 's1',
    payload: {
      type: 'dispatch.request',
      operationId: 'op-old',
      message: 'old dispatch',
      taskId: 'task-old',
      taskStart: true,
    },
  });
  await startClaim(h, await claimOne(h));
  const queued = await h.scheduler.admit({
    sessionId: 's1',
    text: 'different task',
    options: {
      taskId: 'task-new',
      taskStart: true,
      taskSource: 'commander',
    },
    idempotencyKey: 'different-task',
  });
  const inserted = await h.scheduler.insertQueued('s1', queued.entry.id);
  assert.equal(inserted.inserted.inheritedLineage, false);
  assert.equal(inserted.inserted.taskId, 'task-new');
  assert.equal(inserted.inserted.originDispatchId, null);
  assert.equal((await h.scheduler.status('s1')).active.supersededOriginTransferred, false);

  await h.scheduler.complete('s1', { classifyState: 'E' });
  await claimOne(h);
  const next = (await h.scheduler.status('s1')).active;
  assert.equal(next.taskId, 'task-new');
  assert.equal(next.originDispatchId, null);
  assert.equal(next.workKind, 'task');
});

test('a second insert cannot create two replacement turns for one active attempt', async t => {
  const h = fixture(t);
  await h.outbox.enqueue({
    id: 'operation:op-once:request',
    sessionId: 's1',
    payload: {
      type: 'dispatch.request', operationId: 'op-once', message: 'work',
      taskId: 'task-once', taskStart: true,
    },
  });
  await startClaim(h, await claimOne(h));
  const first = await h.scheduler.admit({
    sessionId: 's1', text: 'first replacement', idempotencyKey: 'first-replacement',
  });
  const second = await h.scheduler.admit({
    sessionId: 's1', text: 'second replacement', idempotencyKey: 'second-replacement',
  });
  assert.equal((await h.scheduler.insertQueued('s1', first.entry.id)).ok, true);
  const rejected = await h.scheduler.insertQueued('s1', second.entry.id);
  assert.equal(rejected.ok, false);
  assert.equal(rejected.code, 'active_supersession_in_progress');
  assert.equal(rejected.supersededByEntryId, first.entry.id);
  assert.equal((await h.outbox.get(first.entry.id)).directRun, true);
  assert.equal((await h.outbox.get(second.entry.id)).directRun, true,
    'ordinary direct input keeps its admission tag, but only the priority successor is promoted');
  assert.equal((await h.outbox.get(second.entry.id)).turnLineage, undefined);
});

test('restart rebuilds the FIFO gate only from the recovered classify state', async t => {
  const h = fixture(t);
  await h.scheduler.admit({
    sessionId: 's1', text: 'active', idempotencyKey: 'active',
  });
  const activeClaim = await claimOne(h);
  await startClaim(h, activeClaim);
  await h.scheduler.admit({
    sessionId: 's1', text: 'queued', idempotencyKey: 'queued',
  });

  const recovered = await h.scheduler.recover({
    isBusy: () => false,
    stateForSession: () => ({ classifyState: 'P' }),
  });
  assert.equal(recovered.changes, 1);
  const state = await h.scheduler.status('s1');
  assert.equal(state.state, 'frozen');
  assert.equal(state.freezeReason, 'classify_running');
  assert.equal(state.classifyState, 'P');
  assert.equal(await claimOne(h), null);

  const h2 = fixture(t);
  await h2.scheduler.admit({
    sessionId: 'legacy', text: 'queued legacy', idempotencyKey: 'legacy',
  });
  await h2.store.mutate(draft => {
    delete draft.sessionSchedules.legacy;
  });
  await h2.scheduler.recover({
    isBusy: () => false,
    stateForSession: () => ({ classifyState: 'W', startedAt: 10 }),
  });
  const legacy = await h2.scheduler.status('legacy');
  assert.equal(legacy.state, 'frozen');
  assert.equal(legacy.freezeReason, 'classify_waiting');
  assert.equal(legacy.classifyState, 'W');

  const h3 = fixture(t);
  await h3.outbox.enqueue({
    id: 'legacy-pending',
    sessionId: 'unknown-legacy',
    payload: { type: 'legacy.message', message: 'old pending work' },
  });
  await h3.scheduler.recover({
    isBusy: () => false,
    stateForSession: () => ({ classifyState: null }),
  });
  const unknownLegacy = await h3.scheduler.status('unknown-legacy');
  assert.equal(unknownLegacy.state, 'idle');
  assert.equal(unknownLegacy.active, null);
  assert.equal(unknownLegacy.freezeReason, null);
  assert.equal((await claimOne(h3, 'unknown-legacy')).id, 'legacy-pending');
});

test('restart advances only when the active run has timestamped structured success', async t => {
  const h = fixture(t);
  const active = await h.scheduler.admit({
    sessionId: 's1',
    text: 'active',
    options: { taskId: 'task-active' },
    idempotencyKey: 'active',
  });
  const activeClaim = await claimOne(h);
  await startClaim(h, activeClaim);
  h.advance();
  const queued = await h.scheduler.admit({
    sessionId: 's1',
    text: 'queued',
    options: { taskId: 'task-queued' },
    idempotencyKey: 'queued',
  });

  const recovered = await h.scheduler.recover({
    isBusy: () => false,
    stateForSession: () => ({
      classifyState: 'D',
      taskId: 'task-active',
      endedAt: 1_001,
    }),
  });
  assert.equal(recovered.changes, 1);
  const state = await h.scheduler.status('s1');
  assert.equal(state.state, 'idle');
  assert.equal(state.active, null);
  assert.equal(h.events.some(event => (
    event.type === 'completed'
      && event.entryId === active.entry.id
      && event.taskId === 'task-active'
      && event.recovered === true
  )), true);
  assert.equal(state.lastDecision.taskId, 'task-active');
  assert.equal((await claimOne(h)).id, queued.entry.id);

  const stale = fixture(t);
  await stale.scheduler.admit({
    sessionId: 's2',
    text: 'new task',
    options: { taskId: 'task-new' },
    idempotencyKey: 'new-task',
  });
  const staleClaim = await claimOne(stale, 's2');
  await startClaim(stale, staleClaim);
  await stale.scheduler.recover({
    isBusy: () => false,
    stateForSession: () => ({
      classifyState: 'D',
      taskId: 'task-old',
      endedAt: 2_000,
    }),
  });
  const staleState = await stale.scheduler.status('s2');
  assert.equal(staleState.state, 'assessing');
  assert.equal(staleState.freezeReason, null);
  assert.equal(staleState.classifyState, 'P');
});

test('persisted-delivery settlement uses only recovered classify and otherwise reassesses', async t => {
  const waiting = fixture(t);
  await waiting.scheduler.admit({
    sessionId: 'waiting',
    text: 'persisted waiting work',
    idempotencyKey: 'persisted-waiting',
  });
  const waitingClaim = await claimOne(waiting, 'waiting');
  const waitingResult = await waiting.scheduler.settlePersistedDelivery(
    waitingClaim,
    { classifyState: 'W' },
  );
  assert.equal(waitingResult.ok, true);
  const waitingState = await waiting.scheduler.status('waiting');
  // T1: recovery follows the live path — W releases the active slot via
  // complete() (no freeze). FIFO is left untouched.
  assert.equal(waitingState.state, 'idle');
  assert.equal(waitingState.classifyState, 'W');
  assert.equal(waitingState.freezeReason, null);

  const staleDone = fixture(t);
  await staleDone.scheduler.admit({
    sessionId: 'stale',
    text: 'persisted work with stale D',
    idempotencyKey: 'persisted-stale',
  });
  const staleClaim = await claimOne(staleDone, 'stale');
  const staleResult = await staleDone.scheduler.settlePersistedDelivery(
    staleClaim,
    { classifyState: 'D', endedAt: 999 },
  );
  assert.equal(staleResult.ok, true);
  const staleState = await staleDone.scheduler.status('stale');
  // A recovered D completes the active slot (drains FIFO); it no longer
  // re-assesses, because D is terminal.
  assert.equal(staleState.state, 'idle');
  assert.equal(staleState.classifyState, 'D');
  assert.equal(staleState.freezeReason, null);
});

test('W/B remain gates while recovered E releases later FIFO work', async t => {
  const waiting = fixture(t);
  await waiting.scheduler.admit({
    sessionId: 'waiting', text: 'active', idempotencyKey: 'active',
  });
  await startClaim(waiting, await claimOne(waiting, 'waiting'));
  await waiting.scheduler.admit({
    sessionId: 'waiting',
    text: '<img src=x onerror=alert(1)>\nqueued body',
    idempotencyKey: 'queued',
  });
  await waiting.scheduler.freeze('waiting', 'waiting');
  await waiting.scheduler.recover({
    isBusy: () => false,
    stateForSession: () => ({ classifyState: 'W' }),
  });
  const held = await waiting.scheduler.status('waiting');
  assert.equal(held.state, 'frozen');
  assert.ok(held.active);
  assert.equal(held.classifyState, 'W');
  assert.equal(held.queued[0].text, '<img src=x onerror=alert(1)>\nqueued body');
  const summaries = await waiting.scheduler.queueSummaries(['waiting', 'missing']);
  assert.equal(summaries[0].depth, 1);
  assert.equal(summaries[0].state, 'frozen');
  assert.equal(summaries[0].classifyState, 'W');
  assert.equal(summaries[1].depth, 0);
  assert.deepEqual(waiting.events.at(-1).queueSummary, summaries[0]);
  assert.doesNotMatch(
    JSON.stringify(summaries),
    /queued body|entryId|taskId|source|priority|position/,
  );
  assert.equal(await claimOne(waiting, 'waiting'), null);

  const callback = fixture(t);
  await callback.scheduler.admit({
    sessionId: 'callback', text: 'active', idempotencyKey: 'active',
  });
  await startClaim(callback, await claimOne(callback, 'callback'));
  await callback.scheduler.admit({
    sessionId: 'callback', text: 'future', idempotencyKey: 'future',
  });
  await callback.scheduler.freeze('callback', 'awaiting_callback');
  await callback.scheduler.recover({
    isBusy: () => false,
    hasPendingWait: () => true,
  });
  assert.equal((await callback.scheduler.status('callback')).state, 'frozen');
  assert.equal(await claimOne(callback, 'callback'), null);

  const failed = fixture(t);
  await failed.scheduler.admit({
    sessionId: 'failed', text: 'active', idempotencyKey: 'active',
  });
  await startClaim(failed, await claimOne(failed, 'failed'));
  await failed.scheduler.admit({
    sessionId: 'failed', text: 'future', idempotencyKey: 'future',
  });
  await failed.scheduler.freeze('failed', 'error');
  await failed.scheduler.recover({ isBusy: () => false });
  const released = await failed.scheduler.status('failed');
  assert.equal(released.state, 'idle');
  assert.equal(released.classifyState, 'E');
  assert.equal(released.freezeReason, null);
  const next = await claimOne(failed, 'failed');
  assert.ok(next, 'a recovered prior-request error cannot gate later FIFO work');
  assert.equal(next.payload.message, 'future');
});

test('direct input cannot bypass assessing and remains behind older FIFO work until classify D', async t => {
  const h = fixture(t);
  await h.scheduler.admit({
    sessionId: 's1', text: 'active', idempotencyKey: 'active',
  });
  await startClaim(h, await claimOne(h));
  const queued = await h.scheduler.admit({
    sessionId: 's1', text: 'already queued', idempotencyKey: 'queued',
  });
  await h.scheduler.turnEnded('s1');
  const next = await h.scheduler.admit({
    sessionId: 's1', text: 'next user message', idempotencyKey: 'next',
  });
  assert.equal(next.schedule.state, 'assessing');
  assert.ok(next.schedule.active);
  assert.deepEqual(next.schedule.queued.map(item => item.text), [
    'already queued', 'next user message',
  ]);
  assert.equal(await claimOne(h), null);
  assert.equal((await h.scheduler.complete('s1')).ok, true);
  assert.equal((await claimOne(h)).id, queued.entry.id);
});

test('classify W permits a related continuation but never an unrelated queued task', async t => {
  const waiting = fixture(t);
  const active = await waiting.scheduler.admit({
    sessionId: 'waiting', text: 'active', idempotencyKey: 'active',
  });
  await startClaim(waiting, await claimOne(waiting, 'waiting'));
  await waiting.scheduler.freeze('waiting', 'classify_waiting', { classifyState: 'W' });
  const unrelated = await waiting.scheduler.admit({
    sessionId: 'waiting', text: 'unrelated task', idempotencyKey: 'unrelated',
  });
  assert.equal(await claimOne(waiting, 'waiting'), null);
  const resumed = await waiting.scheduler.admit({
    sessionId: 'waiting',
    text: 'user follow-up',
    source: 'direct',
    workKind: 'continuation',
    activeEntryId: active.entry.id,
    idempotencyKey: 'follow-up',
  });
  const resumedClaim = await claimOne(waiting, 'waiting');
  assert.equal(resumedClaim.id, resumed.entry.id);
  assert.notEqual(resumedClaim.id, unrelated.entry.id);
});

test('canonical classify makes only P stage direct chat input', async t => {
  const classify = new Map([['s1', 'D']]);
  const h = fixture(t, {
    getClassifyState: sessionId => classify.get(sessionId) || null,
  });
  const active = await h.scheduler.admit({
    sessionId: 's1', text: 'active', idempotencyKey: 'active',
  });
  await startClaim(h, await claimOne(h));
  classify.set('s1', 'P');
  await h.updateState({ category: 'P' });
  const staged = await h.scheduler.admit({
    sessionId: 's1', text: 'typed during process', source: 'direct',
    idempotencyKey: 'staged',
  });
  assert.equal(staged.queued, true);
  assert.equal(await claimOne(h), null);

  // The scheduler's persisted mirror is still P here. Canonical E must win and
  // make the newly typed continuation immediately deliverable.
  classify.set('s1', 'E');
  await h.updateState({ category: 'E' });
  const immediate = await h.scheduler.admit({
    sessionId: 's1',
    text: 'typed after API error',
    source: 'direct',
    workKind: 'continuation',
    activeEntryId: active.entry.id,
    idempotencyKey: 'direct-error',
  });
  assert.equal(immediate.queued, false);
  const immediateEvent = h.events.find(event => event.entryId === immediate.entry.id);
  assert.equal(immediateEvent.queued, false);
  assert.equal(
    immediateEvent.queuedItems.some(item => item.entryId === immediate.entry.id),
    false,
  );
  const claim = await claimOne(h);
  assert.equal(claim.id, immediate.entry.id);
  assert.notEqual(claim.id, staged.entry.id);
});

test('manual retry is admitted only for classify E', async t => {
  const waiting = fixture(t);
  await waiting.scheduler.admit({
    sessionId: 'waiting', text: 'active', idempotencyKey: 'active',
  });
  await startClaim(waiting, await claimOne(waiting, 'waiting'));
  await waiting.scheduler.freeze('waiting', 'classify_waiting', { classifyState: 'W' });
  const rejected = await waiting.scheduler.resolve('waiting', {
    action: 'retry',
    idempotencyKey: 'retry-waiting',
  });
  assert.equal(rejected.ok, false);
  assert.equal(rejected.code, 'active_task_not_retryable');

  const failed = fixture(t);
  await failed.scheduler.admit({
    sessionId: 'failed',
    text: 'active',
    options: { taskId: 'task-failed' },
    idempotencyKey: 'active',
  });
  await startClaim(failed, await claimOne(failed, 'failed'));
  await failed.scheduler.complete('failed', { classifyState: 'E' });
  assert.equal((await failed.scheduler.status('failed')).active, null);
  const admitted = await failed.scheduler.resolve('failed', {
    action: 'retry',
    idempotencyKey: 'retry-error',
  });
  assert.equal(admitted.ok, true);
  const retry = await claimOne(failed, 'failed');
  assert.equal(retry.payload.workKind, 'retry');
  assert.equal(retry.payload.taskId, 'task-failed');
});

test('a pending queued entry can be cancelled individually but a leased entry cannot', async t => {
  const h = fixture(t);
  await h.scheduler.admit({
    sessionId: 's1', text: 'active', idempotencyKey: 'active',
  });
  await startClaim(h, await claimOne(h));
  const first = await h.scheduler.admit({
    sessionId: 's1', text: 'cancel me', idempotencyKey: 'cancel-me',
  });
  const second = await h.scheduler.admit({
    sessionId: 's1', text: 'keep me', idempotencyKey: 'keep-me',
  });

  const cancelled = await h.scheduler.cancelQueued('s1', first.entry.id, {
    actor: 'test',
    reason: 'no longer needed',
  });
  assert.equal(cancelled.ok, true);
  assert.deepEqual(cancelled.schedule.queued.map(item => item.text), ['keep me']);
  assert.equal((await h.outbox.get(first.entry.id)).state, 'cancelled');
  assert.equal(h.events.at(-1).type, 'queued_cancelled');

  assert.equal((await h.scheduler.complete('s1')).ok, true);
  const [leased] = await h.outbox.claim({
    workerId: 'race-worker',
    limit: 1,
    selectSessionItem: h.scheduler.selectSessionItem,
  });
  assert.equal(leased.id, second.entry.id);
  const tooLate = await h.scheduler.cancelQueued('s1', second.entry.id);
  assert.equal(tooLate.ok, false);
  assert.equal(tooLate.code, 'queued_entry_already_claimed');
});

test('a pending queued entry can be edited in place but a leased one cannot', async t => {
  const h = fixture(t);
  await h.scheduler.admit({
    sessionId: 's1', text: 'active', idempotencyKey: 'active',
  });
  await startClaim(h, await claimOne(h));
  const first = await h.scheduler.admit({
    sessionId: 's1', text: 'old text', idempotencyKey: 'edit-me',
  });

  const edited = await h.scheduler.editQueued('s1', first.entry.id, {
    text: 'new text',
    actor: 'test',
  });
  assert.equal(edited.ok, true);
  assert.deepEqual(edited.schedule.queued.map(item => item.text), ['new text']);
  assert.equal(edited.edited.previous, 'old text');
  assert.equal((await h.outbox.get(first.entry.id)).payload.message, 'new text');
  assert.equal(h.events.at(-1).type, 'queued_edited');

  // 空正文与超长正文被拒。
  assert.equal((await h.scheduler.editQueued('s1', first.entry.id, { text: '  ' })).ok, false);
  assert.equal((await h.scheduler.editQueued('s1', first.entry.id, { text: 'x'.repeat(20001) })).ok, false);

  // 被领取的条目不能再改（守卫与 cancel/reorder 同一条）。
  assert.equal((await h.scheduler.complete('s1')).ok, true);
  const [leased] = await h.outbox.claim({
    workerId: 'race-worker',
    limit: 1,
    selectSessionItem: h.scheduler.selectSessionItem,
  });
  assert.equal(leased.id, first.entry.id);
  const tooLate = await h.scheduler.editQueued('s1', first.entry.id, { text: 'too late' });
  assert.equal(tooLate.ok, false);
  assert.equal(tooLate.code, 'queued_entry_already_claimed');
});

test('editQueued syncs options.taskText and surfaces taskShellReceiptId on queued_edited', async t => {
  const h = fixture(t);
  await h.scheduler.admit({
    sessionId: 's1', text: 'active', idempotencyKey: 'active-sync',
  });
  await startClaim(h, await claimOne(h));
  const staged = await h.scheduler.admit({
    sessionId: 's1',
    text: 'original queued text',
    idempotencyKey: 'sr_receipt_123',
    options: {
      clientMsgId: 'sr_receipt_123',
      taskShellReceiptId: 'sr_receipt_123',
      taskText: 'original queued text',
    },
  });
  const edited = await h.scheduler.editQueued('s1', staged.entry.id, {
    text: 'edited queued text',
    actor: 'user',
  });
  assert.equal(edited.ok, true);
  assert.equal(edited.edited.receiptId, 'sr_receipt_123');
  const stored = await h.outbox.get(staged.entry.id);
  assert.equal(stored.payload.message, 'edited queued text');
  assert.equal(stored.payload.options.taskText, 'edited queued text');
  const ev = h.events.at(-1);
  assert.equal(ev.type, 'queued_edited');
  assert.equal(ev.receiptId, 'sr_receipt_123');
  assert.equal(ev.message, 'edited queued text');
});

test('an over-long staged message stays editable as long as the edit does not grow it', async t => {
  const h = fixture(t);
  await h.scheduler.admit({
    sessionId: 's1', text: 'active', idempotencyKey: 'active',
  });
  await startClaim(h, await claimOne(h));
  // Admission does not truncate: internal producers (voice router, background
  // notices, commander wrappers) can stage bodies past the display cap, and
  // the dock only ever shows the first MAX_PUBLIC_MESSAGE_LENGTH characters.
  const big = await h.scheduler.admit({
    sessionId: 's1', text: 'x'.repeat(24000), idempotencyKey: 'big',
  });

  // Shrinking (still past the cap) must pass — under an absolute limit such an
  // entry could never be edited at all, because the dialog only ever shows the
  // truncated copy.
  const shrunk = await h.scheduler.editQueued('s1', big.entry.id, { text: 'y'.repeat(21000) });
  assert.equal(shrunk.ok, true);
  assert.equal((await h.outbox.get(big.entry.id)).payload.message, 'y'.repeat(21000));

  // Growing past the cap is the one rejection, and it carries the limit so
  // clients can translate the code into a readable sentence.
  const grown = await h.scheduler.editQueued('s1', big.entry.id, { text: 'z'.repeat(22000) });
  assert.equal(grown.ok, false);
  assert.equal(grown.code, 'queued_entry_text_too_long');
  assert.equal(grown.limit, 20000);

  // A normal entry keeps the absolute rule: anything past the cap is rejected.
  const normal = await h.scheduler.admit({
    sessionId: 's1', text: 'short', idempotencyKey: 'short',
  });
  const rejected = await h.scheduler.editQueued('s1', normal.entry.id, { text: 'w'.repeat(20001) });
  assert.equal(rejected.ok, false);
  assert.equal(rejected.code, 'queued_entry_text_too_long');
});

// Reordering is the one queue control that must not touch the admission
// sequence: that column is UNIQUE across every session, so swapping two values
// would collide in the store, and renumbering a whole session would push its
// work behind every other session's. The order is carried by a separate field
// instead, so these tests check both halves — the displayed order changed, and
// the sequence each entry was admitted with did not.
test('a staged message can be moved to any position without rewriting admission sequences', async t => {
  const h = fixture(t);
  await h.scheduler.admit({ sessionId: 's1', text: 'active', idempotencyKey: 'active' });
  await startClaim(h, await claimOne(h));
  const first = await h.scheduler.admit({
    sessionId: 's1', text: 'first', idempotencyKey: 'first',
  });
  const second = await h.scheduler.admit({
    sessionId: 's1', text: 'second', idempotencyKey: 'second',
  });
  const third = await h.scheduler.admit({
    sessionId: 's1', text: 'third', idempotencyKey: 'third',
  });
  const admitted = new Map();
  for (const entry of [first, second, third]) {
    admitted.set(entry.entry.id, (await h.outbox.get(entry.entry.id)).sequence);
  }

  const moved = await h.scheduler.reorderQueued('s1', third.entry.id, { toIndex: 0 });
  assert.equal(moved.ok, true);
  assert.equal(moved.unchanged, false);
  assert.deepEqual(moved.schedule.queued.map(item => item.text), ['third', 'first', 'second']);
  assert.deepEqual(moved.schedule.queued.map(item => item.position), [1, 2, 3]);
  assert.equal(moved.reordered.from, 2);
  assert.equal(moved.reordered.to, 0);
  for (const [id, sequence] of admitted) {
    assert.equal((await h.outbox.get(id)).sequence, sequence,
      'the admission sequence each entry was stored with is untouched');
  }
  const event = h.events.at(-1);
  assert.equal(event.type, 'queued_reordered');
  assert.equal(event.from, 2);
  assert.equal(event.to, 0);
  assert.equal(event.schedulerState, moved.schedule.state);

  // The order the user set is the order work actually drains in, not a display
  // detail: the next claim after the active turn ends takes the moved entry.
  assert.equal((await h.scheduler.complete('s1')).ok, true);
  assert.equal((await claimOne(h)).id, third.entry.id);
});

test('moving by one direction clamps at both ends and never leaves the queue', async t => {
  const h = fixture(t);
  await h.scheduler.admit({ sessionId: 's1', text: 'active', idempotencyKey: 'active' });
  await startClaim(h, await claimOne(h));
  const entries = [];
  for (const text of ['a', 'b', 'c']) {
    entries.push((await h.scheduler.admit({
      sessionId: 's1', text, idempotencyKey: text,
    })).entry);
  }
  const texts = async () => (await h.scheduler.status('s1')).queued.map(item => item.text);
  const [a, b, c] = entries;

  // Down at the bottom and up at the top are no-ops, not errors and not wraps.
  assert.equal((await h.scheduler.reorderQueued('s1', c.id, { direction: 'down' })).unchanged, true);
  assert.equal((await h.scheduler.reorderQueued('s1', a.id, { direction: 'up' })).unchanged, true);
  assert.deepEqual(await texts(), ['a', 'b', 'c']);

  assert.equal((await h.scheduler.reorderQueued('s1', c.id, { direction: 'up' })).ok, true);
  assert.deepEqual(await texts(), ['a', 'c', 'b']);
  assert.equal((await h.scheduler.reorderQueued('s1', c.id, { direction: 'up' })).ok, true);
  assert.deepEqual(await texts(), ['c', 'a', 'b']);
  assert.equal((await h.scheduler.reorderQueued('s1', c.id, { direction: 'up' })).unchanged, true);

  // An index outside the queue clamps to its ends rather than dropping the
  // entry somewhere a later move cannot reach.
  await h.scheduler.reorderQueued('s1', c.id, { toIndex: 99 });
  assert.deepEqual(await texts(), ['a', 'b', 'c']);
  await h.scheduler.reorderQueued('s1', c.id, { toIndex: -5 });
  assert.deepEqual(await texts(), ['c', 'a', 'b']);
  // Out-of-range clamping is a real move, so it is announced like any other.
  assert.equal(h.events.at(-1).to, 0);
});

test('a message admitted after a rearrangement is appended, and a promoted head stays first', async t => {
  const h = fixture(t);
  await h.scheduler.admit({ sessionId: 's1', text: 'active', idempotencyKey: 'active' });
  await startClaim(h, await claimOne(h));
  const first = await h.scheduler.admit({
    sessionId: 's1', text: 'first', idempotencyKey: 'first',
  });
  const second = await h.scheduler.admit({
    sessionId: 's1', text: 'second', idempotencyKey: 'second',
  });
  await h.scheduler.reorderQueued('s1', second.entry.id, { toIndex: 0 });
  assert.deepEqual((await h.scheduler.status('s1')).queued.map(item => item.text),
    ['second', 'first']);

  // A new message has no arranged position, so it goes behind everything the
  // user arranged — the queue keeps meaning "these, in this order, then new
  // arrivals" instead of re-sorting itself behind the user's back.
  await h.scheduler.admit({ sessionId: 's1', text: 'third', idempotencyKey: 'third' });
  assert.deepEqual((await h.scheduler.status('s1')).queued.map(item => item.text),
    ['second', 'first', 'third']);

  // "Insert now" pins an entry to the head. The user cannot drag anything above
  // it, so the response reports where the entry really landed instead of
  // echoing back the position that was asked for.
  await h.scheduler.insertQueued('s1', first.entry.id, { actor: 'test' });
  const moved = await h.scheduler.reorderQueued('s1', second.entry.id, { toIndex: 0 });
  assert.equal(moved.ok, true);
  assert.deepEqual(moved.schedule.queued.map(item => item.text), ['first', 'second', 'third']);
  assert.equal(moved.reordered.to, 1);
});

test('reorder refuses an entry that is already executing and one the user never staged', async t => {
  const h = fixture(t);
  const active = await h.scheduler.admit({
    sessionId: 's1', text: 'active', idempotencyKey: 'active',
  });
  const item = await claimOne(h);
  await startClaim(h, item);
  const staged = await h.scheduler.admit({
    sessionId: 's1', text: 'staged', idempotencyKey: 'staged',
  });

  assert.equal((await h.scheduler.reorderQueued('s1', active.entry.id, { toIndex: 0 })).code,
    'queued_entry_already_claimed');
  assert.equal((await h.scheduler.reorderQueued('s1', 'no-such-entry')).code,
    'queued_entry_not_found');
  // Another session's staged message is not this queue's to move.
  assert.equal((await h.scheduler.reorderQueued('s2', staged.entry.id, { toIndex: 0 })).code,
    'queued_entry_not_found');
  assert.equal((await h.scheduler.status('s1')).active.entryId, active.entry.id,
    'a rejected reorder leaves the running turn alone');

  // A claimed entry is refused too: the scheduler owns its order from then on.
  await h.scheduler.complete('s1');
  await claimOne(h);
  assert.equal((await h.scheduler.reorderQueued('s1', staged.entry.id, { toIndex: 0 })).code,
    'queued_entry_already_claimed');
});

test('classify W gates normal queued work until classify D completes the active entry', async t => {
  const h = fixture(t);
  await h.scheduler.admit({ sessionId: 's1', text: 'active', idempotencyKey: 'active' });
  await startClaim(h, await claimOne(h));
  // A dispatch-like (non-direct) message admitted while running is queued.
  const dispatched = await h.scheduler.admit({
    sessionId: 's1', text: 'dispatched', source: 'operation', idempotencyKey: 'dispatched',
  });
  assert.equal(dispatched.queued, true);
  await h.scheduler.freeze('s1', 'classify_waiting', { classifyState: 'W' });
  assert.equal(await claimOne(h), null);
  await h.scheduler.complete('s1', { reason: 'classified_complete' });
  const claim = await claimOne(h);
  assert.ok(claim);
  assert.equal(claim.id, dispatched.entry.id);
  const status = await h.scheduler.status('s1');
  assert.equal(status.state, 'starting');
  assert.equal(status.freezeReason, null);
});

test('structured questions and classify errors keep normal FIFO work staged', async t => {
  const structured = fixture(t);
  await structured.scheduler.admit({ sessionId: 's1', text: 'active', idempotencyKey: 'active' });
  await startClaim(structured, await claimOne(structured));
  await structured.scheduler.admit({ sessionId: 's1', text: 'queued', idempotencyKey: 'queued' });
  await structured.scheduler.freeze('s1', 'awaiting_user_input', { requestId: 'question-1' });
  assert.equal(await claimOne(structured), null, 'a requestId question keeps the queue staged');
  assert.equal((await structured.scheduler.status('s1')).freezeReason, 'awaiting_user_input');

  const errored = fixture(t);
  await errored.scheduler.admit({ sessionId: 's1', text: 'active', idempotencyKey: 'active' });
  await startClaim(errored, await claimOne(errored));
  await errored.scheduler.admit({ sessionId: 's1', text: 'queued', idempotencyKey: 'queued' });
  await errored.scheduler.freeze('s1', 'error');
  assert.equal(await claimOne(errored), null, 'an error freeze keeps the queue staged');
});

// ── E at rest: the fault verdict releases the slot, never the FIFO ───────────
// Only classify D drains the FIFO automatically (isTerminalLetter): the queue
// advances on a turn that finished successfully. An E-at-rest queue therefore
// leaves ordinary FIFO work staged — admission still succeeds, but nothing
// starts until direct input, a retry/resume control, an explicit insert_queued,
// or the next D verdict releases it. Direct and control items (CONTROL_KINDS:
// answer/approval/callback/continuation/retry/resume) carry directRun and are
// selected exactly as before — see src/session-work/host.js and
// src/routes/orchestration.js, which always documented D as the sole drain.

async function settleToVerdict(harness, sessionId, classifyState) {
  await harness.scheduler.admit({
    sessionId,
    text: 'first turn',
    idempotencyKey: `${sessionId}-first`,
    options: { taskId: 'task-1' },
  });
  await startClaim(harness, await claimOne(harness, sessionId));
  await harness.scheduler.complete(sessionId, {
    expectedTaskId: 'task-1',
    classifyState,
  });
}

test('an E-at-rest queue does not auto-drain ordinary queued work', async t => {
  const h = fixture(t);
  await h.scheduler.admit({
    sessionId: 's1',
    text: 'active',
    idempotencyKey: 's1-active',
    options: { taskId: 'task-1' },
  });
  await startClaim(h, await claimOne(h, 's1'));
  // A dispatch-like (non-direct) message admitted while running is queued.
  const queued = await h.scheduler.admit({
    sessionId: 's1',
    text: 'staged behind the failing turn',
    source: 'operation',
    idempotencyKey: 's1-queued',
  });
  assert.equal(queued.queued, true);
  await h.scheduler.complete('s1', { expectedTaskId: 'task-1', classifyState: 'E' });
  assert.equal(await claimOne(h, 's1'), null,
    'only a D verdict drains the FIFO automatically');
  // Staged, not dropped: the entry is still pending and still claimable.
  const staged = await h.outbox.list({ sessionId: 's1', states: 'pending' });
  assert.deepEqual(staged.map(item => item.id), [queued.entry.id]);
  // The escape hatch past an E verdict is an explicit insertion, which
  // promotes exactly the selected message.
  h.advance(1);
  const released = await h.scheduler.insertQueued('s1', queued.entry.id, { actor: 'user' });
  assert.equal(released.ok, true);
  const promoted = await claimOne(h, 's1');
  assert.ok(promoted, 'an explicitly inserted message claims past the E verdict');
  assert.equal(promoted.id, queued.entry.id);
});

test('an E-at-rest queue drains a continuation staged before the error verdict', async t => {
  const h = fixture(t);
  await h.scheduler.admit({
    sessionId: 's1',
    text: 'first turn',
    idempotencyKey: 's1-first',
    options: { taskId: 'task-1' },
  });
  await startClaim(h, await claimOne(h, 's1'));
  await h.scheduler.admit({
    sessionId: 's1',
    text: 'typed while the failing turn was still running',
    workKind: 'continuation',
    idempotencyKey: 's1-during-p',
  });
  await h.scheduler.complete('s1', { expectedTaskId: 'task-1', classifyState: 'E' });
  const claim = await claimOne(h, 's1');
  assert.ok(claim, 'a continuation is direct/control work, so the E verdict never gates it');
  assert.equal(claim.payload.message, 'typed while the failing turn was still running');
});

test('direct input typed at E-at-rest runs like any later request', async t => {
  const h = fixture(t);
  await settleToVerdict(h, 's1', 'E');
  const admitted = await h.scheduler.admit({
    sessionId: 's1',
    text: 'next instruction typed after the error',
    workKind: 'continuation',
    idempotencyKey: 's1-after-error',
  });
  assert.equal(admitted.queued, false, 'there is no prior work, so the request starts normally');
  const item = await claimOne(h, 's1');
  assert.ok(item, 'E-at-rest direct input is selectable at once');
  assert.equal(item.payload.message, 'next instruction typed after the error');
});

// The Air task page is a place a human types, but it admits with
// source 'task-shell' rather than 'direct'. Reading only 'direct' as typed made
// the task page's messages selectable in no state but D, so one E verdict parked
// them forever: the user's next instruction sat in the FIFO behind a turn that
// had already failed, with nothing in the UI able to release it. See
// src/session-work/user-input.js.
test('a message typed on the task page is selectable at E-at-rest, unlike machine work', async t => {
  const h = fixture(t);
  await h.scheduler.admit({
    sessionId: 's1',
    text: 'the turn that fails',
    idempotencyKey: 's1-active',
    options: { taskId: 'task-1' },
  });
  await startClaim(h, await claimOne(h, 's1'));
  const typed = await h.scheduler.admit({
    sessionId: 's1',
    text: 'typed on the task page while that turn was still running',
    source: 'task-shell',
    options: { taskId: 'task-1', taskShellReceiptId: 'receipt-1' },
    idempotencyKey: 's1-shell',
  });
  assert.equal(typed.queued, true, 'classify P stages it behind the owned turn');
  const machine = await h.scheduler.admit({
    sessionId: 's1',
    text: 'machine work admitted in the same window',
    source: 'operation',
    idempotencyKey: 's1-machine',
  });
  assert.equal(machine.queued, true);
  await h.scheduler.complete('s1', { expectedTaskId: 'task-1', classifyState: 'E' });
  const claim = await claimOne(h, 's1');
  assert.ok(claim, 'the task page message starts a fresh turn after the E verdict');
  assert.equal(claim.id, typed.entry.id);
  const staged = await h.outbox.list({ sessionId: 's1', states: 'pending' });
  assert.deepEqual(staged.map(item => item.id), [machine.entry.id],
    'machine work admitted the same way is still staged behind the E verdict');
});

test('insert-now can still prioritize an entry after an E verdict', async t => {
  const h = fixture(t);
  await h.scheduler.admit({
    sessionId: 's1',
    text: 'first turn',
    idempotencyKey: 's1-first',
    options: { taskId: 'task-1' },
  });
  await startClaim(h, await claimOne(h, 's1'));
  const stale = await h.scheduler.admit({
    sessionId: 's1',
    text: 'stale queued work',
    workKind: 'continuation',
    idempotencyKey: 's1-stale',
  });
  h.advance(1); // the E verdict lands strictly after the stale admission
  await h.scheduler.complete('s1', { expectedTaskId: 'task-1', classifyState: 'E' });
  const inserted = await h.scheduler.insertQueued('s1', stale.entry.id, { actor: 'user' });
  assert.equal(inserted.ok, true);
  const promoted = await claimOne(h, 's1');
  assert.ok(promoted, 'the selected stale entry is claimable after explicit insertion');
  assert.equal(promoted.id, stale.entry.id,
    'the override is entry-scoped and promotes exactly the selected message');
});

test('a retryable delivery failure leaves E-state work claimable', async t => {
  const h = fixture(t);
  await settleToVerdict(h, 's1', 'E');
  const fresh = await h.scheduler.admit({
    sessionId: 's1',
    text: 'inserted after the error',
    workKind: 'continuation',
    idempotencyKey: 's1-fresh',
  });
  assert.equal(fresh.queued, false, 'post-E input is admitted normally');
  const item = await claimOne(h, 's1');
  assert.ok(item, 'promoted entry claims');
  // Delivery rejected (transient turn-engine veto): outbox lease settles
  // retryable, then the scheduler claim releases for the next tick.
  await h.outbox.fail(item.id, item.leaseToken, 'runChatTurn rejected delivery', { retryable: true });
  h.advance(60_000); // outbox.fail defers availableAt past the retry delay
  const released = await h.scheduler.releaseClaim(item, 'delivery_deferred');
  assert.equal(released.ok, true);
  const retry = await claimOne(h, 's1');
  assert.ok(retry, 'the promoted entry is re-selectable after a retryable failure');
  assert.equal(retry.id, item.id);
});

test('an E-at-rest queue admits an explicit retry control', async t => {
  const h = fixture(t);
  await settleToVerdict(h, 's1', 'E');
  await h.scheduler.admit({
    sessionId: 's1',
    text: 'retry the failed turn',
    workKind: 'retry',
    idempotencyKey: 's1-retry',
  });
  const item = await claimOne(h, 's1');
  assert.ok(item);
  assert.equal(item.payload.workKind, 'retry');
});

test('public queue snapshots contain no cross-request API hold state', async t => {
  const h = fixture(t);
  await settleToVerdict(h, 's1', 'E');
  await h.scheduler.admit({
    sessionId: 's1',
    text: 'later message',
    workKind: 'continuation',
    idempotencyKey: 's1-later',
  });
  const status = await h.scheduler.status('s1');
  assert.equal(status.hold, undefined);
  assert.equal(status.queued.length, 1);
  assert.equal(status.queued[0].held, undefined);
  assert.ok(await claimOne(h, 's1'), 'the later request claims normally');
});

test('a W-at-rest queue keeps ordinary queued work staged past a pending question', async t => {
  const h = fixture(t);
  await settleToVerdict(h, 'slot-1', 'W');
  await h.scheduler.admit({
    sessionId: 'slot-1',
    text: 'queued behind the question',
    source: 'operation',
    idempotencyKey: 'slot-1-queued',
  });
  assert.equal(await claimOne(h, 'slot-1'), null,
    'W must keep waiting for the structured answer; only D drains the FIFO automatically');
});

test('dismissed W question clears durable queue correlation without admitting new work', async t => {
  const h = fixture(t);
  await h.scheduler.admit({ sessionId: 's1', text: 'task', options: { taskId: 'task-1' } });
  const item = await claimOne(h);
  await startClaim(h, item);
  await h.scheduler.complete('s1', { classifyState: 'W', awaitingRequestId: 'old' });
  assert.equal((await h.scheduler.settleUserInput('s1', 'wrong')).ok, false);
  assert.equal((await h.scheduler.settleUserInput('s1', 'old')).ok, true);
  const queue = await h.scheduler.status('s1');
  assert.equal(queue.classifyState, 'D');
  assert.equal(queue.awaitingRequestId, null);
  assert.equal(queue.active, null);
  assert.equal(queue.queued.length, 0);
  assert.equal(queue.lastDecision.action, 'dismiss_user_input');
});

test('invalid resolution rejects with the original UTF-16 action text', async () => {
  const scheduler = createSessionWorkScheduler({ store: { read() {}, mutate() {} } });
  const action = 'unknown\0\ud800';
  await assert.rejects(scheduler.resolve('s', { action }),
    error => error instanceof TypeError && error.message === 'invalid resolution action: ' + action);
});

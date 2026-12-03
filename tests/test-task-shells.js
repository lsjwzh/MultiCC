'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { createTaskShellStore } = require('../src/native/binding').taskShellPorts.store;
const { createTaskShellRuntime } = require('../src/native/binding').taskOrchestration.runtime;
const { MAX_TASKS_PER_DIRECTORY, directoryTaskCount } = require('../src/native/binding').taskShellCapacity;
const { renderLazyContextPrompt, snapshotHistory, verifySnapshot, hash } = require('../src/native/binding').taskShellContext;
const { createTaskShellHost } = require('../src/native/binding').taskShellHost;
const { hostTaskShellNotifications, taskDisplayMessages: displayMessages, taskDisplayTask: displayTask } = require('../src/native/binding').getNative();

const { fixture } = require('./helpers/task-shell');
const input = (key, taskId = null, extra = {}) => ({ clientMsgId: key, taskId, intent: 'work', text: key, ...extra });

test('task shell host notifications publish workspace state and separation frames', () => {
  const effects = [];
  const workspace = { publishSessionView(id) {
    assert.equal(this, workspace);
    effects.push(['workspace', id]);
  } };
  const { onStateTargetChanged, onSeparationChanged } = hostTaskShellNotifications({
    workspace, broadcast: (...args) => effects.push(args),
  });
  onStateTargetChanged('s1');
  onSeparationChanged('s2');
  assert.deepEqual(effects, [['workspace', 's1'], ['s2', { type: 'task_separation_updated' }]]);
});

test('task-first creation allows 1024 tasks per directory, then rejects only that directory', async t => {
  const f = fixture(t, { getDirectory: id => id === 'd1' || id === 'd2' ? { id } : null });
  f.store.transaction(() => {
    for (let i = 0; i < MAX_TASKS_PER_DIRECTORY - 1; i++) {
      f.store.set('task', `tsk_seed_${i}`, { id: `tsk_seed_${i}`, dirId: 'd1' });
    }
  });
  assert.equal(directoryTaskCount(f.store, 'd1'), 1023);
  const last = await f.runtime.createStandalone({ dirId: 'd1', title: 'Allowed task', clientMsgId: 'create-1024' });
  assert.equal(last.ok, true);
  assert.equal(directoryTaskCount(f.store, 'd1'), 1024);
  await assert.rejects(f.runtime.createStandalone({ dirId: 'd1', title: 'Overflow task', clientMsgId: 'create-1025' }),
    { code: 'task_shell_task_limit', status: 409 });
  assert.equal(directoryTaskCount(f.store, 'd1'), 1024);
  assert.equal((await f.runtime.createStandalone({ dirId: 'd2', title: 'Other directory', clientMsgId: 'create-other' })).ok, true);
});

test('a full directory waits for safe eviction before reserving a new task', async t => {
  let f;
  const evictions = [];
  f = fixture(t, { getDirectory: id => id === 'd1' ? { id } : null,
    evictTaskForCapacity: async (dirId, listTasks, atCapacity) => {
      evictions.push(dirId);
      assert.equal(atCapacity(), true);
      assert.equal(listTasks().length, MAX_TASKS_PER_DIRECTORY);
      f.store.remove('task', 'tsk_old');
    } });
  f.store.transaction(() => {
    for (let i = 0; i < MAX_TASKS_PER_DIRECTORY; i++) {
      f.store.set('task', i === 0 ? 'tsk_old' : `tsk_seed_${i}`,
        { id: i === 0 ? 'tsk_old' : `tsk_seed_${i}`, dirId: 'd1' });
    }
  });
  const created = await f.runtime.createStandalone({ dirId: 'd1', title: 'After eviction', clientMsgId: 'create-after-evict' });
  assert.equal(created.ok, true);
  assert.deepEqual(evictions, ['d1']);
  assert.equal(f.store.get('task', 'tsk_old'), null);
  assert.equal(directoryTaskCount(f.store, 'd1'), MAX_TASKS_PER_DIRECTORY);
});

test('legacy task resolution also evicts at the limit without evicting its current source', async t => {
  let f;
  const excluded = [];
  f = fixture(t, { evictTaskForCapacity: async (_dirId, _list, _full, ids) => {
    excluded.push(...ids);
    f.store.remove('task', 'tsk_old');
  } });
  const source = f.runtime.adopt(f.a.id, 'a');
  f.store.transaction(() => {
    for (let i = 1; i < MAX_TASKS_PER_DIRECTORY; i++) {
      const id = i === 1 ? 'tsk_old' : `tsk_seed_${i}`;
      f.store.set('task', id, { id, dirId: 'd1' });
    }
  });
  const task = await f.runtime.resolveTask(f.a.id, { taskId: 'tsk_new' });
  assert.equal(task.id, 'tsk_new');
  assert.ok(excluded.includes(source.id));
  assert.ok(f.store.get('task', source.id));
  assert.equal(directoryTaskCount(f.store, 'd1'), MAX_TASKS_PER_DIRECTORY);
});

test('invalid full-directory requests never evict a task before validation', async t => {
  let evictions = 0;
  const f = fixture(t, { evictTaskForCapacity: async () => { evictions += 1; } });
  f.runtime.adopt(f.a.id, 'a');
  f.store.transaction(() => {
    for (let i = 1; i < MAX_TASKS_PER_DIRECTORY; i++) {
      const id = `tsk_seed_${i}`;
      f.store.set('task', id, { id, dirId: 'd1' });
    }
  });
  await assert.rejects(f.runtime.resolveTask(f.a.id, { taskId: 'bad id' }), { code: 'invalid_input' });
  await assert.rejects(f.runtime.sendExplicit(f.a.id, input('invalid-target'), { taskId: 'bad id' }), { code: 'invalid_input' });
  await assert.rejects(f.runtime.sendExplicit(f.a.id, input('invalid-context', null,
    { contextTaskIds: ['tsk_missing'] }), { taskId: 'tsk_new' }), { code: 'context_requires_new_task' });
  await assert.rejects(f.runtime.send(f.a.id, input('invalid-reference', null,
    { newTask: true, contextTaskIds: ['tsk_missing'] })), { code: 'task_not_found' });
  assert.equal(evictions, 0);
  assert.equal(directoryTaskCount(f.store, 'd1'), MAX_TASKS_PER_DIRECTORY);
});

test('a valid new-work message evicts only after admission validation', async t => {
  let f, evictions = 0;
  f = fixture(t, { evictTaskForCapacity: async () => {
    evictions += 1;
    f.store.remove('task', 'tsk_old');
  } });
  const source = f.runtime.adopt(f.a.id, 'a');
  f.store.transaction(() => {
    for (let i = 1; i < MAX_TASKS_PER_DIRECTORY; i++) {
      const id = i === 1 ? 'tsk_old' : `tsk_seed_${i}`;
      f.store.set('task', id, { id, dirId: 'd1' });
    }
  });
  const sent = await f.runtime.send(f.a.id, input('valid-new-work', null, { newTask: true }));
  assert.equal(sent.ok, true);
  assert.notEqual(sent.taskId, source.id);
  assert.ok(f.store.get('task', source.id));
  assert.equal(evictions, 1);
  assert.equal(directoryTaskCount(f.store, 'd1'), MAX_TASKS_PER_DIRECTORY);
});

test('task-shell display attribution uses the registry code and preserves source tasks', () => {
  const tasks = new Map([
    ['tsk-current', { id: 'tsk-current', title: '当前任务完整名称' }],
    ['tsk-source', { id: 'tsk-source', title: '来源任务完整名称' }],
  ]);
  const codeFor = id => id === 'tsk-source' ? 'S0UR' : 'CURR';
  assert.equal(displayTask(tasks.get('tsk-current'), codeFor).taskShortCode, 'CURR');
  assert.deepEqual(displayMessages([
    { id: 'u1', role: 'user', content: '当前输入' },
    { id: 'a1', role: 'assistant', content: '来源结论', taskId: 'tsk-source' },
  ], tasks.get('tsk-current'), { getTask: id => tasks.get(id), codeFor }), [
    { id: 'u1', role: 'user', content: '当前输入', taskId: 'tsk-current', taskName: '当前任务完整名称', taskShortCode: 'CURR' },
    { id: 'a1', role: 'assistant', content: '来源结论', taskId: 'tsk-source', taskName: '来源任务完整名称', taskShortCode: 'S0UR' },
  ]);
});

test('R01 R02: idle and occupied work both continue the server-authoritative current task', async t => {
  const f = fixture(t);
  const first = await f.runtime.send(f.a.id, input('first'));
  const queued = await f.runtime.send(f.a.id, input('parallel', first.taskId));
  assert.equal(queued.taskId, first.taskId);
  assert.equal(queued.decision, 'queued');
  assert.equal(f.sends.at(-1).opts.originContinue, true);
  f.statuses.set(first.sessionId, { busy: false });
  const continued = await f.runtime.send(f.a.id, input('continue'));
  assert.equal(continued.taskId, first.taskId);
  assert.equal(f.sends.at(-1).opts.originContinue, true, 'at-rest continuation must resume an E/W scheduler rather than park behind it');
  assert.equal(f.creations.length, 1);
});

test('任务消息取得入队回执时提交输入游标，模型路由交给队列处理', async t => {
  const f = fixture(t, { getDirectory: id => id === 'd1' ? { id } : null,
    send: async () => ({ ok: true, queued: true }) });
  const created = await f.runtime.createStandalone({ dirId: 'd1', title: 'Simple work', cli: 'codex', clientMsgId: 'create-simple' });
  const result = await f.runtime.sendExplicit(created.shellId, input('simple-work'), { taskId: created.taskId, taskStart: true });
  assert.equal(result.ok, true);
  assert.equal(f.store.get('receipt', result.receiptId).status, 'accepted');
  assert.equal(f.runtime.view(created.shellId).currentTaskId, created.taskId);
  assert.equal(f.statuses.has(created.sessionId), false, '回执不要求执行器已经启动');
});

test('cross-shell links are read-only references; input remains owned by its source shell', async t => {
  const f = fixture(t);
  const first = await f.runtime.send(f.a.id, input('first'));
  f.runtime.link(f.b.id, first.taskId);
  f.statuses.clear();
  await assert.rejects(f.runtime.sendExplicit(f.b.id, input('other'), { taskId: first.taskId }), { code: 'task_owner_mismatch' });
  const [a, repeat] = await Promise.all([f.runtime.send(f.a.id, input('same-key', first.taskId)), f.runtime.send(f.a.id, input('same-key', first.taskId))]);
  assert.deepEqual(a, repeat); assert.equal(f.sends.length, 2);
  await assert.rejects(f.runtime.send(f.a.id, input('same-key', first.taskId, { text: 'different' })), { code: 'idempotency_conflict' });
});

test('C01 C02: immutable completed exchanges, provenance and tools; no active or failed output', () => {
  const history = [
    { id: 'u1', role: 'user', content: 'goal', turnId: 't1' },
    { id: 'a1', role: 'assistant', content: 'evidence', turnId: 't1', tools: [{ name: 'Read', result: 'proof' }] },
    { id: 'u2', role: 'user', content: 'live', turnId: 't2' },
    { id: 'a2', role: 'assistant', content: 'half', turnId: 't2', _interim: true },
    { id: 'a3', role: 'assistant', content: 'failed', turnId: 't2', partial: true },
  ];
  const snapshot = snapshotHistory('task1', history, { activeTurnId: 't2' });
  assert.deepEqual(snapshot.messages.map(m => m.id), ['u1', 'a1']);
  assert.equal(snapshot.messages[1].tools[0].result, 'proof');
  history[1].content = 'mutated';
  assert.equal(snapshot.messages[1].content, 'evidence');
  assert.equal(snapshot.hash.length, 64);
  assert.equal(verifySnapshot(snapshot, snapshot.hash), true);
  assert.equal(verifySnapshot({ ...snapshot, messages: [] }, snapshot.hash), false);
});

test('long history supplies only a bounded snapshot to the cold-start seed', t => {
  const { createChatHistoryService } = require('../src/native/binding').chatHistoryService;
  const f = fixture(t);
  const task = f.runtime.adopt(f.a.id, 'a');
  f.store.set('task', task.id, { ...task, adopted: false });
  const pair = (id, content, fields = {}) => [
    { id: 'u' + id, turnId: id, role: 'user', content: 'request', ...fields },
    { id: 'a' + id, turnId: id, role: 'assistant', content, ...fields },
  ];
  const old = Array.from({ length: 620 }, (_, i) => pair('old' + i, 'old result')).flat();
  const oversized = pair('large', '测'.repeat(12_000));
  const recent = pair('recent', 'most recent completed reply');
  const history = [...old, ...oversized, ...recent,
    ...pair('other', 'different task', { taskId: 'tsk_other' }),
    ...pair('live', 'current reply'),
    ...pair('partial', 'unfinished reply', { partial: true })];
  const service = createChatHistoryService({
    history: { readOwned: () => history, read: () => history, write() {}, deleteSession() {}, hasPersistedDelivery() { return false; } },
    idFactory: () => 'unused-id',
  });

  // Fail directly on the old boundary while allowing small metadata/snapshots.
  const stringify = JSON.stringify;
  const restore = t.mock.method(JSON, 'stringify', (value, ...args) => {
    const rows = value?.history ?? value;
    assert.ok(!Array.isArray(rows) || rows.length < old.length, 'full history serialization');
    return stringify(value, ...args);
  });
  try {
    const snapshot = service.taskContextSnapshot(f.a.id, task.id, 'live');
    assert.deepEqual(snapshot.messages.map(row => row.id), ['urecent', 'arecent']);
    assert.equal(snapshot.omittedExchanges, 621);
    assert.equal(verifySnapshot(snapshot, snapshot.hash), true);
    assert.deepEqual(snapshotHistory(task.id, history, { activeTurnId: 'live' }), snapshot);
    const seed = f.store.shellContextSeed(task.id, true, '', snapshot);
    assert.match(seed, /most recent completed reply/);
    assert.doesNotMatch(seed, /current reply|unfinished reply|old result/);
    assert.ok(Buffer.byteLength(seed) < 12_000);
  } finally {
    restore.mock.restore();
  }
});

test('lazy context prompt distinguishes task attribution from execution ownership', () => {
  const prompt = renderLazyContextPrompt('tsk_current');
  assert.match(prompt, /get_task_context/);
  assert.match(prompt, /do not guess missing context/);
  assert.match(prompt, /Task ownership and the executing session are independent/);
  assert.match(prompt, /tsk_current/);
});

test('graph context sources are receipted and surface in the reference trace', async t => {
  const graphPort = taskId => (taskId === 'tsk_graph'
    ? {
      text: '[任务图谱上下文｜按图谱邻接注入，预算 ~1200 tokens] 当前任务 x\n[任务图谱上下文结束]\n',
      sources: [
        { taskId: 'tsk_parent', taskName: '父任务', kind: 'parent', excerpt: '· 父任务 父任务', estimatedTokens: 12 },
        { taskId: 'tsk_parent', taskName: '父任务', kind: 'memory', excerpt: '  父任务记忆（节选）：接口已对齐', estimatedTokens: 30 },
      ],
    }
    : null);
  const f = fixture(t, { taskGraphContext: graphPort });
  const delivered = await f.runtime.sendExplicit(f.a.id, input('graph-first'), { taskId: 'tsk_graph', taskStart: true });
  // 首轮注入：图谱文本进 taskContextSeed，来源落 receipt。
  assert.equal(f.sends.at(-1).opts.taskContextSeed, ''); // admission has not sent context
  const plan = f.runtime.prepareContext(delivered.sessionId, { receiptId: delivered.receiptId, turnId: 'native1', isFirstTurn: true });
  assert.match(plan.text, /接口已对齐/);
  f.runtime.contextSent(delivered.sessionId, delivered.receiptId, 'native1');
  const summary = f.runtime.contextTrace(delivered.sessionId, delivered.receiptId);
  const modes = summary.sources.filter(s => s.mode.startsWith('graph:')).map(source => source.mode);
  assert.deepEqual(modes.sort(), ['graph:memory', 'graph:parent']);
  assert.deepEqual(summary.sources.filter(s => s.mode.startsWith('graph:')).map(source => source.taskId), ['tsk_parent', 'tsk_parent']);
  assert.ok(summary.sources.every(source => !('excerpt' in source)), '摘要态不携带节选');
  // detail 态（点开「查看引用内容」）带回实际注入的节选。
  const detail = f.runtime.contextTrace(delivered.sessionId, delivered.receiptId, { includeMessages: true });
  assert.match(detail.sources.find(s => s.mode === 'graph:memory').excerpt, /接口已对齐/);
  assert.equal(detail.sources.find(s => s.mode === 'graph:memory').taskName, '父任务');
});

test('C03 C04: explicitly selected contexts are frozen; unfinished dependencies cannot run', async t => {
  const f = fixture(t);
  const a = await f.runtime.send(f.a.id, input('one'));
  const b = await f.runtime.send(f.a.id, input('two', null, { newTask: true }));
  for (const r of [a, b]) {
    const task = f.store.get('task', r.taskId);
    f.histories.set(task.sessionId, [{ id: 'u-' + r.taskId, role: 'user', content: 'question' }, { id: 'a-' + r.taskId, role: 'assistant', content: r.taskId }]);
  }
  await assert.rejects(f.runtime.send(f.a.id, input('dependent', null, { dependsOn: [a.taskId] })), { code: 'dependency_not_ready' });
  f.statuses.clear();
  const c = await f.runtime.send(f.a.id, input('three', null, { newTask: true, contextTaskIds: [a.taskId, b.taskId] }));
  const task = f.store.get('task', c.taskId);
  assert.equal(task.snapshotIds.length, 2);
  const plan = f.runtime.prepareContext(c.sessionId, { receiptId: c.receiptId, turnId: 'import1', isFirstTurn: true });
  assert.ok(plan.text.includes(a.taskId));
  assert.ok(plan.text.includes(b.taskId));
  f.runtime.contextSent(c.sessionId, c.receiptId, 'import1');
  const trace = f.runtime.contextTrace(c.sessionId, c.receiptId);
  assert.deepEqual(trace.sources.filter(s => s.mode === 'imported').map(source => source.mode), ['imported', 'imported']);
  assert.deepEqual(new Set(trace.sources.filter(s => s.mode === 'imported').map(source => source.taskId)), new Set([a.taskId, b.taskId]));
  assert.equal(task.parentTaskId, null);
});

test('I01 I02: controls target exact turn/question; competing answers conflict, never fork', async t => {
  const f = fixture(t);
  const a = await f.runtime.send(f.a.id, input('one'));
  f.runtime.link(f.b.id, a.taskId);
  const task = f.store.get('task', a.taskId);
  f.statuses.set(task.sessionId, { busy: true, turnId: 'turn1', pending: { taskId: a.taskId, requestId: 'q1', turnId: 'turn1', question: 'Choose' } });
  await assert.rejects(f.runtime.send(f.a.id, input('stale', a.taskId, { intent: 'answer', requestId: 'old', turnId: 'turn1' })), { code: 'stale_control' });
  const answer = await f.runtime.send(f.a.id, input('answer', a.taskId, { intent: 'answer', requestId: 'q1', turnId: 'turn1' }));
  assert.equal(answer.taskId, a.taskId);
  await assert.rejects(f.runtime.send(f.b.id, input('different-answer', a.taskId, { intent: 'answer', requestId: 'q1', turnId: 'turn1' })), { code: 'answer_already_reserved' });
  assert.equal(f.creations.length, 1);
  await assert.rejects(f.runtime.send(f.a.id, input('cancel', a.taskId, { intent: 'cancel', turnId: 'old' })), { code: 'stale_control' });
});

test('a rejected answer releases its reservation so the question can still be answered', async t => {
  let reject = true;
  const f = fixture(t, { send: async (_id, _text, opts) => {
    if (opts.userInputRequestId && reject) return { ok: false, code: 'stale_control' };
    return { ok: true };
  } });
  const a = await f.runtime.send(f.a.id, input('one'));
  const task = f.store.get('task', a.taskId);
  f.statuses.set(task.sessionId, { busy: true, turnId: 'turn1', pending: { taskId: a.taskId, requestId: 'q1', turnId: 'turn1', question: 'Choose' } });
  await assert.rejects(f.runtime.send(f.a.id, input('first-click', a.taskId, { intent: 'answer', requestId: 'q1', turnId: 'turn1' })), { code: 'stale_control' });
  assert.equal(f.store.get('answer', `${a.taskId}:q1`) ?? null, null);
  // A reservation leaked by an older build (receipt rejected, key kept) heals too.
  const rejected = f.store.list('receipt').find(r => r.payload.clientMsgId === 'first-click');
  f.store.set('answer', `${a.taskId}:q1`, { receiptId: rejected.id });
  reject = false;
  const retry = await f.runtime.send(f.a.id, input('second-click', a.taskId, { intent: 'answer', requestId: 'q1', turnId: 'turn1' }));
  assert.equal(retry.taskId, a.taskId);
});

test('a supervisor answer keeps its trusted origin through the durable shell receipt', async t => {
  const f = fixture(t);
  const first = await f.runtime.send(f.a.id, input('one'));
  const task = f.store.get('task', first.taskId);
  const pending = { taskId: first.taskId, requestId: 'q-auto', turnId: 'turn-auto', question: 'Choose' };
  f.statuses.set(task.sessionId, { busy: true, turnId: pending.turnId, pending });
  const request = input('auto-answer', first.taskId,
    { intent: 'answer', requestId: pending.requestId, turnId: pending.turnId });
  const answer = await f.runtime.send(f.a.id, request, { supervisorAnswer: true });
  const receipt = f.store.get('receipt', answer.receiptId);
  assert.equal(receipt.supervisorAnswer, true);
  const opts = f.sends.at(-1).opts;
  assert.equal(opts.userInputRequestId, pending.requestId);
  assert.equal(opts.unattendedSystem, true);
  assert.equal(opts.unattendedRecovery, true);
  assert.equal(opts.system, true);
  const policy = require('../src/native/binding').unattendedHost.kernel.decideTurnEnd({
    state: { status: 'active' }, kind: 'user_input', source: 'task-shell', options: opts,
  });
  assert.notEqual(policy.queueInput, true, 'automatic answer must not become ordinary queued work');
  await assert.rejects(f.runtime.send(f.a.id, request), { code: 'idempotency_conflict' });
  const other = { ...pending, requestId: 'q-user' };
  f.statuses.set(task.sessionId, { busy: true, turnId: other.turnId, pending: other });
  await f.runtime.send(f.a.id, input('user-answer', first.taskId, {
    intent: 'answer', requestId: other.requestId, turnId: other.turnId,
    unattendedSystem: true, supervisorAnswer: true,
  }));
  assert.equal(f.sends.at(-1).opts.unattendedSystem, undefined,
    'client-supplied receipt fields cannot claim the trusted supervisor origin');
});

test('a supervisor answer retains its origin after a failed delivery and receipt retry', async t => {
  let reject = true;
  const seen = [];
  const f = fixture(t, { send: async (_id, _text, opts) => {
    if (!opts.userInputRequestId) return { ok: true };
    seen.push(opts);
    return reject ? { ok: false, code: 'temporary_failure' } : { ok: true };
  } });
  const first = await f.runtime.send(f.a.id, input('one'));
  const task = f.store.get('task', first.taskId);
  const pending = { taskId: first.taskId, requestId: 'q-retry', turnId: 'turn-retry' };
  f.statuses.set(task.sessionId, { busy: true, turnId: pending.turnId, pending });
  await assert.rejects(f.runtime.send(f.a.id, input('auto-retry', first.taskId,
    { intent: 'answer', requestId: pending.requestId, turnId: pending.turnId }),
  { supervisorAnswer: true }), { code: 'temporary_failure' });
  const receipt = f.store.list('receipt').find(row => row.payload.clientMsgId === 'auto-retry');
  assert.equal(receipt.supervisorAnswer, true);
  reject = false;
  await f.runtime.retry(f.a.id, receipt.id);
  assert.equal(seen.length, 2);
  for (const options of seen) {
    assert.equal(options.unattendedSystem, true);
    assert.equal(options.userInputRequestId, pending.requestId);
    assert.equal(options.idempotencyKey, receipt.id);
  }
});

test('F01 F03: creation failure and restart retain target and error; same-key retry repairs', async t => {
  let fail = true;
  const f = fixture(t, { createExecution: async task => {
    if (fail) throw new Error('worktree disk full');
    return { ok: true, baseline: { commit: 'abc' } };
  } });
  await assert.rejects(f.runtime.send(f.a.id, input('one')), /worktree disk full/);
  const before = f.store.list('receipt')[0];
  assert.equal(before.error.message, 'worktree disk full');
  const reopened = createTaskShellStore(f.file);
  const runtime = createTaskShellRuntime({ ...f.ports, store: reopened });
  fail = false;
  const result = await runtime.send(f.a.id, input('one'));
  assert.equal(result.taskId, before.taskId);
  assert.equal(reopened.list('task').length, 1);
  reopened.close();
});

test('S01 S02 S03: project boundary and detach preserve tasks', async t => {
  const f = fixture(t);
  const first = await f.runtime.send(f.a.id, input('one'));
  const other = f.runtime.open('other');
  assert.throws(() => f.runtime.link(other.id, first.taskId), { code: 'project_mismatch' });
  f.runtime.link(f.b.id, first.taskId);
  f.runtime.remove(f.a.id);
  assert.ok(f.store.get('task', first.taskId));
  assert.equal(f.runtime.view(f.b.id).tasks.length, 1);
});

test('I03: unmanaged delivery is rejected; original-task host continuations and validated receipts pass', async t => {
  const f = fixture(t), first = await f.runtime.send(f.a.id, input('work'));
  assert.equal(f.runtime.guardAdmission(first.sessionId, 'bypass', {}).code, 'task_shell_route_required');
  assert.equal(f.runtime.guardAdmission(first.sessionId, 'bypass', { taskId: 'another', originContinue: true }).code, 'task_identity_mismatch');
  const options = { originContinue: true };
  assert.equal(f.runtime.guardAdmission(first.sessionId, 'callback', options), null);
  assert.equal(options.taskId, first.taskId);
  const delivered = f.sends[0];
  assert.equal(f.runtime.guardAdmission(first.sessionId, delivered.text, delivered.opts), null);
  assert.equal(f.runtime.guardAdmission(first.sessionId, 'modified', delivered.opts).code, 'task_shell_route_required');
});

test('a durable scheduled message is admitted to a shell-owned session and bound to its task', async t => {
  const f = fixture(t), first = await f.runtime.send(f.a.id, input('work'));
  const scheduledOpts = { scheduledMessageId: `wait:scheduled:${first.taskId}` };
  assert.equal(f.runtime.guardAdmission(first.sessionId, '到点后的追问', scheduledOpts), null,
    'scheduled future work must not dead-letter with task_shell_route_required');
  assert.equal(scheduledOpts.taskId, first.taskId,
    'the timer-delivered message must be attributed to the owned task');
  assert.equal(f.runtime.guardAdmission(first.sessionId, 'live bypass', {}).code, 'task_shell_route_required',
    'a live client message without a shell receipt stays rejected');
});

test('a hook/trigger injection is admitted to a shell-owned session and bound to its task', async t => {
  const f = fixture(t), first = await f.runtime.send(f.a.id, input('work'));
  const triggerOpts = { originTrigger: true };
  assert.equal(f.runtime.guardAdmission(first.sessionId, '钩子注入的指令', triggerOpts), null,
    'a hook prompt must not be dropped with task_shell_route_required');
  assert.equal(triggerOpts.taskId, first.taskId);
  assert.equal(f.runtime.guardAdmission(first.sessionId, 'forged', { originTrigger: 'true' }).code, 'task_shell_route_required',
    'only the host boolean counts');
});

test('F02: lost acceptance uses the same downstream idempotency key across restart', async t => {
  const accepted = new Set(), attempts = [];
  let lost = true;
  const f = fixture(t, { send: async (_id, _text, opts) => {
    attempts.push(opts.idempotencyKey); accepted.add(opts.idempotencyKey);
    if (lost) throw new Error('acceptance response lost');
    return { ok: true };
  } });
  await assert.rejects(f.runtime.send(f.a.id, input('work')), /acceptance response lost/);
  const receipt = f.store.list('receipt')[0]; lost = false;
  const restarted = createTaskShellRuntime(f.ports);
  const result = await restarted.retry(f.a.id, receipt.id);
  assert.equal(result.taskId, receipt.taskId);
  assert.equal(accepted.size, 1); assert.equal(attempts.length, 2);
  assert.equal(f.creations.length, 1);
});

test('reserved answer blocks a simultaneous different answer before asynchronous delivery', async t => {
  const f = fixture(t), task = await f.runtime.send(f.a.id, input('work'));
  f.runtime.link(f.b.id, task.taskId);
  f.statuses.set(task.sessionId, { busy: true, turnId: 't1', pending: { requestId: 'q1', taskId: task.taskId, turnId: 't1' } });
  const answers = await Promise.allSettled([
    f.runtime.send(f.a.id, input('yes', task.taskId, { intent: 'answer', turnId: 't1', requestId: 'q1' })),
    f.runtime.send(f.b.id, input('no', task.taskId, { intent: 'answer', turnId: 't1', requestId: 'q1' })),
  ]);
  assert.equal(answers.filter(r => r.status === 'fulfilled').length, 1);
  assert.equal(answers.find(r => r.status === 'rejected').reason.code, 'answer_already_reserved');
});

test('bounded concurrent work retains a capacity-rejected receipt for same-target retry', async t => {
  const f = fixture(t, { maxConcurrent: 2 });
  await f.runtime.send(f.a.id, input('one'));
  await f.runtime.send(f.a.id, input('two', null, { newTask: true }));
  await assert.rejects(f.runtime.send(f.a.id, input('three', null, { newTask: true })), { code: 'task_shell_capacity' });
  const receipt = f.store.list('receipt').find(r => r.payload.text === 'three');
  assert.equal(f.creations.length, 2);
  f.statuses.clear();
  const retried = await f.runtime.retry(f.a.id, receipt.id);
  assert.equal(retried.taskId, receipt.taskId);
  assert.equal(f.creations.length, 3);
});

test('missing experiment state blocks native writes only for experiment-owned execution IDs', t => {
  const f = fixture(t);
  const previous = process.env.MULTICC_TASK_SHELLS;
  delete process.env.MULTICC_TASK_SHELLS;
  t.after(() => { if (previous === undefined) delete process.env.MULTICC_TASK_SHELLS; else process.env.MULTICC_TASK_SHELLS = previous; });
  const sid = 'task-1234567890abcdef1234567890abcdef';
  f.records.set(sid, { taskBoundTaskId: 'tsk_1234567890abcdef1234567890abcdef' });
  const host = createTaskShellHost({ file: f.file + '.missing', records: f.records });
  assert.equal(host.guardAdmission(sid, 'bypass', {}).code, 'task_shell_state_unavailable');
  assert.ok(host.owns(sid));
  assert.equal(host.guardAdmission('a', 'ordinary', {}), null);
  assert.throws(() => host.contextSeed(sid, '', true), { code: 'task_shell_state_unavailable' });
  host.close();
});

test('adoption preserves native identity/history and continues through a receipt without a new execution', async t => {
  const f = fixture(t);
  f.records.get('a').cli = 'zcode';
  f.records.get('a').cliSessionId = 'sess_real_native';
  f.histories.set('a', [
    { id: 'u1', role: 'user', content: 'old question', taskId: 'tsk_old', taskName: '真实历史任务' },
    { id: 'a1', role: 'assistant', content: 'old result', taskId: 'tsk_old', taskName: '真实历史任务' },
  ]);
  const before = structuredClone({ record: f.records.get('a'), history: f.histories.get('a') });
  const task = f.runtime.adopt(f.a.id, 'a');
  assert.equal(task.id, 'tsk_old');
  assert.equal(task.title, '真实历史任务');
  assert.equal(task.sessionId, 'a');
  assert.equal(f.runtime.adopt(f.a.id, 'a').id, task.id);
  assert.equal(f.runtime.view(f.a.id).defaultTaskId, task.id);
  const sent = await f.runtime.send(f.a.id, input('continue-old', task.id));
  assert.equal(sent.sessionId, 'a');
  assert.equal(sent.decision, 'continue');
  assert.equal(f.creations.length, 0);
  assert.equal(f.sends[0].opts.taskShellReceiptId, sent.receiptId);
  assert.deepEqual({ record: f.records.get('a'), history: f.histories.get('a') }, before);
  const queued = await f.runtime.send(f.a.id, input('additional-work', task.id));
  assert.equal(queued.decision, 'queued');
  assert.equal(queued.sessionId, 'a');
  assert.equal(f.creations.length, 0);
});

test('trusted task delivery auto-locates by task id or creates that exact task identity', async t => {
  const boardTasks = {
    'tsk-routed': { id: 'tsk-routed', title: '路由任务标题' },
  };
  const f = fixture(t, { getTask: id => boardTasks[id] || null });
  f.runtime.adopt(f.a.id, 'a');
  const result = await f.runtime.sendExplicit(f.a.id, input('routed-message'), {
    taskId: 'tsk-routed', taskStart: true, taskSource: 'router-tool', taskText: '完整任务信息',
  });
  assert.equal(result.taskId, 'tsk-routed');
  assert.equal(f.runtime.view(f.a.id).currentTaskId, 'tsk-routed');
  assert.equal(f.store.get('task', 'tsk-routed').title, '路由任务标题');
  assert.equal(f.creations.at(-1).task.id, 'tsk-routed');
  assert.equal(f.sends.at(-1).opts.taskShellAutoClassify, false);
  assert.equal(f.sends.at(-1).opts.taskSource, 'task-shell');
  assert.equal(f.sends.at(-1).opts.taskText, '完整任务信息');
  assert.equal(f.runtime.locateOrCreate(f.b.id, {
    taskId: 'tsk-routed', taskText: '不会覆盖任务板标题',
  }).sessionId, result.sessionId);
});

test('task deep links resolve the exact task and make it the shell focus', async t => {
  const boardTasks = {
    'tsk-linked': { id: 'tsk-linked', title: '链接指定任务' },
  };
  const f = fixture(t, { getTask: id => boardTasks[id] || null });
  const adopted = f.runtime.adopt(f.a.id, 'a');
  assert.notEqual(adopted.id, 'tsk-linked');
  const resolved = await f.runtime.resolveTask(f.a.id, { taskId: 'tsk-linked' });
  assert.equal(resolved.id, 'tsk-linked');
  assert.equal(resolved.title, '链接指定任务');
  assert.equal(f.runtime.view(f.a.id).currentTaskId, 'tsk-linked');
  assert.equal((await f.runtime.detail(f.a.id, 'tsk-linked')).task.id, 'tsk-linked');
});

test('current task advances only through explicit new work or settled attribution', async t => {
  const f = fixture(t);
  const first = await f.runtime.send(f.a.id, input('first'));
  f.statuses.set(first.sessionId, { busy: false });
  const second = await f.runtime.send(f.a.id, input('second', null, { newTask: true }));
  assert.notEqual(second.taskId, first.taskId);
  assert.equal(f.runtime.view(f.a.id).currentTaskId, second.taskId);
  const assignee = { assigneeEmployeeId: 'emp_0000000000000001',
    assigneeSnapshot: { name: '质检' },
    employeeRoleBinding: { name: '质检', prompt: '核对证据', employeeId: 'emp_0000000000000001', locked: true } };
  f.store.set('task', second.taskId, { ...f.store.get('task', second.taskId), ...assignee });
  f.runtime.roles.update(second.taskId, { expectedVersion: 0, clientMsgId: 'attribution-role',
    bindings: [{ name: '临时', prompt: '记录批次' }] });
  f.histories.set(second.sessionId, [
    { id: 'u-next', role: 'user', content: 'different topic', taskId: 'tsk_classified', turnId: 'turn-next' },
    { id: 'a-next', role: 'assistant', content: 'result', taskId: 'tsk_classified', turnId: 'turn-next' },
  ]);
  const settled = f.runtime.settleAttribution(second.sessionId, second.receiptId, {
    taskId: 'tsk_classified', taskName: 'Classified task', relation: 'new',
    turnId: 'turn-next', anchorMessageId: 'a-next',
  });
  assert.equal(settled.changed, true);
  assert.equal(f.runtime.view(f.a.id).currentTaskId, 'tsk_classified');
  assert.equal(f.store.get('task', 'tsk_classified').snapshotIds.length, 1);
  for (const [field, value] of Object.entries(assignee)) {
    assert.deepEqual(f.store.get('task', 'tsk_classified')[field], value);
  }
  assert.deepEqual(f.runtime.roles.current('tsk_classified').bindings.map(role => role.name), ['质检', '临时']);
});

test('lazy shell context refill returns provenance and clears the displayed token saving', async t => {
  const f = fixture(t);
  const first = await f.runtime.send(f.a.id, input('first'));
  f.histories.set(first.sessionId, [
    { id: 'u1', role: 'user', content: 'old requirement', taskId: first.taskId, turnId: 't1' },
    { id: 'a1', role: 'assistant', content: 'old result', taskId: first.taskId, turnId: 't1' },
  ]);
  f.statuses.set(first.sessionId, { busy: false });
  const second = await f.runtime.send(f.a.id, input('second', null, { newTask: true }));
  assert.doesNotMatch(f.sends.at(-1).opts.taskContextSeed, /old result/,
    'the lazy arm must not preload another task history');
  const before = f.runtime.view(f.a.id).tokenSavings;
  assert.ok(before.estimatedTokens > 0);
  assert.equal(before.contextRefilled, false);
  const refill = f.runtime.refillContext(second.sessionId, { receiptId: second.receiptId });
  assert.deepEqual(refill.task_ids, [first.taskId]);
  assert.match(refill.context, /old result/);
  assert.deepEqual(f.runtime.refillContext(second.sessionId, { receiptId: second.receiptId }), refill,
    'repeated read-only refill must be idempotent');
  const after = f.runtime.view(f.a.id).tokenSavings;
  assert.equal(after.contextRefilled, true);
  assert.equal(after.estimatedTokens, 0);
  assert.equal(after.originalEstimatedTokens, before.estimatedTokens);
  const summary = f.runtime.contextTrace(second.sessionId, second.receiptId);
  assert.equal(summary.currentTask.taskId, second.taskId);
  assert.deepEqual(summary.sources.map(source => [source.taskId, source.mode]), [[first.taskId, 'refilled']]);
  assert.equal(summary.sources[0].messages, undefined, 'the broadcast/history manifest stays metadata-only');
  const detail = f.runtime.contextTrace(second.sessionId, second.receiptId, { includeMessages: true });
  assert.equal(detail.sources[0].messages[1].content, 'old result');
  assert.throws(() => f.runtime.contextTrace(first.sessionId, second.receiptId), { code: 'receipt_not_found' },
    'a trace id remains scoped to its owning execution session');
});

test('adoption preserves a pending question identity and rejects stale controls', async t => {
  const f = fixture(t);
  const pending = { taskId: 'tsk_pending', requestId: 'question1', turnId: 'turn1' };
  f.records.get('a').taskState = { pendingUserInput: pending };
  f.statuses.set('a', { busy: true, turnId: pending.turnId, pending });
  const task = f.runtime.adopt(f.a.id, 'a');
  assert.equal(task.id, pending.taskId);
  await assert.rejects(f.runtime.send(f.a.id, input('old-answer', task.id, { intent: 'answer', requestId: 'old', turnId: 'turn1' })), { code: 'stale_control' });
  const answer = await f.runtime.send(f.a.id, input('answer', task.id, { intent: 'answer', requestId: pending.requestId, turnId: pending.turnId }));
  assert.equal(answer.sessionId, 'a');
  assert.equal(f.creations.length, 0);
  assert.equal(f.runtime.guardAdmission('a', 'old durable message', { receivedAt: task.createdAt - 1 }), null);
  assert.equal(f.runtime.guardAdmission('a', 'new bypass', { receivedAt: task.createdAt + 1 }).code, 'task_shell_route_required');
});

test('missing or zero legacy switch cannot disable the host', t => {
  const f = fixture(t), previous = process.env.MULTICC_TASK_SHELLS;
  t.after(() => { if (previous === undefined) delete process.env.MULTICC_TASK_SHELLS; else process.env.MULTICC_TASK_SHELLS = previous; });
  for (const value of [undefined, '0']) {
    if (value === undefined) delete process.env.MULTICC_TASK_SHELLS; else process.env.MULTICC_TASK_SHELLS = value;
    const host = createTaskShellHost({ file: f.file, records: f.records, loadHistory: id => f.histories.get(id) || [] });
    try { assert.equal(host.open('a').enabled, true); } finally { host.close(); }
  }
});

test('the classifier journal is reachable before any shell resolves and fails safe', async t => {
  let host;
  // after hooks run in registration order; release this second connection first.
  t.after(() => host?.close());
  const f = fixture(t);
  host = createTaskShellHost({ file: f.file, records: f.records,
    loadHistory: id => f.histories.get(id) || [], getChatState: () => null });
  // A verdict about a receipt this host cannot see is not a verdict. It must
  // come back as "nothing happened" rather than throwing inside the classifier.
  assert.deepEqual(await host.recordAttributionDecision('unknown', null, { relation: 'new', taskId: 'tsk_x' }),
    { action: 'none', decision: null });
  assert.deepEqual(host.attributionDecisions().list('missing'), []);
});

test('unattended config survives normalized receipt retry without changing the message key', async t => {
  let fail = true;
  const seen = [];
  const f = fixture(t, { send: async (_id, _text, options) => {
    seen.push(options);
    if (fail) throw new Error('response lost');
    return { ok: true };
  } });
  const unattended = { goal: 'ship it', criteria: ['tests pass'], maxDurationMinutes: 90 };
  await assert.rejects(f.runtime.send(f.a.id, input('goal', null, { unattended })));
  const receipt = f.store.list('receipt')[0];
  fail = false;
  await f.runtime.retry(f.a.id, receipt.id);
  assert.deepEqual(seen[0].unattended, unattended);
  assert.deepEqual(seen[1].unattended, seen[0].unattended);
  assert.equal(seen[1].idempotencyKey, seen[0].idempotencyKey);

  // Old clients keep sending `goal:true` + `goalLimits`; it only signals
  // unattended mode now — the round budget is ignored, never persisted.
  await f.runtime.send(f.a.id, input('legacy-goal', null, { goal: true, goalLimits: { maxRounds: 4, maxBudget: 1000 } }));
  assert.deepEqual(seen[2].unattended, {});
});

test('voice marker and send-time language reach delivery options; junk values are dropped', async t => {
  const seen = [];
  const f = fixture(t, { send: async (_id, _text, options) => { seen.push(options); return { ok: true }; } });
  await f.runtime.send(f.a.id, input('dictated', null, { inputSource: 'voice', voiceRaw: '  看下瑞迪斯 ', lang: 'en' }));
  await f.runtime.send(f.a.id, input('typed', null, { inputSource: 'keyboard', voiceRaw: 'ignored', lang: 'fr' }));
  assert.deepEqual(seen[0].voice, { raw: '看下瑞迪斯' });
  assert.equal(seen[0].lang, 'en');
  assert.equal(seen[1].voice, undefined);
  assert.equal(seen[1].lang, undefined);
});

test('failed voice delivery retries the persisted payload and fingerprint', async t => {
  const seen = [];
  const voiceRaw = '重'.repeat(3999) + '😀';
  let reject = true;
  const f = fixture(t, { send: async (_id, _text, options) => {
    seen.push(options);
    return reject ? { ok: false, code: 'temporary_failure' } : { ok: true };
  } });
  await assert.rejects(f.runtime.send(f.a.id, input('voice-retry', null, {
    inputSource: 'voice', voiceRaw, lang: 'zh',
  })), { code: 'temporary_failure' });
  assert.equal(seen[0].voice.raw.charCodeAt(3999), 0xd83d);
  const receipt = f.store.list('receipt')[0];
  reject = false;
  const result = await f.runtime.retry(f.a.id, receipt.id);
  assert.equal(result.receiptId, receipt.id);
  assert.equal(f.store.get('receipt', receipt.id).fingerprint, receipt.fingerprint);
  assert.deepEqual(seen.map(options => options.voice), [{ raw: voiceRaw.slice(0, 4000) }, { raw: voiceRaw.slice(0, 4000) }]);
  assert.deepEqual(seen.map(options => options.lang), ['zh', 'zh']);
});

test('P3: admission is refused with a reason while the task switches execution', async t => {
  const observed = [];
  let runtime = null;
  const f = fixture(t, {
    captureIndependentBaseline: async () => ({ ok: true, commit: 'abc123', branch: 'main', dirty: false, ahead: 0,
      sourceSessionId: 'a', sourceWorkspace: '/tmp/wt', baseBranch: 'main' }),
    getExecution: async id => {
      observed.push({ id, guard: runtime.guardAdmission('a', 'while switching', {}) });
      return { busy: false, turnId: null };
    },
  });
  runtime = f.runtime;
  // The conversation must own a real execution before "independent continue"
  // can mean anything: adoption is what binds the shell to session `a`.
  f.runtime.adopt(f.a.id, 'a');
  const first = await f.runtime.send(f.a.id, input('work'));
  const requested = await f.runtime.independent.request(f.a.id, first.taskId, { clientMsgId: 'ic-1' });
  assert.equal(requested.state, 'ready');
  observed.length = 0;
  const applied = await f.runtime.independent.apply(requested.id);
  assert.equal(applied.state, 'applied');
  const guarded = observed.filter(entry => entry.guard?.code === 'task_switching');
  assert.equal(guarded.length, 1, 'the source execution is guarded for the whole check→write span');
  assert.match(guarded[0].guard.message, /切换执行环境/);
  assert.equal(f.runtime.independent.isSwitching('a'), false, 'and the window closes afterwards');
});

test('P1 P4: deleting a shell drops the journals that shell owns', async t => {
  const purged = [];
  const f = fixture(t, { purgeShellAttribution: id => { purged.push(id); return { operations: 1, overlays: 1 }; } });
  const other = f.runtime.open('other');
  f.store.set('attr-decision', 'd1', { id: 'd1', shellId: other.id, state: 'pending' });
  f.store.set('relation', 'r1', { id: 'r1', shellId: other.id, kind: 'related' });
  f.store.set('relation-op', 'o1', { id: 'o1', shellId: other.id });
  f.store.set('independent', 'i1', { id: 'i1', shellId: other.id, taskId: 'tsk_x', state: 'waiting' });
  // A row another shell owns is not touched.
  const first = await f.runtime.send(f.a.id, input('work'));
  f.store.set('attr-decision', 'd2', { id: 'd2', shellId: f.a.id, state: 'pending' });
  f.runtime.remove(other.id);
  for (const [kind, id] of [['attr-decision', 'd1'], ['relation', 'r1'], ['relation-op', 'o1'], ['independent', 'i1']]) {
    assert.equal(f.store.get(kind, id), null, `${kind} row outlived its shell`);
  }
  assert.equal(f.store.get('attr-decision', 'd2')?.state, 'pending', 'another shell keeps its journal');
  assert.deepEqual(purged, [other.id], 'the overlay journal is reclaimed by its owner');
  assert.ok(f.store.get('task', first.taskId), 'tasks are untouched by a shell delete');
});

test('P1: mounting the host enforces the attribution retention window', async t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-sweep-'));
  const file = path.join(dir, 'shell.sqlite');
  let host, seeded;
  t.after(() => { host?.close(); seeded?.close(); fs.rmSync(dir, { recursive: true, force: true }); });
  const DAY = 24 * 60 * 60 * 1000;
  seeded = createTaskShellStore(file);
  // The review window exists only if something enforces it: a reverted journal
  // row past the window is reclaimed, one inside it is the audit trail.
  // Journal rows are keyed by the module's operation key, not by the raw ids:
  // a row seeded under any other key would simply never be swept (and this test
  // then fails loudly, which is what we want).
  const opKey = clientMsgId => `op_${hash(['sh_1', clientMsgId]).slice(0, 40)}`;
  seeded.set('task-op', opKey('old'), { id: opKey('old'), shellId: 'sh_1', clientMsgId: 'old',
    status: 'reverted', undoneAt: Date.now() - 40 * DAY });
  seeded.set('task-op', opKey('fresh'), { id: opKey('fresh'), shellId: 'sh_1', clientMsgId: 'fresh',
    status: 'reverted', undoneAt: Date.now() - DAY });
  seeded.close();
  host = createTaskShellHost({ file, records: new Map(), directories: new Map() });
  host.mountRoutes({ get: () => {}, post: () => {}, put: () => {}, delete: () => {}, use: () => {} });
  assert.deepEqual(host.taskOperations().list('sh_1').map(row => row.clientMsgId), ['fresh'],
    'the mount sweep keeps only the rows still inside the retention window');
});

// Frozen from c880608a, with only the taskDomain import path adapted.
const legacyCapacity = require('./helpers/legacy-task-shell-capacity');
const nativeCapacity = require('../src/native/binding').taskShellCapacity;

test('Rust capacity entry preserves 80 frozen fallback projections around the directory limit', () => {
  assert.equal(nativeCapacity.MAX_TASKS_PER_DIRECTORY, legacyCapacity.MAX_TASKS_PER_DIRECTORY);
  let comparisons = 0;
  for (const count of [0, 1, 1023, 1024, 1025]) {
    const tasks = Array.from({ length: count }, (_, i) => ({ id: `seed-${i}`, dirId: 'd1' }));
    tasks.push({ id: 'other', dirId: 'd2' }, { id: 'absent-dir' });
    for (const dirId of ['d1', 'd2', 'missing', undefined, null, 0, '0', { id: 'd1' }]) {
      for (const key of ['directoryTaskCount', 'directoryAtCapacity']) {
        const store = { list(kind) { assert.equal(this, store); assert.equal(kind, 'task'); return tasks; } };
        assert.equal(nativeCapacity[key](store, dirId), legacyCapacity[key](store, dirId));
        comparisons++;
      }
    }
  }
  assert.equal(comparisons, 80);
});

test('Rust capacity rule path retains raw return identity, directory identity and method receiver', () => {
  const marker = { fixture: 'identity' }, cycle = {}; cycle.self = cycle;
  const values = [undefined, null, false, true, 0, 1024, NaN, '', marker, cycle, Symbol('return'), Promise.resolve(marker)];
  for (const value of values) for (const key of ['directoryTaskCount', 'directoryAtCapacity']) {
    const dirId = { fixture: 'opaque directory' };
    const store = {
      rule(input) {
        assert.equal(this, store); assert.equal(input.dirId, dirId);
        assert.deepEqual(Reflect.ownKeys(input), ['action', 'dirId']);
        assert.equal(input.action, key === 'directoryTaskCount' ? 'directoryCount' : 'directoryCapacity');
        return value;
      },
      get list() { assert.fail('rule path enumerated task records'); },
    };
    assert.equal(nativeCapacity[key](store, dirId), value);
    assert.equal(legacyCapacity[key](store, dirId), value);
  }
});

test('Rust capacity getters, nested calls, short circuits and thrown objects match the frozen entry', () => {
  function exercise(api, key, ruleEnabled, fail) {
    const trace = [], fault = { fixture: 'capacity port failure' }, marker = { fixture: 'capacity result' };
    const store = {
      get rule() {
        trace.push('get rule');
        if (fail === 'rule getter') throw fault;
        if (!ruleEnabled) return false;
        assert.equal(api.directoryTaskCount({ rule() { return 7; } }, 'nested'), 7);
        return function(input) {
          trace.push(`rule ${input.action}`); assert.equal(this, store);
          if (fail === 'rule call') throw fault;
          return marker;
        };
      },
      get list() {
        trace.push('get list');
        if (fail === 'list getter') throw fault;
        return function(kind) {
          trace.push(`list ${kind}`); assert.equal(this, store);
          if (fail === 'list call') throw fault;
          return [{ dirId: 'd1' }];
        };
      },
    };
    try { return { trace, value: api[key](store, 'd1') }; }
    catch (error) { assert.equal(error, fault); return { trace, threw: true }; }
  }
  for (const key of ['directoryTaskCount', 'directoryAtCapacity']) {
    for (const ruleEnabled of [false, true]) {
      for (const fail of [undefined, 'rule getter', 'rule call', 'list getter', 'list call']) {
        assert.deepEqual(exercise(nativeCapacity, key, ruleEnabled, fail),
          exercise(legacyCapacity, key, ruleEnabled, fail));
      }
    }
  }
});

test('Rust capacity retains changing rule getters and JSON serialization failures', () => {
  for (const api of [legacyCapacity, nativeCapacity]) {
    for (const key of ['directoryTaskCount', 'directoryAtCapacity']) {
      let reads = 0;
      const store = { get rule() {
        reads++;
        return reads === 1 ? () => assert.fail('first getter result was invoked') : () => 'second getter';
      } };
      assert.equal(api[key](store, 'd1'), 'second getter');
      assert.equal(reads, 2);
      const fault = { fixture: 'task JSON conversion' };
      assert.throws(() => api[key]({ list() { return [{ toJSON() { throw fault; } }]; } }, 'd1'),
        error => error === fault);
      for (const invalid of [{ rule: 1 }, { list: 1 }]) {
        const expectedMessage = invalid.rule ? 'store.rule is not a function' : 'store.list is not a function';
        assert.throws(() => api[key](invalid, 'd1'), error => error instanceof TypeError && error.message === expectedMessage);
      }
    }
  }
});

test('two-phase snapshot_live ignores discarded old content/tools getters and invalid maxBytes', () => {
  let oldReads = 0;
  const oldAssistant = { id: 'a_old', turnId: 'old', role: 'assistant' };
  Object.defineProperty(oldAssistant, 'content', { enumerable: true, get() { oldReads++; return 'old'; } });
  Object.defineProperty(oldAssistant, 'tools', { enumerable: true, get() { oldReads++; return [{ big: 'x' }]; } });
  const history = [
    { id: 'u_old', turnId: 'old', role: 'user', content: 'old-u' },
    oldAssistant,
    { id: 'u_big', turnId: 'big', role: 'user', content: 'u' },
    { id: 'a_big', turnId: 'big', role: 'assistant', content: '测'.repeat(12_000) },
    { id: 'u_new', turnId: 'new', role: 'user', content: 'latest' },
    { id: 'a_new', turnId: 'new', role: 'assistant', content: 'reply' },
  ];
  const snap = snapshotHistory('tsk_1', history);
  assert.equal(oldReads, 0, 'older discarded pairs must not materialize content/tools');
  assert.deepEqual(snap.messages.map(m => m.id), ['u_new', 'a_new']);
  assert.equal(snap.omittedExchanges, 2);
  for (const fallbackBudget of [undefined, NaN, -5]) {
    assert.deepEqual(snapshotHistory('tsk_1', history, { maxBytes: fallbackBudget }), snap);
  }
});

test('cold-cache taskContextSnapshot and handoffCheckpoint read tail from disk without loading V8 cache', t => {
  const { createChatHistoryService } = require('../src/native/binding').chatHistoryService;
  const { createChatHistoryFileRepository } = require('./helpers/native-chat-history-repository');
  const dataDir = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-cold-snap-')));
  t.after(() => fs.rmSync(dataDir, { recursive: true, force: true }));
  const repository = createChatHistoryFileRepository({ dataDir });
  const sessionId = 'cold-session';
  const file = repository.fileFor(sessionId);
  fs.mkdirSync(path.dirname(file), { recursive: true });
  const rows = [];
  for (let i = 0; i < 40; i++) {
    rows.push({ id: `u${i}`, turnId: `t${i}`, role: 'user', content: `ask-${i}`, ts: i * 2 });
    rows.push({
      id: `a${i}`, turnId: `t${i}`, role: 'assistant', content: `ans-${i}`, ts: i * 2 + 1,
      tools: [{ output: 'big-tool-payload-'.repeat(400) }],
    });
  }
  fs.writeFileSync(file, rows.map(r => JSON.stringify(r)).join('\n') + '\n');

  let fullReads = 0;
  const wrappedRepo = {
    ...repository,
    readOwned(id) { fullReads++; return repository.readOwned(id); },
    read(id) { fullReads++; return repository.read(id); },
  };
  const service = createChatHistoryService({ history: wrappedRepo, idFactory: () => 'unused' });
  const snap = service.taskContextSnapshot(sessionId, 'tsk_1', 't39');
  const cp = service.handoffCheckpoint(sessionId, {
    session: { taskState: { goal: 'g' }, summary: 's' },
    excludeTurnId: 't39',
    maxMessages: 4,
  });
  assert.equal(fullReads, 0, 'cold cache disk paths must not load full transcript into V8');
  assert.equal(verifySnapshot(snap, snap.hash), true);
  assert.equal(snap.messages.at(-1).id, 'a38');
  assert.deepEqual(cp.transcript.map(m => m.text), ['ask-37', 'ans-37', 'ask-38', 'ans-38']);
  // Warm the cache via view() and confirm disk and live outputs match identically.
  service.view(sessionId);
  assert.equal(fullReads, 1);
  assert.deepEqual(service.taskContextSnapshot(sessionId, 'tsk_1', 't39'), snap);
  assert.deepEqual(service.handoffCheckpoint(sessionId, {
    session: { taskState: { goal: 'g' }, summary: 's' },
    excludeTurnId: 't39',
    maxMessages: 4,
  }), cp);
});

test('contextSnapshots preserves exact hash and counts while skipping unrelated records', async t => {
  const { shellRecords, historySnapshot } = require('../src/native/binding').taskShellPorts.historyContext;
  const f = fixture(t);
  const t1 = await f.runtime.send(f.a.id, input('c1', null, { newTask: true }));
  const hist = [];
  for (let i = 0; i < 25; i++) {
    hist.push({ id: `m${i * 2}`, role: 'user', taskId: t1.taskId, ts: i * 2 + 1, content: `q${i}` });
    hist.push({ id: `m${i * 2 + 1}`, role: 'assistant', taskId: t1.taskId, ts: i * 2 + 2, content: `a${i}` });
  }
  hist.push({ id: 'unrelated', role: 'user', taskId: 'tsk_unrelated', ts: 999, content: 'skip' });
  f.histories.set(f.a.id, []);
  f.histories.set(t1.sessionId, hist);
  const t2 = await f.runtime.send(f.a.id, input('c2', null, { newTask: true }));
  const expected = historySnapshot(
    t1.taskId,
    shellRecords(f.runtime.chatScope(f.a.id), id => f.histories.get(id) || []).filter(m => m.taskId === t1.taskId),
  );
  const { renderSnapshots, estimateTokens } = require('../src/native/binding').taskShellContext;
  const receipt = f.store.get('receipt', t2.receiptId);
  assert.equal(receipt.contextSavings.estimatedTokens, estimateTokens(renderSnapshots([expected])));
  assert.equal(expected.omittedMessages, 40);
});

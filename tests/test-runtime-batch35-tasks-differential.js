'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const crypto = require('node:crypto');
const binding = require('../src/native/binding');
const { load, createLoader } = require('./helpers/frozen-runtime-batch35-tasks/load');
const manifest = require('./helpers/frozen-runtime-batch35-tasks/manifest.json');
const { fixture } = require('./helpers/task-shell');
const root = path.resolve(__dirname, '..');
const current = binding.taskOrchestration;
const sources = {
  runtime: 'src/task-shell/runtime.js', operations: 'src/task-shell/task-operations.js',
  decisions: 'src/task-shell/attribution-decisions.js', context: 'src/task-shell/context-plan.js',
  independent: 'src/task-shell/independent-continue.js', separation: 'src/task-shell/separation.js',
  actions: 'src/task-shell/task-actions.js',
};
const clone = value => JSON.parse(JSON.stringify(value));
const realNow = Date.now;
const FIXED_NOW = 1795900000000;
// Both orchestration implementations call the same native store. Its clock
// and UUID generator deliberately ignore JS Date.now, so validate those facts
// independently and compare their references under a stable identity mapping.
function stableStoreFacts(value, started, finished, replacements = []) {
  const creationTimes = new Map();
  const rename = text => replacements.reduce((out, [from, to]) => out.replaceAll(from, to), text);
  function visit(input) {
    if (typeof input === 'string') return rename(input);
    if (Array.isArray(input)) return input.map(visit);
    if (!input || typeof input !== 'object') return input;
    const out = {};
    for (const [key, field] of Object.entries(input)) {
      if (key === 'createdAt' && typeof field === 'number' && field !== FIXED_NOW) {
        assert.ok(Number.isSafeInteger(field) && field >= started && field <= finished, 'native creation time lies within this scenario');
        assert.equal(typeof input.id, 'string', 'native creation time belongs to an identified row');
        if (creationTimes.has(input.id)) assert.equal(field, creationTimes.get(input.id), 'all views retain the same creation time');
        creationTimes.set(input.id, field);
        out[key] = 'native-created:' + rename(input.id);
      } else out[key] = visit(field);
    }
    return out;
  }
  const result = visit(value);
  // These are complete store row sets, whose raw UUID sort order varies.
  // Event/callback/notification arrays keep their original observed order.
  for (const key of ['tasks', 'receipts', 'roleSnapshots']) {
    if (result[key]) result[key].sort((a, b) => a.id.localeCompare(b.id));
  }
  return result;
}
async function fixed(run) {
  const before = Date.now;
  Date.now = () => FIXED_NOW;
  try { return await run(); } finally { Date.now = before; }
}
function memoryStore() {
  const values = new Map(), events = [];
  let depth = 0;
  const key = (kind, id) => `${kind}\0${id}`;
  return {
    events,
    get: (kind, id) => values.has(key(kind, id)) ? clone(values.get(key(kind, id))) : null,
    list: kind => [...values].filter(([id]) => id.startsWith(`${kind}\0`)).map(([, value]) => clone(value)),
    set(kind, id, value) { events.push(['set', kind, id, depth]); values.set(key(kind, id), clone(value)); return value; },
    remove(kind, id) { events.push(['remove', kind, id, depth]); return values.delete(key(kind, id)); },
    transaction(work) {
      const snapshot = new Map(values); depth++;
      try {
        const result = work();
        assert.equal(typeof result?.then, 'undefined', 'transaction callbacks must stay synchronous');
        return result;
      } catch (error) { values.clear(); for (const row of snapshot) values.set(...row); throw error; }
      finally { depth--; }
    },
    contextCommitted(taskId, receiptId) { events.push(['committed', taskId, receiptId, depth]); },
  };
}

test('B35 tasks freezes all ten sources and exposes native factories with original arity', () => {
  assert.equal(manifest.files.length, 10);
  const apis = {
    ...Object.fromEntries(Object.entries(sources).map(([name, source]) => [source, current[name]])),
    'src/session/query-service.js': binding.sessionQueries.query,
    'src/session/workspace-service.js': binding.sessionQueries.workspace,
    'src/unattended/native-host.js': binding.unattendedHost,
  };
  for (const entry of manifest.files) {
    const bytes = fs.readFileSync(path.join(__dirname, 'helpers/frozen-runtime-batch35-tasks', entry.path));
    assert.equal(crypto.createHash('sha256').update(bytes).digest('hex'), entry.sha256, entry.path);
    assert.equal(fs.existsSync(path.join(root, entry.path)), false, entry.path);
    const before = load(entry.path), after = apis[entry.path];
    assert.deepEqual(Object.keys(after).sort(), Object.keys(before).sort(), entry.path);
    for (const key of Object.keys(before)) {
      if (typeof before[key] === 'function') assert.equal(after[key].length, before[key].length, `${entry.path}:${key}`);
    }
    assert.equal(require.cache[path.join(root, entry.path)], undefined, 'frozen files must not masquerade as production modules');
  }
  for (const key of ['taskOrchestrationApi', 'sessionQueriesApi', 'unattendedAdapterApi']) {
    assert.equal(typeof binding.getNative()[key], 'function');
  }
});

test('query contexts preserve live records, runtime sampling, iterable order and three independent hidden switches', () => {
  function scenario(api) {
    const records = [
      { id: 'visible', dirId: 'd', kind: 'chat', label: 'Visible' },
      { id: 'aux', dirId: 'd', type: 'aux' },
      { id: 'slot', dirId: 'd', taskExecutionSlot: true },
      { id: 'bound', dirId: 'd', taskBoundTaskId: 't' },
      { id: 'all', dirId: 'd', type: 'gateway', taskExecutionSlot: true, taskBoundTaskId: 't' },
    ];
    const reads = [], facts = { active: true, lastActivity: new Date(1000) };
    const service = api.createSessionQueryService({ records: {
      list() { return new Set(records); }, get(id) { return records.find(row => row.id === id); },
    }, runtime: { read(id, row) { assert.equal(row, records.find(r => r.id === id)); reads.push(id); return facts; } },
    presenter(context) { assert.equal(this, undefined); assert.ok(Object.isFrozen(context)); return context.record; } });
    assert.ok(Object.isFrozen(service));
    const contexts = service.listContexts();
    assert.equal(contexts[0].record, records[0]); assert.equal(contexts[0].runtime, facts);
    assert.equal(service.get('visible'), records[0]);
    const lists = [];
    for (let mask = 0; mask < 8; mask++) {
      lists.push(service.list({ includeHidden: !!(mask & 1), includeTaskExecutionSlots: !!(mask & 2),
        includeTaskBound: !!(mask & 4), dirId: 'd' }).map(row => row.id));
    }
    records[0].label = 'Updated'; assert.equal(service.get('visible').label, 'Updated');
    const error = new Error('presenter identity');
    assert.throws(() => service.get('visible', { presenter() { throw error; } }), value => value === error);
    const invalid = api.createSessionQueryService({ records: { get() {}, list: () => ({}) }, runtime: { read() {} } });
    assert.throws(() => invalid.listContexts(), { name: 'TypeError', message: '[session] records.list() must return an iterable' });
    return { lists, reads };
  }
  assert.deepEqual(scenario(binding.sessionQueries.query), scenario(load('src/session/query-service.js')));
});

test('workspace custom presenters receive the same live session context and facts synchronously', () => {
  function scenario(queryApi, workspaceApi) {
    const record = { id: 's', dirId: 'd', cli: 'codex', kind: 'chat', createdAt: new Date(1000) };
    const facts = { status: 'running', pendingNotes: 2.9, lastActivity: new Date(2000), summary: 'work' };
    const runtime = { active: false, clients: 0 }, events = [];
    const query = queryApi.createSessionQueryService({ records: { list: () => [record], get: () => record }, runtime: { read: () => runtime } });
    const service = workspaceApi.createWorkspaceService({ sessionQuery: query,
      directories: { list: () => new Set([{ id: 'd' }]), get: () => ({ id: 'd', name: 'Project' }) },
      workspaceFacts: { read(id, row) { assert.equal(row, record); events.push(id); return facts; } } });
    const custom = service.snapshot('d', { presenter(value) {
      assert.equal(this, undefined); assert.ok(Object.isFrozen(value));
      assert.equal(value.session.record, record); assert.equal(value.session.runtime, runtime); assert.equal(value.facts, facts);
      return value.session.record;
    } });
    assert.equal(custom.sessions[0], record); assert.equal(typeof custom.then, 'undefined');
    const dto = service.snapshot('d'); const fleet = service.fleet();
    return { dto, fleet, events, frozen: Object.isFrozen(service) };
  }
  assert.deepEqual(scenario(binding.sessionQueries.query, binding.sessionQueries.workspace),
    scenario(load('src/session/query-service.js'), load('src/session/workspace-service.js')));
});

test('ordered attribution reads, atomic audit/overlay, replay, undo, cancellation and queue expiry match baseline', async () => {
  async function scenario(api, withPriorTask) {
    const store = memoryStore(), notifications = [], reads = [];
    let clock = 1000, busy = false;
    const scope = { shellId: 'sh', sessionIds: ['s'] }, turns = [{ sessionId: 's', turnId: 't1' }], target = { taskId: 'beta' };
    const ops = api.createTaskOperations({ store, now: () => clock,
      revisionOf: () => 'r1', readCurrentTurn: async id => { reads.push(id); return busy ? 't1' : null; },
      ...(withPriorTask ? { effectiveTaskOf: () => 'alpha' } : {}), resolveTarget: async () => ({ id: 'beta' }), taskTitle: id => id,
      scopeOf: () => scope, notify: (...args) => notifications.push(args) });
    const pending = ops.preview({ scope, turns, target }); assert.equal(typeof pending.then, 'function');
    const preview = await pending;
    const args = { scope, turns, target, clientMsgId: 'apply' };
    const applied = await ops.apply(args), replay = await ops.apply(args);
    assert.equal(applied.id, replay.id);
    const overlay = ops.overlay.apply([{ sourceSessionId: 's', turnId: 't1', taskId: 'alpha' }]);
    const undone = ops.undo({ operationId: applied.id, clientMsgId: 'undo' });
    assert.equal(typeof undone?.then, 'undefined');
    busy = true;
    const queued = await ops.apply({ ...args, clientMsgId: 'cancel', queue: true });
    const cancelled = ops.cancel({ operationId: queued.id, clientMsgId: 'cancel-now' });
    const expiring = await ops.apply({ ...args, clientMsgId: 'expire', queue: true });
    clock += 86400001; await ops.drain();
    assert.equal(store.list('task-op').find(row => row.id === expiring.id).status, 'queued_expired');
    busy = false; await ops.drain();
    assert.deepEqual(store.list('turn-attr'), withPriorTask ? [{
      sessionId: 's', turnId: 't1', taskId: 'alpha', taskName: 'alpha',
      operationId: 'undo:' + applied.id, updatedAt: 1000,
    }] : []);
    const transactional = store.events.filter(row => ['set', 'remove'].includes(row[0]) && row[1] === 'turn-attr');
    assert.ok(transactional.length > 0); assert.ok(transactional.every(row => row[3] > 0));
    return { preview, applied, replay, overlay, undone, queued, cancelled, rows: store.list('task-op'), events: store.events, notifications, reads };
  }
  for (const withPriorTask of [true, false]) {
    assert.deepEqual(await scenario(current.operations, withPriorTask), await scenario(load(sources.operations), withPriorTask));
  }
});

test('context ledger commits only after sent success, and compacted plans never commit', async () => fixed(() => {
  function scenario(api) {
    const store = memoryStore(), task = { id: 't', sessionId: 's', title: 'Task', handoffSnapshotIds: [] };
    const record = { id: 's', cli: 'codex', cliSessionId: 'native', taskRoleEpoch: 2 };
    store.set('task', task.id, task); store.set('receipt', 'r', { id: 'r', taskId: task.id });
    const planner = api.createContextPlanner({ store, getRecord: () => record, getTask: () => task,
      graphContextOf: () => null, snapshotTaskHistory: () => binding.taskShellContext.snapshotHistory('t', []) });
    const options = { receiptId: 'r', turnId: 'turn', text: 'hello', isFirstTurn: true };
    const prepared = planner.prepare(task, options);
    assert.equal(typeof prepared?.then, 'undefined');
    planner.complete(task, 'r', 'turn', true); assert.equal(store.get('context-ledger', 't'), null);
    planner.sent(task, 'r', 'turn'); planner.complete(task, 'r', 'turn', false);
    assert.equal(store.get('context-ledger', 't'), null);
    planner.complete(task, 'r', 'turn', true);
    const ledger = store.get('context-ledger', 't'); assert.ok(ledger);
    const receipt = store.get('receipt', 'r'); receipt.contextPlan.format = 2; receipt.contextPlan.status = 'sent';
    store.set('receipt', 'r', receipt); const before = store.events.length;
    planner.complete(task, 'r', 'turn', true); assert.equal(store.events.length, before);
    return { prepared, ledger, receipt: store.get('receipt', 'r'), events: store.events };
  }
  assert.deepEqual(scenario(current.context), scenario(load(sources.context)));
}));

test('runtime and decision factories use independent frozen dependency graphs', async t => fixed(async () => {
  async function scenario(runtimeApi, operationsApi, decisionsApi) {
    const started = realNow();
    const f = fixture(t, {}, runtimeApi.createTaskShellRuntime);
    const source = f.runtime.adopt(f.a.id, 'a');
    const input = { text: 'First', clientMsgId: 'first' };
    const first = await f.runtime.send(f.a.id, input);
    assert.deepEqual(await f.runtime.send(f.a.id, input), first);
    const options = { originContinue: true }; const admission = f.runtime.guardAdmission('a', 'continue', options);
    assert.equal(typeof admission?.then, 'undefined'); assert.equal(options.taskId, source.id);
    f.statuses.set('a', { busy: false });
    const second = await f.runtime.send(f.a.id, { text: 'Second', clientMsgId: 'second', newTask: true });
    const operations = operationsApi.createTaskOperations({ store: f.store, revisionOf: () => 'r1', isTurnBusy: () => false,
      resolveTarget: async (_scope, id) => f.store.get('task', id), taskTitle: id => f.store.get('task', id)?.title,
      effectiveTaskOf: () => first.taskId });
    const events = [];
    const decisions = decisionsApi.createAttributionDecisions({ store: f.store, operations,
      scopeOf: () => f.runtime.chatScope(f.a.id), isTurnBusy: () => false,
      taskTitle: id => f.store.get('task', id)?.title,
      settleAttribution: (...args) => f.runtime.settleAttribution(...args),
      restoreSettledCursor: (...args) => f.runtime.restoreSettledCursor(...args),
      onAttributionChanged: (...args) => events.push(args) });
    const recorded = await decisions.record('a', first.receiptId, { mode: 'suggest', relation: 'same', taskId: second.taskId, taskName: 'Second', turnId: 'turn-1' });
    const accepted = await decisions.accept(f.a.id, recorded.decision.id, { clientMsgId: 'accept' });
    const undone = decisions.undo(f.a.id, recorded.decision.id);
    const entry = await f.runtime.taskEntry(second.taskId, { includeMessages: false });
    assert.match(second.taskId, /^tsk_[0-9a-f]{12}4[0-9a-f]{3}[89ab][0-9a-f]{15}$/);
    assert.notEqual(second.taskId, source.id);
    assert.equal(second.sessionId, 'task-' + second.taskId.slice(4));
    const receipts = f.store.list('receipt');
    const roleId = receipts.find(row => row.taskId === second.taskId).roleSnapshotId;
    assert.match(roleId, /^role_[0-9a-f]{64}$/);
    const snapshot = f.store.get('task-role:snapshot', roleId);
    assert.equal(snapshot.taskId, second.taskId);
    assert.deepEqual(f.store.rule({ action: 'roleVerify', taskId: second.taskId, id: roleId }), snapshot);
    return stableStoreFacts({ source, first, second, admission, options, recorded, accepted, undone, entry,
      events, tasks: f.store.list('task'), receipts, overlay: f.store.list('turn-attr'),
      roleSnapshots: f.store.list('task-role:snapshot') }, started, realNow(), [
      [second.taskId, '<generated-task>'], [second.sessionId, '<generated-session>'], [roleId, '<generated-task-role>'],
    ]);
  }
  assert.deepEqual(await scenario(current.runtime, current.operations, current.decisions),
    await scenario(load(sources.runtime), load(sources.operations), load(sources.decisions)));
}));

test('independent continuation holds admission through the async switch and synchronous transaction', async () => fixed(async () => {
  async function scenario(api) {
    const store = memoryStore();
    store.set('task', 't', { id: 't', dirId: 'd', sessionId: 'source', ownerShellId: 'sh', title: 'Task', ready: true });
    store.set('shell', 'sh', { id: 'sh', dirId: 'd', sourceSessionId: 'source', standalone: false, currentTaskId: 't' });
    store.set('link', 'sh:t', { shellId: 'sh', taskId: 't' });
    const records = new Map([['source', { id: 'source', dirId: 'd', kind: 'chat' }]]), created = [], events = [];
    let read = async () => ({ busy: false, pending: null, queue: { queued: [] } });
    const host = api.createIndependentContinuation({ store, getRecord: id => records.get(id), getHistory: () => [],
      getExecution: id => read(id), indexTask: async () => ({ ok: true }), ownerOf: () => store.get('shell', 'sh'),
      roles: { snapshot: () => 'roles' }, hasCapacity: async () => true,
      createExecution: async (task, source) => { created.push({ task, source }); records.set(task.sessionId, { id: task.sessionId, dirId: 'd', taskBoundTaskId: 't' }); return { ok: true }; },
      ports: { captureIndependentBaseline: async () => ({ ok: true, commit: 'cafe1', branch: 'main', dirty: false, ahead: 0,
        sourceSessionId: 'source', sourceWorkspace: '/tmp/b35-fake', baseBranch: 'main' }),
      onContinuationChanged: (...args) => events.push(args) } });
    const ready = await host.request('sh', 't', { clientMsgId: 'continue' }); assert.equal(ready.state, 'ready');
    let release; const held = new Promise(resolve => { release = resolve; }); read = () => held;
    const pending = host.apply(ready.id);
    assert.equal(host.isSwitching('source'), true);
    release({ busy: false, pending: null, queue: { queued: [] } });
    const applied = await pending; assert.equal(host.isSwitching('source'), false);
    return { ready, applied, task: store.get('task', 't'), created, events, journal: store.list('independent') };
  }
  assert.deepEqual(await scenario(current.independent), await scenario(load(sources.independent)));
}));

test('separation keeps its writer barrier across execution creation and workspace transfer', async t => fixed(async () => {
  async function scenario(api) {
    const started = realNow();
    const f = fixture(t, {}, api.createTaskShellRuntime), order = [];
    const create = f.ports.createExecution, transfer = f.ports.transferWorkspace;
    let barrier = false;
    f.ports.withSeparationBarrier = async (input, work) => {
      barrier = true; order.push('begin');
      try { return await work({ barrier: { id: `barrier-${input.separationId}` }, code: { revision: 'r1', head: 'a'.repeat(40), repoId: 'repo', dirty: true } }); }
      finally { barrier = false; order.push('end'); }
    };
    // Runtime captures createExecution during construction, so use the factory
    // again with the instrumented callback; live writer/transfer ports stay live.
    f.ports.createExecution = async (...args) => { assert.equal(barrier, true); order.push('create'); return create(...args); };
    f.ports.transferWorkspace = async (...args) => { assert.equal(barrier, true); order.push('transfer'); return transfer(...args); };
    const runtime = api.createTaskShellRuntime(f.ports), source = runtime.adopt(f.a.id, 'a');
    f.histories.set('a', [{ id: 'old', role: 'user', content: 'Old', taskId: source.id }]);
    const sent = await runtime.send(f.a.id, { text: 'New goal', clientMsgId: 'split' });
    f.histories.get('a').push({ id: 'u', role: 'user', content: 'New goal', turnId: 'turn-1', clientMsgId: sent.receiptId, taskId: source.id },
      { id: 'a', role: 'assistant', content: 'Result', turnId: 'turn-1', taskId: source.id });
    f.statuses.set('a', { busy: false });
    const proposed = await runtime.separation.propose('a', sent.receiptId, { turnId: 'turn-1', anchorMessageId: 'a', separation: { title: 'New goal', reason: 'New output' } });
    const result = await runtime.separation.decide('a', proposed.id, 'separate');
    const replay = await api.createTaskShellRuntime(f.ports).separation.decide('a', proposed.id, 'separate');
    return stableStoreFacts({ proposed, result, replay, order, tasks: f.store.list('task'),
      journal: f.store.list('task-separation'), transfers: f.transfers }, started, realNow());
  }
  assert.deepEqual(await scenario(current.runtime), await scenario(load(sources.runtime)));
}));

test('unattended adapter samples facts in order and preserves strict callback receivers', async () => {
  const fakeAddon = { unattendedKernelApi: () => ({}), unattendedHostApi: ports => ports };
  const baseline = createLoader({ 'src/native/binding.js': { getNative: () => fakeAddon } })('src/unattended/native-host.js');
  const candidate = binding.getNative().unattendedAdapterApi({ addon: fakeAddon, setTimeout, clearTimeout, setImmediate });
  async function scenario(api) {
    const events = [];
    const host = api.createUnattendedHost({
      isRunActive(id) { assert.equal(this, undefined); events.push(['busy', id]); return true; },
      async hasQueuedDeliveries(id) { assert.equal(this, undefined); events.push(['backlog', id]); return true; },
      getTaskState(id) { assert.equal(this, undefined); events.push(['state', id]); return { classifyState: 'done' }; },
      async getPendingQuestion(id) { assert.equal(this, undefined); events.push(['question', id]); return { id: 'q' }; },
      async getRetryNotBefore(id) { assert.equal(this, undefined); events.push(['retry', id]); return '42'; },
    });
    const evaluation = await host.readEvaluationFacts('s'), settle = await host.readTurnFacts('s', 'settle'), other = await host.readTurnFacts('s', 'start');
    return { evaluation, settle, other, events, invalidClock: host.formatClock('invalid') };
  }
  assert.deepEqual(await scenario(candidate), await scenario(baseline));
});

test('synchronous preview and transaction failure preserve exception identity and roll back the overlay', async () => {
  async function scenario(api) {
    const store = memoryStore(), error = new Error('write failed'), set = store.set;
    store.set = function(kind, id, value) { const result = set.call(this, kind, id, value); if (kind === 'turn-attr') throw error; return result; };
    const scope = { shellId: 'sh', sessionIds: ['s'] }, turns = [{ sessionId: 's', turnId: 'turn' }], target = { taskId: 'task' };
    const operations = api.createTaskOperations({ store, now: () => 1000,
      revisionOf() { assert.equal(this, undefined); return 'revision'; },
      isTurnBusy() { assert.equal(this, undefined); return false; },
      taskTitle() { assert.equal(this, undefined); return 'Title'; } });
    const preview = operations.preview({ scope, turns, target }); assert.equal(typeof preview.then, 'undefined');
    assert.throws(() => operations.preview({ scope, target, turns: [{ sessionId: 'foreign', turnId: 'turn' }] }), { code: 'task_not_linked' });
    await assert.rejects(operations.apply({ scope, turns, target, clientMsgId: 'write' }), value => value === error);
    assert.deepEqual(store.list('turn-attr'), []); assert.deepEqual(store.list('task-op'), []);
    return preview;
  }
  assert.deepEqual(await scenario(current.operations), await scenario(load(sources.operations)));
});

test('queue cancellation wins while target resolution is in flight', async () => {
  async function scenario(api) {
    const store = memoryStore(); let busy = true, release, started;
    const held = new Promise(resolve => { release = resolve; }), entered = new Promise(resolve => { started = resolve; });
    const scope = { shellId: 'sh', sessionIds: ['s'] }, turns = [{ sessionId: 's', turnId: 'turn' }], target = { taskId: 'task' };
    const operations = api.createTaskOperations({ store, now: () => 1000, revisionOf: () => 'revision', scopeOf: () => scope,
      isTurnBusy: () => busy, taskTitle: () => 'Title', resolveTarget: () => { started(); return held; } });
    const queued = await operations.apply({ scope, turns, target, clientMsgId: 'queued', queue: true });
    busy = false; const draining = operations.drain(); await entered;
    const cancelled = operations.cancel({ operationId: queued.id, clientMsgId: 'cancel' });
    release({ id: 'task' }); const drained = await draining;
    assert.equal(store.list('task-op')[0].status, 'cancelled'); assert.deepEqual(store.list('turn-attr'), []);
    return { queued, cancelled, drained, rows: store.list('task-op') };
  }
  assert.deepEqual(await scenario(current.operations), await scenario(load(sources.operations)));
});

test('delivery captures its effect callbacks but keeps live member ports and the original receivers', async () => {
  async function scenario(api) {
    const store = memoryStore(), task = { id: 't', sessionId: 's', dirId: 'd', ready: true };
    store.set('task', task.id, task);
    store.set('shell', 'sh', { id: 'sh', sourceSessionId: 's', standalone: true });
    store.set('receipt', 'r', { id: 'r', shellId: 'sh', taskId: task.id, status: 'reserved', fingerprint: 'fingerprint', payload: { intent: 'work' } });
    const captured = {}, trace = [], token = { marker: 'live argument' };
    const ports = { store, getRecord: () => ({ id: 's', dirId: 'd' }), getHistory: () => [], getTask: () => null };
    let effectReceiver, previous, index = 0;
    for (const name of ['createExecution', 'indexTask', 'getExecution', 'cancel', 'send']) {
      captured[name] = function(...args) {
        assert.notEqual(this, ports);
        assert.ok(this, 'captured callbacks are methods of the per-delivery effects object');
        if (effectReceiver) assert.equal(this, effectReceiver);
        else effectReceiver = this;
        assert.deepEqual(Object.keys(this), ['capacity', 'createExecution', 'indexTask', 'getExecution', 'cancel', 'send', 'prepareExecution', 'dispatch']);
        for (const [key, callback] of Object.entries(captured)) assert.equal(this[key], callback);
        assert.equal(args.at(-1), token);
        trace.push([name, 'effects', args]);
        previous = { completed: name };
        return previous;
      };
      ports[name] = captured[name];
    }
    ports.prepareExecution = () => assert.fail('prepareExecution must be read at invocation time');
    ports.dispatch = () => assert.fail('dispatch must be read at invocation time');
    const runtime = api.createTaskShellRuntime(ports);
    for (const name of Object.keys(captured)) ports[name] = () => assert.fail(`${name} must retain its constructor-captured callback`);
    ports.prepareExecution = function(...args) {
      assert.equal(this, ports); assert.equal(args.length, 5); assert.equal(args[2], token);
      trace.push(['prepareExecution', 'ports', args]); previous = { completed: 'prepareExecution' }; return previous;
    };
    ports.dispatch = function(...args) {
      assert.equal(this, ports); assert.equal(args.length, 3, 'the dispatch adapter forwards its three declared parameters');
      trace.push(['dispatch', 'ports', args]); previous = { completed: 'dispatch' }; return previous;
    };
    const steps = [
      ['capacity', [task]],
      ...Object.keys(captured).map(name => [name, ['s', name, token]]),
      ['prepareExecution', ['s', 'prepare', token, 'fourth', 'fifth']],
      ['dispatch', ['s', 'input', { taskId: task.id }, 'not forwarded']],
    ];
    store.rule = command => {
      assert.equal(command.action, 'deliveryStep');
      assert.equal(command.phase, index ? `phase-${index}` : 'begin');
      assert.equal(command.value, previous, 'effect return identities cross the continuation intact');
      if (index === steps.length) return { done: true, result: { ok: true } };
      const [effect, args] = steps[index++];
      return { effect, args, phase: `phase-${index}` };
    };
    const result = await runtime.retry('sh', 'r');
    assert.deepEqual(result, { ok: true }); assert.equal(index, steps.length);
    return trace;
  }
  assert.deepEqual(await scenario(current.runtime), await scenario(load(sources.runtime)));
});

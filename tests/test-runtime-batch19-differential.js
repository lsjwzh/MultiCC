'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const crypto = require('node:crypto');
const { load } = require('./helpers/frozen-runtime-batch19/load');
const manifest = require('./helpers/frozen-runtime-batch19/manifest.json');
const binding = require('../src/native/binding');
const current = binding.taskShellPorts;
const root = path.resolve(__dirname, '..');
const clone = value => structuredClone(value);
async function fixed(run) {
  const original = Date.now;
  Date.now = () => 1795900000000;
  try { return await run(); } finally { Date.now = original; }
}

test('B19 freezes ten original sources and production exposes Rust implementations after retirement', () => {
  for (const [source, hash] of Object.entries(manifest.sources)) {
    assert.equal(crypto.createHash('sha256').update(fs.readFileSync(path.join(__dirname, 'helpers/frozen-runtime-batch19', source))).digest('hex'), hash);
    assert.equal(fs.existsSync(path.join(root, source)), false, source);
    assert.deepEqual(Object.keys(current[manifest.apis[source]]).sort(), Object.keys(load(source)).sort());
  }
  assert.equal(typeof binding.getNative().taskShellPortsApi, 'function');
  assert.equal(typeof binding.getNative().taskShellCodePath, 'function');
});

test('history snapshots and pagination preserve UTF-16 evidence, receipt fallback and attribution', async () => fixed(() => {
  const scenario = api => {
    const scope = { sessionIds: ['s\ud800', 'b'] };
    const data = new Map(scope.sessionIds.map((id, k) => [id, Array.from({ length: 14 }, (_, i) => ({
      id: `m${i}\udfff`, role: i === 0 ? 'user' : 'assistant', taskId: i % 2 ? 't' : 'u', turnId: `r${i >> 1}`,
      ts: i + k, content: '😀甲'.repeat(2000), tools: [{ result: 'data' }], extra: 'not excerpted',
    }))]));
    const rows = api.shellRecords(scope, id => data.get(id), id => ({ isStreaming: id === 'b' }));
    const snap = api.historySnapshot('t', rows, 80);
    const page = api.contextPage(rows, { task_id: 't', limit: 3 });
    const pieces = [0, 11999, 24000].map(offset => api.contextPage(rows, { message_id: rows[0].contextMessageId, offset }));
    const handoff = api.handoffSnapshot('new', data.get('b'), { turnId: 'missing', anchorMessageId: 'unknown', sessionId: 'b',
      sourceWorkspace: '/safe', receipt: { id: 'receipt', payload: { text: 'admitted request' } } });
    return { rows, snap, page, pieces, handoff, groups: api.pageSnapshots(page), missing: api.contextPage(rows, { before: 'missing' }) };
  };
  assert.deepEqual(scenario(current.historyContext), scenario(load('historyContext')));
}));

test('merged history ordering, replay, overlay and durable clear counts match the old projection', async () => fixed(async () => {
  async function scenario(api) {
    const rows = { a: [{ id: 'a', role: 'user', ts: 2, taskId: 'x', content: 'question' },
      { id: 'b', role: 'assistant', ts: 3, content: 'answer' }], b: [
      { id: 'c', role: 'assistant', ts: 1, content: 'old' }, { id: 'd', role: 'assistant', ts: 3, content: 'same time' },
      { id: 'live-no', role: 'assistant', ts: 4, content: 'not persisted' }, { id: 'interim', _interim: true, ts: 0 }] };
    const scope = { sessionIds: ['a', 'b'] }, calls = [];
    const read = (sid, hidden) => { calls.push(['read', sid, hidden]); return rows[sid]; };
    const projected = api.projectShellMessages(scope, read, () => null, { includeHidden: true, overlay: v => v.map(m => ({ ...m, taskId: 'overlay' })) });
    const page = api.shellHistoryPage(scope, read, null, { around: 'd', limit: '3x' });
    const missing = api.shellHistoryPage(scope, read, null, { before: 'missing' });
    let release;
    const held = new Promise(resolve => { release = resolve; });
    const pending = api.clearShellHistory(scope, read, async (sid, ids) => {
      calls.push(['hide', sid, ids]); await held; calls.push(['persisted', sid]); return ids.length;
    }, 1);
    let settled = false; pending.then(() => { settled = true; });
    await new Promise(resolve => setImmediate(resolve)); assert.equal(settled, false);
    release(); const cleared = await pending;
    return { projected, page, missing, cleared, calls };
  }
  assert.deepEqual(await scenario(current.history), await scenario(load('history')));
}));

test('task index keeps segment bounds, unassigned messages and target changes outside the scope revision', async () => fixed(() => {
  const messages = Array.from({ length: 520 }, (_, i) => ({ id: `s:m${i}`, sourceSessionId: 's', sourceMessageId: `m${i}`,
    role: i % 3 ? 'assistant' : 'user', taskId: i % 5 ? `t${i % 2}` : null, turnId: `r${i >> 1}`, ts: i, taskName: '😀'.repeat(100) }));
  for (const includeEmpty of [false, true]) {
    const input = { shellId: 's', messages, tasks: [{ id: 't0', title: 'title', status: 'done' }, { id: 'empty' }],
      codeFor: id => id === 't0' ? ' ab12 ' : 'INVALID', capabilitiesOf: () => ({ canDetach: true, canSelectTarget: 1 }),
      isTarget: id => id === 't0', cursorVersion: '2', includeEmpty };
    const actual = current.index.buildTaskIndex(input);
    assert.deepEqual(actual, load('index').buildTaskIndex(input));
    assert.equal(current.index.buildTaskIndex({ ...input, isTarget: () => false, cursorVersion: 9 }).scopeRevision, actual.scopeRevision);
  }
  const overflow = { messages: Array.from({ length: 410 }, (_, i) => ({ taskId: `t${i}`, id: `m${i}` })) };
  assert.deepEqual(current.index.buildTaskIndex(overflow), load('index').buildTaskIndex(overflow));
}));

test('artifact ownership and metadata precedence exclude examples and inherited evidence', () => {
  const entry = { task: { id: 'tsk_t', title: 'results' }, sessionId: 'task-t', messages: [
    { role: 'assistant', taskId: 'tsk_t', ts: 1000, content: '/artifacts/0123456789abcdef/a.html', tools: [
      { input: '/artifacts/aaaaaaaaaaaaaaaa/no.txt', result: '/artifacts/bbbbbbbbbbbbbbbb/good.txt' },
      { is_error: true, result: '/artifacts/cccccccccccccccc/error.txt' }] },
    { role: 'assistant', taskId: 'tsk_other', content: '/artifacts/dddddddddddddddd/other.txt' },
    { role: 'assistant', inherited: true, content: '/artifacts/eeeeeeeeeeeeeeee/inherited.txt' }] };
  const registry = [{ id: 'pub', url: '/artifacts/0123456789abcdef/a.html', title: 'published', permanent: true, createdAt: '2026-01-01' },
    { taskId: 'tsk_t', url: '/artifacts/ffffffffffffffff/registered.txt', pinned: true },
    { sessionId: 'task-t', url: '/artifacts/9999999999999999/legacy.txt' },
    { sessionId: 'source', url: '/artifacts/8888888888888888/foreign.txt' }];
  const run = api => { const calls = []; return { result: api.collectTaskArtifacts(clone(entry), clone(registry), (...a) => { calls.push(a); return false; }), calls }; };
  assert.deepEqual(run(current.artifacts), run(load('artifacts')));
});

test('artifact memo keeps Promise identity, completion-based TTL and failed-entry eviction', async () => {
  async function run(api) {
    let clock = 0, calls = 0, resolve, reject;
    const original = Date.now; Date.now = () => clock;
    try {
      const memo = api.createArtifactsMemo(() => { calls++; return new Promise((yes, no) => { resolve = yes; reject = no; }); }, { memoMs: 20, maxEntries: 2 });
      const first = memo('t'); assert.equal(memo('t'), first); clock = 19; resolve({ ok: true }); await first;
      clock = 25; assert.equal(memo('t'), first); clock = 40;
      const failed = memo('t'); assert.notEqual(failed, first); const error = new Error('fail'); reject(error);
      await assert.rejects(failed, e => e === error);
      const retry = memo('t'); assert.notEqual(retry, failed); resolve('retry'); await retry;
      return calls;
    } finally { Date.now = original; }
  }
  assert.equal(await run(current.artifacts), await run(load('artifacts')));
});

test('task store retains cached row identity and rolls back synchronous transactions', async () => {
  async function run(api) {
    const store = api.createTaskShellStore(':memory:');
    try {
      store.set('task', 't', { id: 't', sessionId: 's' });
      const rows = store.cachedList('task'), again = store.cachedList('task');
      assert.notEqual(rows, again); assert.equal(rows[0], again[0]); assert.equal(store.cachedById('task').get('t'), rows[0]);
      await store.warmMigrationRows(); assert.equal(store.cachedList('task')[0], rows[0]);
      const error = new Error('rollback');
      assert.throws(() => store.transaction(() => { store.set('task', 't', { id: 't', changed: true }); throw error; }), e => e === error);
      assert.throws(() => store.transaction(() => Promise.resolve()), TypeError);
      return { rows: store.list('task'), entries: store.cachedEntries('task'), kind: store.backend };
    } finally { store.close(); }
  }
  assert.deepEqual(await run(current.store), await run(load('store')));
});

test('workspace transfer waits for split completion before mutating either execution', async () => fixed(async () => {
  async function run(api) {
    const records = new Map([['source', { id: 'source', dirId: 'd', worktreePath: '/s', branch: 'old' }], ['target', { id: 'target', dirId: 'd' }]]);
    const calls = []; let done;
    const transfer = api.createSeparationTransfer({ records, directories: new Map([['d', { path: '/repo' }]]),
      splitOff: (...args) => { calls.push(['split', ...args]); return new Promise(resolve => { done = resolve; }); },
      persistence: { mutate: (label, apply) => { calls.push(['mutate', label]); apply(records); } },
      log: { warn: (...args) => calls.push(['warn', ...args]) } });
    const result = transfer({ sourceSessionId: 'source', targetSessionId: 'target', baseCommit: 'base' });
    assert.equal(records.get('target').workspaceState, undefined);
    done({ ok: true, sourceRemoved: true, worktreePath: '/target', branch: 'new', carried: { files: 1 } });
    return { result: await result, records: [...records], calls };
  }
  assert.deepEqual(await run(current.transfer), await run(load('transfer')));
}));

test('captured role and transfer ports keep destructuring and strict callback receiver contracts', () => {
  function roles(api) {
    const calls = [];
    const ports = {
      get getRecord() { calls.push('getRecord getter'); return function(id) { assert.equal(this, undefined); calls.push(['record', id]); return { id }; }; },
      get getDirectory() { calls.push('getDirectory getter'); return function(id) { assert.equal(this, undefined); calls.push(['dir', id]); return { id }; }; },
      get assertWritable() { calls.push('assertWritable getter'); return function(id) { assert.equal(this, undefined); calls.push(['writable', id]); }; },
    };
    const store = { get: () => ({ sessionId: 's', dirId: 'd' }), rule: command => command, transaction: action => action() };
    const host = api.createRoleBindings(store, ports);
    const result = host.current('t'); host.snapshot('t');
    return { result, calls };
  }
  assert.deepEqual(roles(current.roles), roles(load('roles')));
  for (const api of [current.transfer, load('transfer')]) {
    assert.equal(typeof api.createSeparationTransfer({ get irrelevant() { throw Error('must not enumerate unrelated options'); } }), 'function');
  }
});

test('history subscriptions capture callbacks and do not bind an options object as this', () => {
  function run(api) {
    let listener; const output = [], reads = [];
    const ports = {
      get subscribe() { reads.push('subscribe'); return function(callback) { assert.equal(this, undefined); listener = callback; return function() { assert.equal(this, undefined); output.push('unsubscribed'); }; }; },
      get readMessages() { reads.push('read'); return () => []; },
      get getState() { reads.push('state'); return () => null; },
      get emit() { reads.push('emit'); return function(event) { assert.equal(this, undefined); output.push(event); }; },
    };
    const stop = api.watchShellHistory({ sessionIds: ['a', 'b'] }, 'a', ports);
    listener('b', { type: 'typing' }); listener('b', { type: 'chat_msg_deleted', id: 'm' }); stop();
    return { output, reads };
  }
  assert.deepEqual(run(current.history), run(load('history')));
});

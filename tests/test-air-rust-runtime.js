'use strict';
const test = require('node:test'), assert = require('node:assert/strict');
const { EventEmitter } = require('node:events');
const { createHash } = require('node:crypto');
const { createAirIndex } = require('../src/native/binding').airIndexPort;
const { createAirSyncRuntime } = require('../src/native/binding').airSyncRuntime;
const { getNative } = require('../src/native/binding');
let addon = null;
try { addon = getNative(); } catch (_) { /* availability is asserted below */ }
const native = addon?.taskReadModelProtocolVersion?.() === 1;
if (!native && process.env.MULTICC_REQUIRE_RUST_TESTS === '1') throw Error('air_read_protocol_unavailable');
const run = (name, fn) => test(name, { skip: !native }, fn);
const gate = () => { let resolve; const promise = new Promise(r => { resolve = r; }); return { promise, resolve }; };
const task = (id, patch = {}) => ({ id, title: '任务', dirId: 'd', status: 'active', runState: 'idle', updatedAt: 10, lastMessageAt: 10, ...patch });
const snapshot = tasks => ({ directories: [{ id: 'd', name: '项目' }], taskPins: [], taskTodos: [], taskTodoIgnored: [], tasks });
class Socket extends EventEmitter {
  readyState = 1; frames = [];
  close(code) { this.code = code; this.readyState = 3; this.emit('close'); }
}
const url = (cursor, day = 0) => new URL(`http://fixture?cursor=${cursor}&dayStart=${day}`);
const send = (socket, event) => socket.frames.push(event);
run('生产默认选择 Rust，完整快照由 Rust 序列化并计算稳定 ETag', async t => {
  const index = createAirIndex({ backend: 'rust' }); t.after(() => index.close());
  assert.equal(index.backend, 'rust');
  await index.apply(snapshot([task('task-历史')]));
  const first = await index.serialized();
  assert.equal(first.etag, `W/"${createHash('sha1').update(first.body).digest('base64url')}"`);
  assert.deepEqual(JSON.parse(first.body), await index.snapshot());
  await index.apply(snapshot([task('task-历史')]));
  assert.deepEqual(await index.serialized(), first);
  await index.apply(snapshot([task('task-历史', { runState: 'waiting' })]));
  assert.notEqual((await index.serialized()).etag, first.etag);
});
run('默认宿主使用 Rust；捕获重放后到订阅前的变更必定实时送达', async t => {
  let data = snapshot([task('tsk_a')]); const real = createAirIndex({ backend: 'rust' });
  const captured = gate(), release = gate();
  const index = { ...real, sync: async (...args) => { const result = await real.sync(...args); captured.resolve(); await release.promise; return result; } };
  const runtime = createAirSyncRuntime({ index, build: async () => data, send, logger: { warn() {} } }); t.after(() => runtime.close());
  await runtime.ensureReady();
  const socket = new Socket(), start = index.cursor(), attaching = runtime.attach(socket, url(start));
  await captured.promise;
  data = snapshot([task('tsk_a', { runState: 'succeeded' })]); runtime.invalidate(['tsk_a']); const publishing = runtime.flush();
  release.resolve(); await attaching; await publishing;
  assert.deepEqual(socket.frames.map(e => e.type), ['air_synced', 'air_delta']);
  assert.equal(socket.frames[1].previous, start); assert.equal(socket.frames[1].tasks[0].runState, 'succeeded');
  assert.equal(socket.frames[1].taskStats.all.today, 1);
});
run('发布已提交但尚未发送时重连，补齐与订阅仍按同一顺序交接', async t => {
  let data = snapshot([task('tsk_a')]), hold = false; const real = createAirIndex({ backend: 'rust' });
  const captured = gate(), release = gate();
  const index = { ...real, publish: async (...args) => { const result = await real.publish(...args); if (hold) { captured.resolve(); await release.promise; } return result; } };
  const runtime = createAirSyncRuntime({ index, build: async () => data, send }); t.after(() => runtime.close());
  await runtime.ensureReady(); const start = index.cursor(), live = new Socket(); await runtime.attach(live, url(start));
  hold = true; data = snapshot([task('tsk_a', { runState: 'succeeded' })]); runtime.invalidate(['tsk_a']); const publishing = runtime.flush();
  await captured.promise; const reconnect = new Socket(), attaching = runtime.attach(reconnect, url(start, 100));
  assert.equal(reconnect.frames.length, 0); release.resolve(); await publishing; await attaching;
  assert.equal(live.frames.at(-1).taskStats.all.today, 1);
  assert.deepEqual(reconnect.frames.map(e => e.type), ['air_delta', 'air_synced']);
  assert.equal(reconnect.frames[0].taskStats.all.today, undefined);
  assert.equal(reconnect.frames[0].cursor, live.frames.at(-1).cursor);
});
run('原生读取队列有界，生产者保留提交机会，单次失败不污染后续读取', async t => {
  let data = snapshot([task('tsk_a')]); const real = createAirIndex({ backend: 'rust' }), captured = gate(), release = gate();
  const index = { ...real, serialized: async () => { captured.resolve(); await release.promise; return real.serialized(); } };
  const runtime = createAirSyncRuntime({ index, maxPending: 1, build: async () => data, send }); t.after(() => runtime.close());
  await runtime.ensureReady(); const reading = runtime.serialized(); await captured.promise;
  await assert.rejects(runtime.query('page', {}), e => e.status === 503 && e.code === 'air_busy');
  data = snapshot([task('tsk_a', { title: '更新' })]); runtime.invalidate(['tsk_a']); const publishing = runtime.flush();
  release.resolve(); await reading; await publishing;
  await assert.rejects(runtime.query('page', { limit: {} }), /invalid_number/);
  assert.equal((await runtime.query('page', { status: 'all' })).tasks[0].title, '更新');
});
run('关闭等待正在进行的原生重放并关闭未订阅 socket，不再推送', async () => {
  const real = createAirIndex({ backend: 'rust' }), captured = gate(), release = gate();
  const index = { ...real, sync: async (...args) => { const result = await real.sync(...args); captured.resolve(); await release.promise; return result; } };
  const runtime = createAirSyncRuntime({ index, build: async () => snapshot([task('tsk_a')]), send });
  await runtime.ensureReady(); const socket = new Socket(), attaching = runtime.attach(socket, url(index.cursor()));
  await captured.promise; let drained = false; const closing = runtime.close().then(() => { drained = true; });
  assert.equal(socket.code, 1001); assert.equal(drained, false); release.resolve(); await attaching; await closing;
  assert.equal(socket.frames.length, 0); assert.equal(index.isReady(), false);
  await assert.rejects(runtime.query('page'), e => e.code === 'air_closed');
});
run('原生更新失败保留已发布快照与游标，恢复后完整重试', async t => {
  let data = snapshot([task('tsk_a')]); const runtime = createAirSyncRuntime({ build: async () => data, send, logger: { warn() {} } });
  t.after(() => runtime.close()); await runtime.ensureReady(); assert.equal(runtime.index.backend, 'rust');
  const before = runtime.index.cursor(), socket = new Socket(); await runtime.attach(socket, url(before)); socket.frames.length = 0;
  data = snapshot([task('tsk_a', { runState: {} })]); await runtime.flush();
  assert.equal(runtime.index.cursor(), before);
  assert.deepEqual(socket.frames.map(frame => frame.type), ['air_status']);
  assert.equal(socket.frames[0].degraded, true);
  data = snapshot([task('tsk_a', { runState: 'error' })]); await runtime.flush();
  const delta = socket.frames.find(frame => frame.type === 'air_delta');
  assert.equal(delta.tasks[0].runState, 'error'); assert.notEqual(runtime.index.cursor(), before);
  assert.deepEqual(socket.frames.at(-1), { type: 'air_status', degraded: false });
});
run('归档发布后，排队的快照读和默认首屏隐藏归档行，归档页仍能找到', async t => {
  const index = createAirIndex({ backend: 'rust' });
  t.after(() => index.close());
  const input = snapshot([task('tsk_old'), task('tsk_open')]);
  input.taskPins = ['tsk_old'];
  await index.apply(input);
  const first = await index.serialized();
  const archived = task('tsk_old', { status: 'archived', attention: { at: 5 } });
  const writing = index.publish({ ...input, tasks: [archived] }, { partial: true }, []);
  const reading = index.serialized();
  await writing;
  const next = await reading;
  assert.notEqual(next.etag, first.etag);
  assert.deepEqual(JSON.parse(next.body).tasks.map(t => t.id), ['tsk_open']);
  const boot = await index.bootstrap({});
  assert.deepEqual(boot.tasks.map(t => t.id), ['tsk_open']);
  assert.deepEqual(boot.attentionTasks, []);
  assert.deepEqual((await index.page({ status: 'archived' })).tasks.map(t => t.id), ['tsk_old']);
  assert.ok((await index.bootstrap({ include: ['tsk_old'] })).tasks.some(t => t.id === 'tsk_old'));
});

run('手动归档仅向任务板提交已完成、可见且无近期活动的任务', async () => {
  const old = 1;
  const rows = Object.fromEntries(['eligible', 'recent', 'busy', 'live-only', 'hidden', 'active', 'seen'].map(id =>
    [id, { id, title: id, status: id === 'active' ? 'active' : 'done', updatedAt: old, chatSessionId: id }]));
  rows.seen.seenAt = Date.now();
  const writes = [];
  const state = { _currentTaskId: 'live-only' };
  const air = require('./helpers/air-host').mountAir({
    getBoard: () => ({ tasks: rows }),
    records: new Map(['busy', 'recent'].map(id => [id, { id, kind: 'chat', lastWorkAt: id === 'recent' ? new Date().toISOString() : old }])),
    getSessionRunState: id => id === 'busy' ? 'running' : 'idle',
    currentTaskId: addon.hostAirCurrentTask(id => id === 'busy' ? state : undefined),
    shell: { listTasks: () => [{ id: 'hidden', embedded: true }] },
    archiveInactive(ids) {
      writes.push([...ids]);
      for (const id of ids) rows[id].status = 'archived';
      return { ok: true, archived: ids, skipped: [] };
    },
  });
  assert.equal(writes.length, 0);
  assert.deepEqual((await air.ok({ op: 'archive-inactive' })).archived, ['eligible']);
  assert.deepEqual((await air.ok({ op: 'archive-inactive' })).archived, []);
  delete state._currentTaskId;
  assert.deepEqual((await air.ok({ op: 'archive-inactive' })).archived, ['live-only']);
});

test('网页批量归档取消时不提交，确认后提交一次并刷新结果', async () => {
  const button = { disabled: false };
  const window = { confirm: () => false };
  const script = require('node:fs').readFileSync(require.resolve('../public/air-archive'), 'utf8');
  require('node:vm').runInNewContext(script, { window, document: { getElementById: () => button } });
  const events = [];
  const deps = { t: (key, args) => args ? String(args.n) : key,
    async api(path) { events.push(path); return { archived: ['a', 'b'] }; },
    async refresh() { events.push('refresh'); }, notice(value) { events.push(value); } };
  await window.MultiCCArchiveInactive(deps);
  assert.deepEqual(events, []);
  window.confirm = () => true;
  await window.MultiCCArchiveInactive(deps);
  assert.deepEqual(events, ['/api/air/archive-inactive', 'refresh', '2']);
  assert.equal(button.disabled, false);
});

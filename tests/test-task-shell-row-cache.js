'use strict';
// 回归守卫：任务壳的行缓存（store.cachedList / cachedEntries）必须省掉重复的
// 整表读与 JSON.parse，同时在内容变化时立刻失效。
// 背景：线上 task 表 514 行 / 4.5MB，一次 /api/air 要读两遍（迁移一次、任务板
// 刻画一次），每遍 12-20ms 外加几 MB 的临时分配。缓存的前提是「没变」这件事
// 判定得住 —— 同库文件上还有第二个连接（admission 的 store），漏掉它就会把
// 陈旧的行当成最新的发出去。
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { createTaskShellStore } = require('../src/native/binding').taskShellPorts.store;

function storeFixture(t, file = 'shell.sqlite') {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-shell-cache-'));
  const store = createTaskShellStore(path.join(dir, file));
  t.after(() => { store.close(); fs.rmSync(dir, { recursive: true, force: true }); });
  return store;
}

test('内容没变时复用上一次解析出来的行，顺序与 list 一致', t => {
  const store = storeFixture(t);
  for (const id of ['tsk_1', 'tsk_2', 'tsk_3']) store.set('task', id, { id, sessionId: 's_' + id, title: id });
  const first = store.cachedList('task');
  assert.deepEqual(first, store.list('task'), '首次读与 list 完全一致');
  assert.deepEqual(first.map(task => task.id), ['tsk_1', 'tsk_2', 'tsk_3'], '保序（插入序）');
  // 命中缓存的判据：行对象被复用。重新解析会给出新对象，因此这里必须全等。
  const second = store.cachedList('task');
  assert.equal(second[0], first[0], '没变时必须复用同一行对象');
  assert.deepEqual(second, first);
  // 拿到的数组是副本：调用方 sort/push 不得污染缓存。
  second.push({ id: 'tsk_fake' });
  second.reverse();
  assert.equal(store.cachedList('task').length, 3, '数组副本被改写不影响缓存');
  assert.equal(store.cachedList('task')[0].id, 'tsk_1');
});

test('自己的写立刻失效（set 与 remove 都要）', t => {
  const store = storeFixture(t);
  store.set('task', 'tsk_1', { id: 'tsk_1', sessionId: 's1', title: '原标题' });
  assert.equal(store.cachedList('task')[0].title, '原标题');
  store.set('task', 'tsk_1', { id: 'tsk_1', sessionId: 's1', title: '新标题' });
  assert.equal(store.cachedList('task')[0].title, '新标题', 'set 之后必须重读');
  store.set('task', 'tsk_2', { id: 'tsk_2', sessionId: 's2', title: '第二条' });
  assert.equal(store.cachedList('task').length, 2, '新增的行必须出现');
  store.remove('task', 'tsk_1');
  assert.deepEqual(store.cachedList('task').map(task => task.id), ['tsk_2'], 'remove 之后必须重读');
  // 纯读不写不该让缓存失效（否则缓存等于没有）。
  const held = store.cachedList('task')[0];
  store.list('task');
  assert.equal(store.cachedList('task')[0], held, '只读不写不失效');
});

test('另一个连接写入也必须失效 —— admission 的 store 就是同库第二个连接', t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-shell-cache-'));
  const file = path.join(dir, 'shell.sqlite');
  const reader = createTaskShellStore(file), writer = createTaskShellStore(file);
  t.after(() => { reader.close(); writer.close(); fs.rmSync(dir, { recursive: true, force: true }); });
  writer.set('task', 'tsk_1', { id: 'tsk_1', sessionId: 's1', title: '外部连接写的' });
  assert.equal(reader.cachedList('task').length, 1, '外部提交后首个读者必须看见它');
  const held = reader.cachedList('task')[0];
  writer.set('task', 'tsk_2', { id: 'tsk_2', sessionId: 's2', title: '外部连接又写' });
  assert.equal(reader.cachedList('task').length, 2, '同一个库文件的第二个连接写入后必须重读');
  assert.notEqual(reader.cachedList('task')[0], held);
  writer.remove('task', 'tsk_1');
  assert.deepEqual(reader.cachedList('task').map(task => task.id), ['tsk_2']);
});

test('entries 缓存同样按内容失效，且只对白名单里的小表开放', t => {
  const store = storeFixture(t);
  store.set('task-first:indexed', 'tsk_1', { taskId: 'tsk_1', sessionId: 's1', version: 1 });
  const first = store.cachedEntries('task-first:indexed');
  assert.deepEqual(first.map(([id]) => id), ['tsk_1']);
  assert.equal(store.cachedEntries('task-first:indexed')[0], first[0], '没变时复用');
  store.set('task-first:indexed', 'tsk_2', { taskId: 'tsk_2', sessionId: 's2', version: 1 });
  assert.deepEqual(store.cachedEntries('task-first:indexed').map(([id]) => id), ['tsk_1', 'tsk_2']);
  assert.deepEqual(store.cachedEntries('task-first:indexed'), store.entries('task-first:indexed'));
  // receipt 一张表就 201MB：白名单外必须报错，而不是悄悄退化成不缓存。
  assert.throws(() => store.cachedList('receipt'), /row cache not allowed for kind receipt/);
  assert.throws(() => store.cachedEntries('receipt'), /row cache not allowed for kind receipt/);
  // 容量判定那两张表在名单里（它们同样是「小表 + 被逐条问到」，见 store.js）。
  assert.deepEqual(store.cachedList('workspace:record'), []);
  assert.deepEqual(store.cachedList('workspace:lease'), []);
  // link / shell 已进白名单（chatScope / view() 每请求读）：行为与 task 相同。
  store.set('link', 'sh_1:tsk_1', { shellId: 'sh_1', taskId: 'tsk_1' });
  assert.deepEqual(store.cachedEntries('link'), store.entries('link'));
  assert.equal(store.cachedEntries('link')[0], store.cachedEntries('link')[0], 'link 行缓存复用');
  store.set('shell', 'sh_1', { id: 'sh_1', sourceSessionId: 's1' });
  assert.deepEqual(store.cachedList('shell').map(s => s.id), ['sh_1']);
});

// 行缓存接进容量判定（registry.available）之后，「可用」这个答案不许在缓存里变陈旧：
// 一份过期的 record 表会让同目录的 resident 预算看起来还没用完。注意不能拿
// workspace_busy 来测 —— 那条判据走的是单行 get()，本来就不经过缓存，判不出问题。
test('容量判定读到的是当下的事实：别的连接改了 record 表，答案必须立刻改口', t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-shell-cache-'));
  const file = path.join(dir, 'shell.sqlite');
  const readerStore = createTaskShellStore(file), writerStore = createTaskShellStore(file);
  t.after(() => { readerStore.close(); writerStore.close(); fs.rmSync(dir, { recursive: true, force: true }); });
  const { createWorkspaceRegistry } = require('../src/native/binding').workspaceRegistry;
  const reader = createWorkspaceRegistry(readerStore, { residentLimit: 2 });
  const writer = createWorkspaceRegistry(writerStore, { residentLimit: 2 });
  const ws = writer.register({ ownerId: 's3', dirId: 'd1', path: '/wt/s3', branch: 'b3' });
  // 读者先问一次：这一问会把 record 表（此刻只有 ws 一行）读进缓存。
  assert.equal(reader.available(ws.id), null, '预算还没用掉时给出「可用」');
  // 另一个连接把同目录的 resident 预算用满（residentLimit 2）。
  writer.register({ ownerId: 's1', dirId: 'd1', path: '/wt/s1', branch: 'b1', residency: 'resident' });
  writer.register({ ownerId: 's2', dirId: 'd1', path: '/wt/s2', branch: 'b2', residency: 'resident' });
  assert.equal(reader.available(ws.id), 'workspace_resident_capacity',
    '陈旧缓存会在这里答「可用」——那正是这条测试要拦住的');
});

test('热路径必须走缓存版（防止以后悄悄退回 store.list）', () => {
  const runtime = fs.readFileSync(path.join(__dirname, '..', 'native', 'addon', 'src', 'task_orchestration', 'runtime.rs'), 'utf8');
  const taskFirst = fs.readFileSync(path.join(__dirname, '..', 'native', 'addon', 'src', 'task_shell_ports', 'first.rs'), 'utf8');
  const registry = fs.readFileSync(path.join(__dirname, '..', 'native', 'addon', 'src', 'workspace_registry.rs'), 'utf8');
  // 容量判定是逐条问的（一轮 Air 快照 251 次）：退回裸 list 就是每张卡片两遍整表
  // JSON.parse，线上实测 176ms。
  assert.match(registry, /store\.get\(c"cachedList"\)\?\.truthy\(\)\?/);
  assert.doesNotMatch(registry, /call\(store, c"list",/);
  // listTasks 是 /api/air 每轮都要走的读投影入口。
  const listTasks = runtime.match(/\("listTasks", 0, 0, \|s, _\| \{([\s\S]*?)\n\s*\}\),/);
  assert.ok(listTasks, 'Rust exports the listTasks hot path');
  assert.match(listTasks[1], /c"cachedList"/);
  assert.match(listTasks[1], /text\(s, "task"\)\?/);
  assert.doesNotMatch(listTasks[1], /c"list"|rows\(/);
  assert.match(taskFirst, /call\(store, c"cachedList", &\[text\(f, "task"\)\?\]\)/);
  assert.match(taskFirst, /call\(store, c"cachedEntries", &\[text\(f, "task-first:indexed"\)\?\]\)/);
  assert.doesNotMatch(taskFirst, /call\(store, c"list",/);
});

// 收据、投递记录每轮都在写。失效信号若不分 kind，任何一笔收据都会让 10MB 的
// task 表缓存作废 —— 那正是线上 migrateMs 的 p90 跳到 135ms 的原因。
test('别的 kind 的自写不让 task 缓存失效；task 自己的写与外部连接的写仍然失效', t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-shell-cache-'));
  const file = path.join(dir, 'shell.sqlite');
  const store = createTaskShellStore(file), other = createTaskShellStore(file);
  t.after(() => { store.close(); other.close(); fs.rmSync(dir, { recursive: true, force: true }); });
  store.set('task', 'tsk_1', { id: 'tsk_1', sessionId: 's1', title: 'a' });
  const held = store.cachedList('task')[0];
  store.set('receipt', 'r1', { shellId: 'sh1', text: 'x' });
  store.set('delivery:run', 'd1', { ok: true });
  store.remove('delivery:run', 'd1');
  assert.equal(store.cachedList('task')[0], held, '收据/投递写入后 task 行仍复用');
  store.set('task', 'tsk_1', { id: 'tsk_1', sessionId: 's1', title: 'b' });
  assert.equal(store.cachedList('task')[0].title, 'b', 'task 自写立刻失效');
  const again = store.cachedList('task')[0];
  other.set('receipt', 'r2', { shellId: 'sh1', text: 'y' });
  assert.notEqual(store.cachedList('task')[0], again, '外部连接任何写都按保守口径失效');
});

test('cachedById 与 cachedList 共用同一份解析结果，并随内容失效', t => {
  const store = storeFixture(t);
  store.set('task', 'tsk_1', { id: 'tsk_1', sessionId: 's1', title: 'a' });
  store.set('task', 'tsk_2', { id: 'tsk_2', sessionId: 's2', title: 'b' });
  const byId = store.cachedById('task');
  assert.equal(byId.get('tsk_2'), store.cachedList('task')[1], '同一行对象，没有第二遍 parse');
  assert.equal(store.cachedById('task'), byId, '没变时复用同一张表');
  store.set('task', 'tsk_2', { id: 'tsk_2', sessionId: 's2', title: 'c' });
  assert.equal(store.cachedById('task').get('tsk_2').title, 'c');
  store.remove('task', 'tsk_1');
  assert.equal(store.cachedById('task').has('tsk_1'), false);
  assert.throws(() => store.cachedById('receipt'), /row cache not allowed for kind receipt/);
});

test('taskAccess 逐卡取行走缓存，不再逐卡单行读 task', () => {
  const { createTaskActions } = require('../src/native/binding').taskOrchestration.actions;
  const task = { id: 'cached', taskFirst: true }, cached = new Map([[task.id, task]]);
  let cachedReads = 0;
  const actions = createTaskActions({
    store: {
      cachedById(kind) { assert.equal(kind, 'task'); cachedReads++; return cached; },
      get() { assert.fail('a cached task access must not perform a single-row read'); },
      rule(input) { return input.action === 'ownerPlan' ? null : input; },
    },
    getTask: () => null,
    getRecord: () => assert.fail('this task has no session references'),
    ports: {},
  });
  const result = actions.taskAccess({ id: task.id, taskFirst: false });
  assert.equal(cachedReads, 1);
  assert.equal(result.task.taskFirst, true, 'the cached row supplies access facts');
});

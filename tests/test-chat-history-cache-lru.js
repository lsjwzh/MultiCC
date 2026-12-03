'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

const { getNative } = require('../src/native/binding');
const { createChatHistoryService } = require('../src/native/binding').chatHistoryService;
const { createChatHistoryRuntime } = require('../src/native/binding').chatHistoryRuntime;
const { reportFailure } = require('../src/native/binding').stateStore;

function makeMemoryHistory(initial = {}) {
  const store = new Map(Object.entries(initial));
  const reads = [];
  const writes = [];
  return {
    reads,
    writes,
    port: {
      read(id) {
        reads.push(id);
        return JSON.parse(JSON.stringify(store.get(id) || []));
      },
      write(id, messages) {
        writes.push(id);
        store.set(id, JSON.parse(JSON.stringify(messages)));
      },
      deleteSession(id) {
        return store.delete(id);
      },
      hasPersistedDelivery() {
        return false;
      },
    },
  };
}

test('chat_history LRU evicts the least recently used cold session when entry cap is exceeded', () => {
  const mem = makeMemoryHistory({
    s1: [{ id: 'm1', role: 'user', content: 'one' }],
    s2: [{ id: 'm2', role: 'user', content: 'two' }],
    s3: [{ id: 'm3', role: 'user', content: 'three' }],
  });
  let seq = 0;
  const service = createChatHistoryService({
    history: mem.port,
    idFactory: () => `id-${++seq}`,
    cacheMaxEntries: 2,
    cacheMaxBytes: 1024 * 1024,
  });

  service.view('s1');
  service.view('s2');
  // 重新访问 s1，使其成为 MRU；随后读 s3 应驱逐最冷的 s2。
  service.view('s1');
  service.view('s3');
  assert.deepEqual(mem.reads, ['s1', 's2', 's3']);

  // s1 和 s3 仍在缓存，不触发重读。
  service.view('s1');
  service.view('s3');
  assert.deepEqual(mem.reads, ['s1', 's2', 's3']);

  // s2 已被驱逐，再次读取必须重新回源。
  service.view('s2');
  assert.deepEqual(mem.reads, ['s1', 's2', 's3', 's2']);
});

test('chat_history LRU enforces file-byte budget and cleans committed ledger on eviction', async t => {
  const root = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-lru-bytes-')));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const repo = getNative().chatHistoryFileRepositoryCreate({ root, reportFailure });

  const big = 'x'.repeat(2500);
  await repo.writeAsync('s1', JSON.stringify([{ id: 'm1', role: 'user', content: big }]));
  await repo.writeAsync('s2', JSON.stringify([{ id: 'm2', role: 'user', content: big }]));

  const readCalls = [];
  const wrapped = {
    ...repo,
    readOwned(id) {
      readCalls.push(id);
      return repo.readOwned(id);
    },
  };
  let seq = 0;
  const service = createChatHistoryService({
    history: wrapped,
    idFactory: () => `b-${++seq}`,
    cacheMaxEntries: 10,
    // 单个文件约 2.6 KB；上限 4 KB 时读入 s2 必须驱逐 s1。
    cacheMaxBytes: 4000,
  });

  service.view('s1');
  assert.deepEqual(readCalls, ['s1']);
  service.view('s2');
  assert.deepEqual(readCalls, ['s1', 's2']);

  // s1 被字节预算驱逐后，再次访问会重读磁盘。
  service.view('s1');
  assert.deepEqual(readCalls, ['s1', 's2', 's1']);
});

test('chat_history pins pending appends, missing_ids, and streaming/timer sessions in runtime', async t => {
  const root = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-lru-pin-')));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const repo = getNative().chatHistoryFileRepositoryCreate({ root, reportFailure });

  // 1) pending_appends 与 missing_ids 在 service 层保持 pin 不驱逐。
  const mem = makeMemoryHistory({
    pending: [{ id: 'p1', role: 'user', content: 'in-flight' }],
    legacy: [{ role: 'user', content: 'missing-id' }],
    cold1: [{ id: 'c1', role: 'user', content: 'cold1' }],
    cold2: [{ id: 'c2', role: 'user', content: 'cold2' }],
  });
  let seq = 0;
  const service = createChatHistoryService({
    history: mem.port,
    idFactory: () => `pin-${++seq}`,
    cacheMaxEntries: 1,
    cacheMaxBytes: 1024 * 1024,
  });
  const op = service.prepareAppend('pending', { id: 'p2', role: 'assistant', content: 'reply' });
  service.view('legacy');
  service.view('cold1');
  service.view('cold2');
  const readsBefore = mem.reads.length;
  service.view('pending');
  service.view('legacy');
  assert.equal(mem.reads.length, readsBefore, 'pending_appends 与 missing_ids 会话不得被驱逐');
  service.discardAppend(op.operationId);

  // 2) runtime 层对 streaming 会话与挂起增量保存定时器的会话保持 pin。
  for (const id of ['hot-stream', 'hot-timer', 'sweep-1', 'sweep-2', 'sweep-3']) {
    await repo.writeAsync(id, JSON.stringify([{ id: `${id}-m1`, role: 'user', content: id }]));
  }
  const rtReads = [];
  const wrapped = {
    ...repo,
    readOwned(id) {
      rtReads.push(id);
      return repo.readOwned(id);
    },
  };
  const chatSessions = new Map([
    ['hot-stream', { isStreaming: true }],
    ['hot-timer', { isStreaming: false }],
  ]);
  const persistedSessions = new Map(
    ['hot-stream', 'hot-timer', 'sweep-1', 'sweep-2', 'sweep-3'].map(id => [id, { id, kind: 'chat', cli: 'claude' }]),
  );
  const runtime = createChatHistoryRuntime({
    history: wrapped,
    persistedSessions,
    chatSessions,
    idFactory: () => `rt-${++seq}`,
    now: () => 1700000000000,
    cacheMaxEntries: 2,
    cacheMaxBytes: 1024 * 1024,
    chatBroadcast() {},
    distillHistoryIntoMemory() { return Promise.resolve(); },
    maybeSchedulePeriodicMemoryReview() {},
    async cliSwitchGitSnapshot() { return {}; },
    chatStream: { close() {} },
    clearAllNativeCliStates() { return 0; },
    buildHandoffCheckpoint() { return {}; },
    rememberActiveCliState() {},
    saveBestEffort() {},
    setImmediate() { return { unref() {} }; },
    setTimeout() { return { unref() {} }; },
    clearTimeout() {},
    logger: { warn() {} },
  });
  t.after(() => runtime.stop());

  runtime.viewHistory('hot-stream');
  runtime.viewHistory('hot-timer');
  runtime.scheduleIncrementalSave('hot-timer', { currentAssistantText: 'partial streaming output' });
  // 连续冷扫描 3 个会话，均超过 cacheMaxEntries=2。
  runtime.viewHistory('sweep-1');
  runtime.viewHistory('sweep-2');
  runtime.viewHistory('sweep-3');
  assert.deepEqual(rtReads, ['hot-stream', 'hot-timer', 'sweep-1', 'sweep-2', 'sweep-3']);

  // 流式与定时器挂起的两个热会话必须仍在缓存中；最早的冷会话 sweep-1 已被驱逐。
  runtime.viewHistory('hot-stream');
  runtime.viewHistory('hot-timer');
  assert.equal(rtReads.length, 5, '流式会话与增量保存挂起会话必须保持常驻');
  runtime.viewHistory('sweep-1');
  assert.equal(rtReads.length, 6, '冷会话 sweep-1 应已被驱逐并触发重读');
});

test('chat_history_repository written ledger enforces LRU cap without breaking subsequent writes', t => {
  const root = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-written-lru-')));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const repo = getNative().chatHistoryFileRepositoryCreate({
    root,
    reportFailure,
    maxWrittenEntries: 2,
    maxWrittenBytes: 1024 * 1024,
  });

  const m1 = [{ id: '1', role: 'user', content: 'one' }];
  const m2 = [{ id: '2', role: 'user', content: 'two' }];
  const m3 = [{ id: '3', role: 'user', content: 'three' }];
  repo.write('s1', m1);
  repo.write('s2', m2);
  repo.write('s3', m3);

  // s1 虽已从 written 驱逐，再次同步写应自动退化为全量原子写并保持数据完整。
  const m1Next = [...m1, { id: '1b', role: 'assistant', content: 'reply' }];
  repo.write('s1', m1Next);
  assert.deepEqual(repo.read('s1').map(m => m.id), ['1', '1b']);
  assert.deepEqual(repo.read('s2').map(m => m.id), ['2']);
  assert.deepEqual(repo.read('s3').map(m => m.id), ['3']);
});

test('cold read-only queries use pure-Rust core cache/tail scan without populating V8 L1 cache', async t => {
  const root = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-core-offv8-')));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const repo = getNative().chatHistoryFileRepositoryCreate({ root, reportFailure });

  const rows = [
    { id: 'm1', role: 'user', content: 'first prompt', deliveryId: 'del-u1', ts: 1700000001000 },
    { id: 'm2', role: 'assistant', content: 'first reply', ts: 1700000002000 },
    { id: 'm3', role: 'user', content: 'second prompt', clientMsgId: 'cli-u2', ts: 1700000003000 },
    { id: 'm4', role: 'assistant', content: 'final conclusion text', deliveryId: 'del-a2', ts: 1700000004000 },
  ];
  await repo.writeAsync('cold-1', JSON.stringify(rows));

  let v8Loads = 0;
  const wrapped = {
    ...repo,
    readOwned(id) {
      v8Loads += 1;
      return repo.readOwned(id);
    },
    read(id) {
      v8Loads += 1;
      return repo.read(id);
    },
  };
  const service = createChatHistoryService({
    history: wrapped,
    idFactory: () => 'unused',
    cacheMaxEntries: 2,
    cacheMaxBytes: 1024 * 1024,
  });

  // 所有冷只读查询必须直走 pure-Rust 离堆路径，不得调用 readOwned/read 把整份历史装入 V8 L1 缓存。
  const at = service.latestAssistantAt('cold-1');
  const conclusion = service.latestAssistantConclusion('cold-1', '');
  const hasUserDel = service.containsDelivery('cold-1', 'del-u1');
  const hasAsstDel = service.containsDelivery('cold-1', 'del-a2');
  const hasMissing = service.containsDelivery('cold-1', 'del-none');
  const page1 = service.paginate('cold-1', { limit: 2 });
  const page2 = service.paginate('cold-1', { before: page1.before, limit: 2 });
  const copy = service.read('cold-1');

  assert.equal(v8Loads, 0, '冷只读查询不应触发 V8 L1 全量加载');
  assert.equal(at.getTime(), 1700000004000);
  assert.equal(conclusion, 'final conclusion text');
  assert.equal(hasUserDel, true);
  assert.equal(hasAsstDel, true);
  assert.equal(hasMissing, false);
  assert.deepEqual(page1.messages.map(m => m.id), ['m3', 'm4']);
  assert.equal(page1.hasMore, true);
  assert.equal(page1.before, 'm3');
  assert.deepEqual(page2.messages.map(m => m.id), ['m1', 'm2']);
  assert.equal(page2.hasMore, false);
  assert.equal(page2.before, null);
  assert.deepEqual(copy.map(m => m.id), ['m1', 'm2', 'm3', 'm4']);

  // 通过 view() 预热 V8 L1 缓存后，结果与离堆纯 Rust 路径完全一致。
  const live = service.view('cold-1');
  assert.equal(v8Loads, 1);
  assert.deepEqual(live.map(m => m.id), copy.map(m => m.id));
  assert.equal(service.latestAssistantAt('cold-1').getTime(), at.getTime());
  assert.equal(service.latestAssistantConclusion('cold-1', ''), conclusion);
  assert.deepEqual(service.paginate('cold-1', { limit: 2 }), page1);

  // 写入新消息后，驱逐/失效 V8 L1，再次冷读应命中更新后的磁盘内容而非旧 L2 缓存。
  service.append('cold-1', { id: 'm5', role: 'assistant', content: 'updated reply', ts: 1700000005000 });
  service.invalidate('cold-1');
  const v8Before = v8Loads;
  assert.equal(service.latestAssistantAt('cold-1').getTime(), 1700000005000);
  assert.equal(service.latestAssistantConclusion('cold-1', ''), 'updated reply');
  assert.deepEqual(service.read('cold-1').map(m => m.id), ['m1', 'm2', 'm3', 'm4', 'm5']);
  assert.equal(v8Loads, v8Before, '失效后再次冷读仍直走纯 Rust 离堆路径并刷新最新内容');
});

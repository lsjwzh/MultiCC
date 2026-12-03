'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

const { getNative } = require('../src/native/binding');
const { createTaskShellStore } = require('../src/native/binding').taskShellPorts.store;
const { createTaskShellRuntime, failure, cleanError } = require('../src/native/binding').taskOrchestration.runtime;

function createHostFixture(t, { indexTask } = {}) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-migrate-memo-'));
  const file = path.join(dir, 'shell.sqlite');
  let storeRef = null;
  let migrateCalls = 0;
  let lastRuntime = null;
  const records = new Map([
    ['s1', { id: 's1', kind: 'chat', dirId: 'd1', taskState: {} }],
    ['s2', { id: 's2', kind: 'chat', dirId: 'd1', taskState: {} }],
  ]);
  const directories = new Map([['d1', { id: 'd1', path: dir, baseBranch: 'main' }]]);
  const board = { schemaVersion: 2, revision: 0, tasks: {}, deletedTaskIds: [] };
  let failIndex = false;

  const ports = {
    createStore: f => {
      storeRef = createTaskShellStore(f);
      return storeRef;
    },
    createRuntime: rtPorts => {
      const rt = createTaskShellRuntime({
        ...rtPorts,
        indexTask: indexTask || (async () => (failIndex ? { ok: false, error: 'disk_full' } : { ok: true })),
      });
      const origMigrate = rt.migrateTaskSessions;
      rt.migrateTaskSessions = async rs => {
        migrateCalls += 1;
        return origMigrate(rs);
      };
      lastRuntime = rt;
      return rt;
    },
    failure,
    cleanError,
    createCandidates: () => ({ propose: (...a) => a, latest: id => id }),
    createWorkspace: () => ({ group: id => [id], busy: () => false }),
    createSettings: () => ({ getMode: () => 'suggest' }),
    createOperations: () => ({
      overlay: { apply: x => x, get: () => null },
      start() {},
      expireOlderThan() {},
      purgeShell: id => id,
    }),
    createDecisions: () => ({ start() {}, record: (...a) => a }),
    createTransfer: () => input => input,
    snapshotHistory: () => ({}),
    taskDirId: (_b, task) => task.dirId,
    resolveTask: (b, id) => b.tasks[id],
    taskDomainAsync: async input => {
      if (input.op === 'deletedAmong') {
        const set = new Set(input.board?.deletedTaskIds || []);
        return (input.ids || []).filter(id => typeof id === 'string' && set.has(id));
      }
      return [];
    },
    isTerminalLetter: s => s === 'S',
    rollback: async () => {},
    execFile: async () => ({ stdout: '' }),
    uuid: (() => { let n = 0; return () => `u-${++n}`; })(),
    collectIndex: () => ({}),
    clearHistory: async () => ({ cleared: true }),
    historyPage: () => ({ messages: [], hasMore: false }),
    watchHistory: () => ({}),
    createArtifactsMemo: f => f,
    collectArtifacts: () => [],
    artifactFileExists: () => false,
    listDocs: () => [],
    isLocal: () => true,
    setTimeout: () => ({ unref() {} }),
    setInterval: () => ({ unref() {} }),
    clearTimeout() {},
    clearInterval() {},
  };

  const api = getNative().taskShellOwnerApi(ports);
  const host = api.createTaskShellHost({
    file,
    records,
    directories,
    getChatState: () => null,
    loadHistory: () => [],
    getTaskBoard: () => ({ getBoard: () => board, isTaskLifecycleBusy: () => false }),
    getWorkHost: () => ({ isRunActive: () => false, getRunState: () => 'idle', cancelActiveTurn() {} }),
    getScheduler: () => ({ status: async () => ({ state: 'idle', classifyState: 'S', queued: [], active: null }) }),
    createSessionRecord: async () => ({ ok: true }),
    persistRecords: (_label, fn) => fn(records),
    resetChatState() {},
    hideHistory: async () => {},
  });

  t.after(() => {
    host.close();
    fs.rmSync(dir, { recursive: true, force: true });
  });

  return {
    host,
    file,
    records,
    directories,
    board,
    get store() { return storeRef; },
    get runtime() { return lastRuntime; },
    get migrateCalls() { return migrateCalls; },
    setFailIndex: v => { failIndex = v; },
  };
}

test('task_shell_owner migrateTaskSessions short-circuits in steady state and returns isolated copies', async t => {
  const f = createHostFixture(t);

  // 第 1 次迁移会产生写入（task/indexed + taskBoundTaskId），稳态签名变更不锁缓存。
  const r1 = await f.host.migrateTaskSessions();
  assert.equal(r1.ok, true);
  assert.equal(r1.tasks.length, 2);
  assert.equal(f.migrateCalls, 1);

  // 第 2 次进入稳态（before === after），写入短路缓存。
  const r2 = await f.host.migrateTaskSessions();
  assert.equal(r2.ok, true);
  assert.equal(r2.tasks.length, 2);
  assert.equal(f.migrateCalls, 2);

  // 后续连续调用命中短路，不再触发底层 migrateTaskSessions。
  const r3 = await f.host.migrateTaskSessions();
  const r4 = await f.host.migrateTaskSessions();
  assert.equal(f.migrateCalls, 2, '稳态下必须短路，不重跑底层迁移');
  assert.deepEqual(r3.tasks.map(x => x.id), r2.tasks.map(x => x.id));
  assert.deepEqual(r4.migrated, r2.migrated);

  // 普通任务板 revision 变更（deletedTaskIds 未变）不得使迁移短路失效。
  f.board.revision += 5;
  const rRev = await f.host.migrateTaskSessions();
  assert.equal(f.migrateCalls, 2, '仅 board.revision 变化时必须继续命中短路');
  assert.equal(rRev.tasks.length, 2);

  // 外部篡改返回对象与数组不得污染缓存。
  r3.tasks.pop();
  delete r3.tasks;
  r3.migrated.push('mutated');
  const r5 = await f.host.migrateTaskSessions();
  assert.equal(f.migrateCalls, 2);
  assert.equal(r5.tasks.length, 2);
  assert.equal(r5.migrated.includes('mutated'), false);
});

test('task_shell_owner migrateTaskSessions invalidates on deletedTaskIds, store writes, directories, and in-place record changes', async t => {
  const f = createHostFixture(t);
  await f.host.migrateTaskSessions();
  await f.host.migrateTaskSessions();
  assert.equal(f.migrateCalls, 2);

  // 1) board.deletedTaskIds 变更（即便 revision 仍为 0）必须立即失效。
  const firstTaskId = f.records.get('s1').taskBoundTaskId;
  f.board.deletedTaskIds.push(firstTaskId);
  const afterDelete = await f.host.migrateTaskSessions();
  assert.equal(f.migrateCalls, 3, 'deletedTaskIds 变更必须穿透缓存');
  assert.equal(afterDelete.tasks.some(x => x.id === firstTaskId), false);
  // 删除后签名稳态（before === after），下一次立刻重新命中短路。
  await f.host.migrateTaskSessions();
  assert.equal(f.migrateCalls, 3);

  // 2) 同库另一个 SQLite 连接写入 task 表必须失效。
  const external = createTaskShellStore(f.file);
  t.after(() => external.close());
  const s2Task = f.store.get('task', f.records.get('s2').taskBoundTaskId);
  external.set('task', s2Task.id, { ...s2Task, title: 'external-update' });
  const afterExt = await f.host.migrateTaskSessions();
  assert.equal(f.migrateCalls, 4, '外部连接写入 task 表必须失效');
  assert.equal(afterExt.tasks.find(x => x.id === s2Task.id).title, 'external-update');

  // 3) directories 新增目录必须失效（新目录会让原先无目录会话被领养）。
  f.records.set('s3', { id: 's3', kind: 'chat', dirId: 'd2', taskState: {} });
  await f.host.migrateTaskSessions();
  await f.host.migrateTaskSessions();
  const beforeDirAdd = f.migrateCalls;
  f.directories.set('d2', { id: 'd2', path: '/tmp/d2', baseBranch: 'main' });
  const afterDirAdd = await f.host.migrateTaskSessions();
  assert.equal(f.migrateCalls, beforeDirAdd + 1, '新增目录必须失效并领养 s3');
  assert.ok(afterDirAdd.tasks.some(x => x.sessionId === 's3'));

  // 4) 原地修改 record 属性（不走 Map.set）必须失效。
  await f.host.migrateTaskSessions();
  const beforeMutate = f.migrateCalls;
  f.records.get('s2').taskBoundTaskId = undefined;
  await f.host.migrateTaskSessions();
  assert.equal(f.migrateCalls, beforeMutate + 1, '原地修改 taskBoundTaskId 必须失效并重新补绑');
  assert.equal(f.records.get('s2').taskBoundTaskId, s2Task.id);
});

test('task_shell_owner never caches failed migrations and retries immediately', async t => {
  const f = createHostFixture(t);
  f.setFailIndex(true);
  const failed = await f.host.migrateTaskSessions();
  assert.equal(failed.ok, false);
  assert.equal(failed.errors.length, 2);
  assert.equal(f.migrateCalls, 1);

  // 数据不变、仅恢复 indexTask 后，下一次必须真正重试而非返回失败缓存。
  f.setFailIndex(false);
  const recovered = await f.host.migrateTaskSessions();
  assert.equal(recovered.ok, true);
  assert.equal(recovered.errors.length, 0);
  assert.equal(f.migrateCalls, 2);
});

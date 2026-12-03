'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { mkRuntime } = require('./helpers/task-board-runtime');
const { fixture } = require('./helpers/task-shell');
const core = require('../src/native/binding').taskBoardCore;
const { createTaskBoardRuntime } = require('../src/native/binding').taskBoardRuntime;
const { createTaskLifecycleHost } = require('../src/native/binding').taskLifecycleHost;
const { createTaskRetention, retentionCandidates, lastInteraction } = require('../src/native/binding').taskRetention;
const createTaskHistoryRetention = deps => require('../src/native/binding').getNative().createTaskHistoryRetention(deps);
const { createChatHistoryService } = require('../src/native/binding').chatHistoryService;
const { recordsOf, resetTaskState } = require('./helpers/session-records');
const { retiredRoutes } = require('./helpers/task-board-ports');

test('host task ports read late owners and keep deletion, pin and relocation inputs', () => {
  const { hostTaskDeletionPorts, hostTaskBoardPorts } = require('../src/native/binding').getNative();
  let taskStates;
  let shell;
  let work;
  let pins = ['pinned'];
  const calls = [];
  const sessionLifecycle = {
    relocateSessionWorkspace(...args) { assert.equal(this, sessionLifecycle); return args; },
  };
  const deletion = hostTaskDeletionPorts({
    save: reason => calls.push(reason),
    getTaskStates: () => taskStates,
  });
  const board = hostTaskBoardPorts({
    getShell: () => shell, getWork: () => work, sessionLifecycle,
    pinsFile: '/pins.json',
    readStoredPinIds: file => { assert.equal(file, '/pins.json'); return pins; },
  });
  const firstPins = board.getPinnedTaskIds();
  pins = ['different'];
  assert.deepEqual(firstPins, ['pinned']);
  assert.equal(board.getPinnedTaskIds(), pins);
  taskStates = {
    resetTaskState(id) { assert.equal(this, taskStates); calls.push(id); },
  };
  shell = {
    listTasks() { assert.equal(this, shell); return ['task']; },
    retentionStart() { assert.equal(this, shell); return 42; },
    retentionActivity(id) { assert.equal(this, shell); return { id }; },
    relocateTask(...args) { assert.equal(this, shell); return args; },
  };
  const queue = Promise.resolve({ ok: true });
  work = {
    resolveTask(...args) { assert.equal(this, work); assert.deepEqual(args, ['s', 'task']); return queue; },
  };
  assert.deepEqual(board.listShellTasks(), ['task']);
  assert.equal(board.getTaskRetentionStart(), 42);
  assert.deepEqual(board.getTaskRetentionActivity('task'), { id: 'task' });
  assert.equal(board.resolveSessionQueue('s', 'task'), queue);
  const options = { carry: true };
  assert.deepEqual(board.relocateSessionWorkspace('s', 'dir', options), ['s', 'dir', options]);
  assert.deepEqual(board.relocateShellTask('task', 'dir', options), ['task', 'dir', options]);
  deletion.resetTaskState('s');
  deletion.persist();
  assert.deepEqual(calls, ['s', 'task-delete']);
});

function harness(t, overrides = {}) {
  const purged = [];
  const f = mkRuntime({ taskShellTaskAccess: () => ({ readOnly: true }),
    purgeTaskData: async (_task, ids) => purged.push(ids), ...overrides });
  t.after(() => fs.rmSync(path.dirname(f.file), { recursive: true, force: true }));
  const board = f.runtime.getBoard();
  board.tasks.old = { id: 'old', title: 'Historical task', status: 'active', origin: 'session', refs: [], areas: [] };
  // 公开路由已由 Rust 前门独占；这些端口才是 Node 仍拥有的事实与副作用。
  const routes = retiredRoutes(f.runtime.routePorts);
  async function call(method, suffix = '', body = {}) {
    const res = { statusCode: 200, status(code) { this.statusCode = code; return this; }, json(value) { this.body = value; return this; } };
    await routes.get(`${method.toUpperCase()} /api/task-board/tasks/:taskId${suffix}`)({ params: { taskId: 'old' }, body }, res);
    return res;
  }
  return { ...f, board, purged, call };
}

test('historical read-only tasks can archive, reject execution and restore', async t => {
  const f = harness(t);
  assert.equal((await f.call('post', '/status', { status: 'archived' })).statusCode, 200);
  assert.equal(f.board.tasks.old.status, 'archived');
  assert.equal((await f.call('post', '/status', { status: 'done' })).body.error, 'task_archived');
  assert.equal((await f.call('post', '/relocate', { dirId: 'd' })).body.error, 'task_archived');
  assert.equal((await f.call('post', '/status', { status: 'active' })).statusCode, 200);
  assert.equal(f.board.tasks.old.status, 'active');
  assert.deepEqual(f.purged, []);
});

test('permanent deletion removes the task and prevents late messages recreating it after restart', async t => {
  const f = harness(t);
  assert.equal((await f.call('delete')).body.deleted, true);
  assert.equal(f.board.tasks.old, undefined);
  assert.deepEqual(f.purged, [['old']]);
  assert.equal((await f.call('delete')).body.deleted, true);
  const restarted = createTaskBoardRuntime(f.deps);
  assert.equal(restarted.getBoard().tasks.old, undefined);
  assert.equal(core.createPendingTask(restarted.getBoard(), { taskId: 'old', sessionId: 's1', taskText: 'late' }), null);
  assert.equal(restarted.registerShellTask({ id: 'old', sessionId: 's1' }).error, 'task_deleted');
});

test('at the directory cap, eviction removes the oldest safe completed task through normal lifecycle', async t => {
  let full = true;
  const calls = [];
  const f = harness(t, {
    getPinnedTaskIds: () => ['pinned'],
    prepareTaskDelete: async (task, ids, options) => {
      calls.push(['prepare', task.id, ids, options]);
      if (task.id === 'unsafe') throw Object.assign(new Error('dirty'), { code: 'task_workspace_dirty' });
    },
    purgeTaskData: async (task, ids, options) => {
      calls.push(['purge', task.id, ids, options]);
      full = false;
    },
  });
  delete f.board.tasks.old;
  for (const [id, at] of [['unsafe', 10], ['safe', 20], ['pinned', 5], ['active', 1], ['never', 0]]) {
    f.board.tasks[id] = { id, dirId: 'dir-1', title: id, status: id === 'active' ? 'active' : 'done',
      refs: id === 'never' ? [] : [{ sessionId: `s-${id}`, userMsgId: `u-${id}`, ts: at }] };
    f.deps.records.set(`s-${id}`, { id: `s-${id}`, dirId: 'dir-1', taskBoundTaskId: id,
      lastWorkAt: new Date(at || 1000).toISOString() });
  }
  const shellTasks = Object.keys(f.board.tasks).map(id => ({ id, dirId: 'dir-1', sessionId: `s-${id}`, ready: true }));
  const result = await f.runtime.evictOldestSafeTask('dir-1', () => shellTasks, () => full);
  assert.deepEqual(result, { evicted: true, taskId: 'safe' });
  assert.equal(f.board.tasks.safe, undefined);
  assert.ok(f.board.deletedTaskIds.includes('safe'));
  assert.ok(f.board.tasks.unsafe && f.board.tasks.pinned && f.board.tasks.active && f.board.tasks.never);
  assert.deepEqual(calls, [
    ['prepare', 'unsafe', ['unsafe'], { force: false, automatic: true }],
    ['prepare', 'safe', ['safe'], { force: false, automatic: true }],
    ['prepare', 'safe', ['safe'], { force: false, automatic: true }],
    ['purge', 'safe', ['safe'], { force: false, automatic: true }],
  ]);
});

test('at the cap, no safe completed candidate refuses admission without deleting anything', async t => {
  const f = harness(t, { getPinnedTaskIds: () => ['old'] });
  f.board.tasks.old.dirId = 'dir-1';
  f.board.tasks.old.status = 'done';
  f.deps.records.set('s-old', { id: 's-old', dirId: 'dir-1', taskBoundTaskId: 'old', lastWorkAt: new Date(1).toISOString() });
  await assert.rejects(f.runtime.evictOldestSafeTask('dir-1',
    () => [{ id: 'old', dirId: 'dir-1', sessionId: 's-old', ready: true }], () => true),
  { code: 'task_shell_task_limit', status: 409 });
  assert.ok(f.board.tasks.old);
  assert.deepEqual(f.purged, []);
});

test('retention preview is read-only and confirmed batch rechecks safety before deleting', async t => {
  const purged = [];
  let pinned = [];
  const shellTasks = ['older', 'newer'].map(id => ({ id, dirId: 'dir-1', ready: true, sessionId: `s-${id}` }));
  const f = mkRuntime({ listShellTasks: () => shellTasks,
    getPinnedTaskIds: () => pinned,
    prepareTaskDelete: async () => {},
    purgeTaskData: async task => { purged.push(task.id); },
  });
  t.after(() => fs.rmSync(path.dirname(f.file), { recursive: true, force: true }));
  const board = f.runtime.getBoard();
  for (const [id, at] of [['older', 1], ['newer', 2]]) {
    board.tasks[id] = { id, dirId: 'dir-1', title: id, status: 'done',
      refs: [{ sessionId: `s-${id}`, userMsgId: `u-${id}`, ts: at }] };
    f.deps.records.set(`s-${id}`, { id: `s-${id}`, dirId: 'dir-1', taskBoundTaskId: id });
  }
  const routes = retiredRoutes(f.runtime.routePorts);
  const pathName = '/api/task-board/directories/:dirId/retention';
  const call = async (method, body) => {
    const res = { statusCode: 200, status(code) { this.statusCode = code; return this; },
      json(value) { this.body = value; return this; } };
    await routes.get(`${method} ${pathName}`)({ params: { dirId: 'dir-1' }, body }, res);
    return res;
  };
  const preview = await call('GET');
  assert.deepEqual(preview.body.tasks.map(task => task.id), ['older', 'newer']);
  assert.deepEqual(purged, []);
  pinned = ['older'];
  const result = await call('POST', { taskIds: preview.body.tasks.map(task => task.id) });
  assert.deepEqual(result.body.deleted, ['newer']);
  assert.deepEqual(result.body.skipped, [{ id: 'older', reason: 'no_longer_eligible' }]);
  assert.deepEqual(purged, ['newer']);
  assert.ok(board.tasks.older);
  assert.equal((await call('POST', { taskIds: ['older', 'older'] })).statusCode, 400);
});

test('a pin added during retention lifecycle preflight prevents the write barrier', async t => {
  let pinned = [];
  let checks = 0;
  const purged = [];
  const shellTasks = [{ id: 'old', dirId: 'dir-1', ready: true, sessionId: 's-old' }];
  const f = mkRuntime({ listShellTasks: () => shellTasks, getPinnedTaskIds: () => pinned,
    prepareTaskDelete: async () => { if (++checks === 2) pinned = ['old']; },
    purgeTaskData: async task => purged.push(task.id) });
  t.after(() => fs.rmSync(path.dirname(f.file), { recursive: true, force: true }));
  const board = f.runtime.getBoard();
  board.tasks.old = { id: 'old', dirId: 'dir-1', title: 'old', status: 'done',
    refs: [{ sessionId: 's-old', userMsgId: 'u-old', ts: 1 }] };
  f.deps.records.set('s-old', { id: 's-old', dirId: 'dir-1', taskBoundTaskId: 'old' });
  // The first preflight is retention's check, the second is inside the
  // lifecycle. A pin placed there must still stop the write barrier.
  const result = await f.runtime.evictOldestSafeTask('dir-1', () => shellTasks, () => true)
    .catch(error => error);
  assert.equal(result.code, 'task_shell_task_limit');
  assert.deepEqual(purged, []);
  assert.equal(board.tasks.old.deleting, undefined);
});

test('retention excludes unfinished archives, live sessions, shared executions and the source task', () => {
  const specs = [
    ['done', { status: 'done' }, 's-done'],
    ['archive-done', { status: 'archived', archivedFromStatus: 'done' }, 's-archive-done'],
    ['archive-active', { status: 'archived', archivedFromStatus: 'active' }, 's-archive-active'],
    ['running', { status: 'done' }, 's-running'],
    ['shared', { status: 'done' }, 's-shared'],
    ['source', { status: 'done' }, 's-source'],
  ];
  const board = { tasks: Object.fromEntries(specs.map(([id, patch, sessionId]) => [id, {
    id, dirId: 'd', refs: [{ sessionId, userMsgId: `u-${id}`, ts: 2 }], ...patch,
  }])) };
  const records = new Map(specs.map(([id, , sessionId]) => [sessionId, {
    id: sessionId, dirId: 'd', taskBoundTaskId: id === 'shared' ? null : id,
    lastWorkAt: new Date(id === 'source' ? 1 : 2).toISOString(),
  }]));
  const result = retentionCandidates({ board, records, dirId: 'd', pinnedIds: [], excludedIds: ['source'],
    shellTasks: specs.map(([id, , sessionId]) => ({ id, dirId: 'd', ready: true, sessionId })),
    getRunState: id => id === 's-running' ? 'running' : 'succeeded',
    isSessionBusy: () => false, taskDirId: task => task.dirId, taskLineageIds: task => [task.id],
  });
  assert.deepEqual(result.map(item => item.id), ['archive-done', 'done']);
  assert.equal(lastInteraction({ refs: [{ sessionId: 's-done', userMsgId: 'u', ts: 42 }] },
    { id: 's-done', lastWorkAt: new Date(9999).toISOString() }), 42,
  'workspace housekeeping must not change the last actual interaction');
});

test('a pin added during preflight prevents eviction', async () => {
  let pinned = [], deleted = 0;
  const board = { tasks: { old: { id: 'old', dirId: 'd', status: 'done',
    refs: [{ sessionId: 's-old', userMsgId: 'u-old', ts: 1 }] } } };
  const records = new Map([['s-old', { id: 's-old', dirId: 'd', taskBoundTaskId: 'old', lastWorkAt: new Date(1).toISOString() }]]);
  const retention = createTaskRetention({ getBoard: () => board, records, getPinnedTaskIds: () => pinned,
    getRunState: () => 'succeeded', taskDirId: task => task.dirId, taskLineageIds: task => [task.id],
    prepareDelete: async () => { pinned = ['old']; }, deleteById: async () => { deleted += 1; },
  });
  await assert.rejects(retention.evict('d', () => [{ id: 'old', dirId: 'd', sessionId: 's-old', ready: true }], () => true),
    { code: 'task_shell_task_limit' });
  assert.equal(deleted, 0);
});

test('parallel admissions share one eviction and recheck capacity', async () => {
  let full = true, deletions = 0, entered, release;
  const started = new Promise(resolve => { entered = resolve; });
  const gate = new Promise(resolve => { release = resolve; });
  const board = { tasks: { old: { id: 'old', dirId: 'd', status: 'done',
    refs: [{ sessionId: 's-old', userMsgId: 'u-old', ts: 1 }] } } };
  const records = new Map([['s-old', { id: 's-old', dirId: 'd', taskBoundTaskId: 'old', lastWorkAt: new Date(1).toISOString() }]]);
  const retention = createTaskRetention({ getBoard: () => board, records,
    getPinnedTaskIds: () => [], getRunState: () => 'succeeded', taskDirId: task => task.dirId,
    taskLineageIds: task => [task.id],
    prepareDelete: async () => { entered(); await gate; },
    deleteById: async () => { deletions += 1; full = false; delete board.tasks.old; },
  });
  const list = () => [{ id: 'old', dirId: 'd', sessionId: 's-old', ready: true }];
  const first = retention.evict('d', list, () => full);
  await started;
  const second = retention.evict('d', list, () => full);
  release();
  assert.deepEqual(await Promise.all([first, second]), [
    { evicted: true, taskId: 'old' }, { evicted: false },
  ]);
  assert.equal(deletions, 1);
});

test('daily retention uses the observation window and rechecks visits before deletion', async () => {
  const day = 24 * 60 * 60 * 1000;
  const enabledAt = day;
  let now = enabledAt + 30 * day;
  const ids = ['old', 'opened-during-cleanup', 'referenced', 'pinned', 'running', 'shared'];
  const board = { tasks: Object.fromEntries(ids.map(id => [id, {
    id, dirId: 'd', status: 'done', updatedAt: 1,
  }])) };
  const records = new Map(ids.map(id => [id, { id, dirId: 'd', taskBoundTaskId: id }]));
  const list = () => ids.map(id => ({ id, dirId: 'd', sessionId: id, ready: true }));
  const activity = new Map([
    ['referenced', { referencedAt: now - day }],
    ['shared', { hasInboundReference: true }],
  ]);
  const deleted = [];
  const retention = createTaskRetention({
    getBoard: () => board, records, getPinnedTaskIds: () => ['pinned'],
    getRunState: id => id === 'running' ? 'running' : 'succeeded',
    taskDirId: task => task.dirId, taskLineageIds: task => [task.id],
    getRetentionStart: () => enabledAt, retentionNow: () => now,
    getRetentionActivity: id => activity.get(id),
    prepareDelete: async () => {},
    deleteById: async (id, options) => {
      if (id === 'opened-during-cleanup') activity.set(id, { visitedAt: now });
      if (!options.guard()) throw Object.assign(new Error('changed'), { code: 'no_longer_eligible' });
      deleted.push(id);
      delete board.tasks[id];
    },
  });
  const directories = new Map([['d', { id: 'd' }]]);
  const logger = { warn: (...args) => assert.fail(args.join(' ')) };
  await retention.sweep(directories, list, logger);
  assert.deepEqual(deleted, [], 'legacy records get a full observation window');
  now += 1;
  await retention.sweep(directories, list, logger);
  assert.deepEqual(deleted, ['old']);
  assert.deepEqual((await retention.preview('d', list)).tasks, []);
});

test('deletion marks and removes every merged identity before history cleanup', async t => {
  const f = harness(t, { purgeTaskData: async (_task, ids) => {
    assert.deepEqual(ids, ['old', 'alias']);
    assert.equal(f.board.tasks.old.deleting, true);
    assert.equal(f.board.tasks.alias.deleting, true);
  } });
  f.board.tasks.alias = { id: 'alias', mergedInto: 'old', status: 'archived', refs: [] };
  assert.equal((await f.call('delete')).body.deleted, true);
  assert.deepEqual(f.board.deletedTaskIds, ['old', 'alias']);
  assert.equal(f.board.tasks.alias, undefined);
});

test('delete reports every workspace risk, then forwards explicit force to cleanup', async t => {
  const calls = [];
  const f = harness(t, {
    prepareTaskDelete: async (_task, _ids, options) => {
      calls.push(['prepare', options]);
      if (!options.force) throw Object.assign(new Error('task_workspace_dirty'), {
        code: 'task_workspace_dirty', reasons: ['task_workspace_dirty', 'task_workspace_unmerged'],
      });
    },
    purgeTaskData: async (_task, ids, options) => calls.push(['purge', ids, options]),
  });
  const refused = await f.call('delete');
  assert.equal(refused.body.error, 'task_workspace_dirty');
  assert.deepEqual(refused.body.reasons, ['task_workspace_dirty', 'task_workspace_unmerged']);
  assert.equal(f.board.tasks.old.deleting, undefined);
  assert.equal(f.board.tasks.old.title, 'Historical task');
  assert.deepEqual(calls, [['prepare', { force: false }]]);

  assert.equal((await f.call('delete', '', { force: true })).body.deleted, true);
  assert.deepEqual(calls, [
    ['prepare', { force: false }],
    ['prepare', { force: true }],
    ['purge', ['old'], { force: true }],
  ]);
});

async function reclaimedWorkspace(t, { ahead = false, planned = false, bound = false } = {}) {
  const exec = require('node:util').promisify(require('node:child_process').execFile);
  const root = fs.mkdtempSync(path.join(require('node:os').tmpdir(), 'multicc-reclaimed-delete-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const git = async (...args) => (await exec('git', args, { cwd: root })).stdout.trim();
  await git('init', '-b', 'main');
  await git('-c', 'user.name=test', '-c', 'user.email=test@local', 'commit', '--allow-empty', '-m', 'initial');
  const worktreePath = path.join(root, 'task-worktree'), branch = 'task-branch';
  if (!planned) {
    await git('worktree', 'add', '-b', branch, worktreePath);
    if (ahead) await exec('git', ['-c', 'user.name=test', '-c', 'user.email=test@local',
      'commit', '--allow-empty', '-m', 'unmerged work'], { cwd: worktreePath });
    await git('worktree', 'remove', worktreePath);
  }
  const task = { id: 'old', dirId: 'd', refs: [], worktreePath, branch, workspaceState: 'hibernated' };
  const record = { ...task, id: 'bound', taskBoundTaskId: task.id };
  const dir = { id: 'd', path: root, baseBranch: 'main' };
  const host = createTaskLifecycleHost({ records: new Map(bound ? [[record.id, record]] : []),
    getBoard: () => ({ tasks: { old: task }, modules: {} }),
    getShell: () => ({ stateTarget: () => ({}), purgeTasks() {} }),
    getHistory: () => [], getState: () => null, getRunState: () => 'idle',
    directories: new Map([['d', dir]]), persist() {} });
  return { root, git, task, dir, host };
}

for (const bound of [false, true]) test(`merged reclaimed workspace passes deletion preflight (bound=${bound})`, async t => {
  const { host, task, git } = await reclaimedWorkspace(t, { bound });
  // A sleeping branch can be behind main; it need not be restored to delete it.
  await git('-c', 'user.name=test', '-c', 'user.email=test@local', 'commit', '--allow-empty', '-m', 'base advanced');
  await host.prepareTaskDelete(task, [task.id], { automatic: true });
  if (!bound) {
    await host.purgeTaskData(task, [task.id]);
    assert.equal(await git('branch', '--list', task.branch), '');
  }
});

test('reclaimed branch with unique commits is reported as unmerged and preserved', async t => {
  const { host, task, git } = await reclaimedWorkspace(t, { ahead: true });
  await assert.rejects(host.prepareTaskDelete(task, [task.id]), { code: 'task_workspace_unmerged' });
  assert.equal(await git('rev-list', '--count', `main..${task.branch}`), '1');
});

test('planned workspace with no checkout or branch can be deleted', async t => {
  const { host, task } = await reclaimedWorkspace(t, { planned: true });
  await host.purgeTaskData(task, [task.id]);
});

test('reclaimed workspace refuses an unavailable base branch', async t => {
  const { host, task, dir, git } = await reclaimedWorkspace(t);
  dir.baseBranch = 'missing-base';
  await assert.rejects(host.prepareTaskDelete(task, [task.id]), { code: 'task_workspace_unverifiable' });
  assert.ok(await git('branch', '--list', task.branch));
});

test('Git read failures cannot make a planned branch appear never created', async t => {
  const { host, task, root } = await reclaimedWorkspace(t, { planned: true });
  fs.renameSync(path.join(root, '.git'), path.join(root, 'unavailable-git'));
  await assert.rejects(host.prepareTaskDelete(task, [task.id]), { code: 'task_workspace_unverifiable' });
});

test('a reclaimed record cannot delete a branch checked out at another path', async t => {
  const { host, task, root, git } = await reclaimedWorkspace(t);
  const other = path.join(root, 'other-checkout');
  await git('worktree', 'add', other, task.branch);
  await assert.rejects(host.prepareTaskDelete(task, [task.id]), { code: 'task_workspace_unverifiable' });
  assert.equal(fs.existsSync(other), true);
});

test('a legacy planned task deletes its own clean worktree without a chat session', async t => {
  const { execFile } = require('node:child_process');
  const exec = require('node:util').promisify(execFile);
  const root = fs.mkdtempSync(path.join(require('node:os').tmpdir(), 'multicc-task-delete-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const git = (...args) => exec('git', args, { cwd: root });
  await git('init', '-b', 'main');
  await git('-c', 'user.name=test', '-c', 'user.email=test@local', 'commit', '--allow-empty', '-m', 'initial');
  const worktreePath = path.join(root, 'task-worktree');
  await git('worktree', 'add', '-b', 'task-branch', worktreePath);
  const task = { id: 'old', dirId: 'd', refs: [], worktreePath, branch: 'task-branch', deleting: true };
  const host = createTaskLifecycleHost({ records: new Map(), getBoard: () => ({ tasks: { old: task }, modules: {} }),
    getShell: () => ({ purgeTasks() {} }), getHistory: () => [], getState: () => null, getRunState: () => 'idle',
    dropHistoryMessages: () => assert.fail('no history to trim'), canDeleteHistory: () => false, deleteHistory: () => assert.fail('no history to delete'), destroySession: () => assert.fail('no dedicated chat'),
    directories: new Map([['d', { id: 'd', path: root, baseBranch: 'main' }]]), persist() {} });
  await host.purgeTaskData(task, ['old']);
  assert.equal(fs.existsSync(worktreePath), false);
  assert.equal((await git('branch', '--list', 'task-branch')).stdout.trim(), '');
});

test('automatic eviction refuses ignored data even when Git reports a clean merged worktree', async t => {
  const { execFile } = require('node:child_process');
  const exec = require('node:util').promisify(execFile);
  const root = fs.mkdtempSync(path.join(require('node:os').tmpdir(), 'multicc-task-auto-evict-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const git = (...args) => exec('git', args, { cwd: root });
  await git('init', '-b', 'main');
  fs.writeFileSync(path.join(root, '.gitignore'), 'private-data/\n');
  await git('add', '.gitignore');
  await git('-c', 'user.name=test', '-c', 'user.email=test@local', 'commit', '-m', 'initial');
  const worktreePath = path.join(root, 'task-worktree');
  await git('worktree', 'add', '-b', 'task-branch', worktreePath);
  fs.mkdirSync(path.join(worktreePath, 'private-data'));
  fs.writeFileSync(path.join(worktreePath, 'private-data', 'draft.txt'), 'keep me');
  const task = { id: 'old', dirId: 'd', refs: [], worktreePath, branch: 'task-branch' };
  const host = createTaskLifecycleHost({ records: new Map(), getBoard: () => ({ tasks: { old: task }, modules: {} }),
    getShell: () => ({ stateTarget: () => ({}) }), getState: () => null, getRunState: () => 'idle',
    directories: new Map([['d', { id: 'd', path: root, baseBranch: 'main' }]]) });
  await assert.rejects(host.prepareTaskDelete(task, ['old'], { automatic: true }), { code: 'task_workspace_ignored' });
  assert.equal(fs.readFileSync(path.join(worktreePath, 'private-data', 'draft.txt'), 'utf8'), 'keep me');
  task.worktreePath = path.join(root, 'missing-checkout');
  await assert.rejects(host.prepareTaskDelete(task, ['old'], { automatic: true }), { code: 'task_workspace_unverifiable' });
  task.worktreePath = worktreePath;
  fs.writeFileSync(path.join(worktreePath, 'new-code.txt'), 'unmerged work');
  await exec('git', ['add', 'new-code.txt'], { cwd: worktreePath });
  await exec('git', ['-c', 'user.name=test', '-c', 'user.email=test@local', 'commit', '-m', 'not merged'], { cwd: worktreePath });
  await assert.rejects(host.prepareTaskDelete(task, ['old'], { automatic: true }), { code: 'task_workspace_unmerged' });
});

test('confirmed task deletion backs up and removes a dirty, ahead worktree', async t => {
  const { execFile } = require('node:child_process');
  const exec = require('node:util').promisify(execFile);
  const root = fs.mkdtempSync(path.join(require('node:os').tmpdir(), 'multicc-task-force-delete-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const git = (...args) => exec('git', args, { cwd: root });
  await git('init', '-b', 'main');
  await git('-c', 'user.name=test', '-c', 'user.email=test@local', 'commit', '--allow-empty', '-m', 'initial');
  const worktreePath = path.join(root, 'task-worktree');
  await git('worktree', 'add', '-b', 'task-branch', worktreePath);
  const gitInWorktree = (...args) => exec('git', args, { cwd: worktreePath });
  fs.writeFileSync(path.join(worktreePath, 'committed.txt'), 'committed\n');
  fs.writeFileSync(path.join(worktreePath, '.gitignore'), 'ignored-repo/\n');
  await gitInWorktree('add', 'committed.txt', '.gitignore');
  await gitInWorktree('-c', 'user.name=test', '-c', 'user.email=test@local', 'commit', '-m', 'task commit');
  fs.appendFileSync(path.join(worktreePath, 'committed.txt'), 'dirty\n');
  fs.writeFileSync(path.join(worktreePath, 'draft.txt'), 'untracked\n');
  const ignoredRepo = path.join(worktreePath, 'ignored-repo');
  fs.mkdirSync(ignoredRepo);
  await exec('git', ['init'], { cwd: ignoredRepo });
  fs.writeFileSync(path.join(ignoredRepo, 'ignored-local-code.txt'), 'not backed up\n');

  const task = { id: 'old', dirId: 'd', refs: [], worktreePath, branch: 'task-branch', deleting: true };
  const host = createTaskLifecycleHost({ records: new Map(), getBoard: () => ({ tasks: { old: task }, modules: {} }),
    getShell: () => ({ purgeTasks() {} }), getHistory: () => [], getState: () => null, getRunState: () => 'idle',
    dropHistoryMessages: () => assert.fail('no history to trim'), canDeleteHistory: () => false, deleteHistory: () => assert.fail('no history to delete'), destroySession: () => assert.fail('no dedicated chat'),
    directories: new Map([['d', { id: 'd', path: root, baseBranch: 'main' }]]), persist() {} });

  await assert.rejects(host.prepareTaskDelete(task, ['old']), error => {
    assert.deepEqual(error.reasons, ['task_workspace_dirty', 'task_workspace_unmerged']);
    return true;
  });
  await host.purgeTaskData(task, ['old'], { force: true });

  assert.equal(fs.existsSync(worktreePath), false);
  assert.equal((await git('branch', '--list', 'task-branch')).stdout.trim(), '');
  const backupRoot = path.join(root, '.git', 'multicc-backups');
  const [operationId] = fs.readdirSync(backupRoot);
  const backup = path.join(backupRoot, operationId);
  assert.equal(fs.existsSync(path.join(backup, 'repository.bundle')), true);
  assert.match(fs.readFileSync(path.join(backup, 'dirty.patch'), 'utf8'), /dirty/);
  assert.equal(fs.readFileSync(path.join(backup, 'untracked', 'draft.txt'), 'utf8'), 'untracked\n');
});

test('manual task title sync updates only its bound session and broadcasts both planes', () => {
  const records = new Map([
    ['bound', { id: 'bound', dirId: 'd1', taskBoundTaskId: 'task-1', label: '旧标题' }],
    ['other', { id: 'other', dirId: 'd1', taskBoundTaskId: 'task-2', label: '别的任务' }],
  ]);
  const workspace = [], chat = [], mutations = [];
  const host = createTaskLifecycleHost({
    records,
    mutate(source, operation) { mutations.push(source); operation(records); },
    workspaceBroadcast: (dirId, event) => workspace.push([dirId, event]),
    chatBroadcast: (sessionId, event) => chat.push([sessionId, event]),
  });

  host.syncTaskTitle({ id: 'task-1', title: '新标题' });

  assert.deepEqual(mutations, ['task.title-rename']);
  assert.equal(records.get('bound').label, '新标题');
  assert.equal(records.get('other').label, '别的任务');
  const event = { type: 'session_updated', sessionId: 'bound', label: '新标题' };
  assert.deepEqual(workspace, [['d1', event]]);
  assert.deepEqual(chat, [['bound', event]]);
});

test('busy tasks are unchanged and failed deletion stays blocked until cleanup retry succeeds', async t => {
  let busy = true, fail = true;
  const f = harness(t, { assertTaskIdle: async () => { if (busy) throw Object.assign(new Error('busy'), { code: 'task_busy' }); },
    purgeTaskData: async () => { if (fail) throw Object.assign(new Error('disk'), { code: 'disk_failure' }); } });
  assert.equal((await f.call('post', '/status', { status: 'archived' })).body.error, 'task_busy');
  assert.equal((await f.call('delete')).body.error, 'task_busy');
  assert.equal((await f.call('delete', '', { force: true })).body.error, 'task_busy');
  assert.equal(f.board.tasks.old.deleting, undefined);
  busy = false;
  assert.equal((await f.call('delete')).body.error, 'disk_failure');
  assert.equal(f.board.tasks.old.deleting, true);
  assert.equal((await f.call('post', '/relocate', { dirId: 'd' })).body.error, 'task_deleting');
  fail = false;
  assert.equal((await f.call('delete')).body.deleted, true);
});

test('a permanent purge refusal rolls back the deleting barrier and names the pinning tasks', async t => {
  const f = harness(t, { purgeTaskData: async () => {
    throw Object.assign(new Error('task-linked history must be retained with its task archive'), {
      code: 'TASK_HISTORY_REFERENCED',
      tasks: [{ id: 'keep', title: '同壳任务', via: 'messages' }],
      taskIds: ['keep'],
    });
  } });
  const res = await f.call('delete');
  assert.equal(res.statusCode, 409);
  assert.equal(res.body.error, 'TASK_HISTORY_REFERENCED');
  assert.deepEqual(res.body.taskIds, ['keep']);
  assert.deepEqual(res.body.tasks, [{ id: 'keep', title: '同壳任务', via: 'messages' }]);
  assert.match(res.body.message, /同一对话中的任务：「同壳任务」/);
  assert.equal(f.board.tasks.old.deleting, undefined, 'barrier rolled back — the card is not wedged');
  assert.equal((await f.call('post', '/status', { status: 'archived' })).statusCode, 200, 'task stays operable');
});

test('archive blocks shell controls and direct admission; purge clears cursor and links without affecting siblings', async t => {
  const tasks = new Map();
  const f = fixture(t, { getTask: id => tasks.get(id) });
  const task = f.runtime.adopt(f.a.id, 'a');
  const sibling = f.runtime.adopt(f.b.id, 'b');
  tasks.set(task.id, { id: task.id, status: 'archived' });
  await assert.rejects(f.runtime.send(f.a.id, { text: 'no', clientMsgId: 'no' }), { code: 'task_archived' });
  assert.equal(f.runtime.guardAdmission('a', 'no', { originContinue: true }).code, 'task_archived');
  assert.equal((await f.runtime.taskEntry(task.id)).readOnly, true);
  f.runtime.purgeTasks([task.id]);
  assert.equal(f.store.get('task', task.id), null);
  assert.equal(f.runtime.chatScope(f.a.id).taskId, null);
  assert.equal(f.runtime.chatScope(f.b.id).taskId, sibling.id);
});

test('purging task history retains messages jointly owned by another task and leaves the source session', async () => {
  const board = { tasks: { old: { id: 'old', deleting: true, refs: [{ sessionId: 's', userMsgId: 'u' }] },
    keep: { id: 'keep', refs: [{ sessionId: 's', userMsgId: 'shared' }] } } };
  const data = new Map([['s', [{ id: 'u', role: 'user', taskId: 'old', content: 'remove' },
    { id: 'shared', role: 'assistant', taskId: 'old', content: 'joint evidence' },
    { id: 'other', role: 'user', taskId: 'keep', content: 'keep' }]]]);
  const records = recordsOf([['s', { id: 's', kind: 'chat', taskState: { taskId: 'old' } }]]);
  const retention = createTaskHistoryRetention({ getBoard: () => board, getRecord: id => records.get(id), loadHistory: id => data.get(id) });
  const service = createChatHistoryService({ ...retention, idFactory: () => 'generated',
    history: { read: id => data.get(id), write: (id, ms) => data.set(id, ms), deleteSession: id => data.delete(id), hasPersistedDelivery: () => false } });
  const host = createTaskLifecycleHost({ records, getBoard: () => board, getShell: () => ({ stateTarget: () => ({}), purgeTasks() {} }),
    getHistory: id => service.read(id), getState: () => null, getRunState: () => 'idle',
    dropHistoryMessages: (id, ids) => service.replace(id,
      service.read(id).filter(message => !ids.includes(message.id)), { reason: 'task-delete' }),
    canDeleteHistory: id => retention.canDeleteSession(id), deleteHistory: id => service.deleteSession(id),
    destroySession: () => assert.fail('source session must remain'), directories: new Map(), persist() {},
    resetTaskState: id => resetTaskState(records, id) });
  await host.purgeTaskData(board.tasks.old, ['old']);
  assert.deepEqual(service.read('s').map(m => m.id), ['shared', 'other']);
  assert.equal(records.has('s'), true);
  assert.deepEqual(records.get('s').taskState, {}, 'the deleted task\'s state is reset');
});

// The structured verdict is computed by Rust's deletionVerdict (see the
// chat-history route tests); this host must only act on `ok` / `reason`.
function historyDeletionHost(verdict) {
  const board = { tasks: { old: { id: 'old', deleting: true } } };
  const data = new Map([['s', [{ id: 'u1', role: 'user', content: 'evidence' }]]]);
  const records = recordsOf([['s', { id: 's', kind: 'chat', dirId: 'd', taskBoundTaskId: 'old',
    taskState: { taskId: 'old' } }]]);
  const service = createChatHistoryService({ idFactory: () => 'generated',
    history: { read: id => data.get(id) || [], write: (id, ms) => data.set(id, ms),
      deleteSession: id => data.delete(id), hasPersistedDelivery: () => false } });
  const calls = { deleted: 0, destroyed: 0 };
  const host = createTaskLifecycleHost({ records, getBoard: () => board,
    getShell: () => ({ stateTarget: () => ({}), purgeTasks() {} }),
    getHistory: id => service.read(id), getState: () => null, getRunState: () => 'idle',
    dropHistoryMessages: () => {},
    canDeleteHistory: () => verdict,
    deleteHistory: id => { calls.deleted += 1; return service.deleteSession(id); },
    destroySession: () => { calls.destroyed += 1; return { ok: true }; },
    directories: new Map(), persist() {}, resetTaskState: id => resetTaskState(records, id) });
  return { host, board, records, data, calls };
}

test('a shared history verdict keeps the session and never deletes shared evidence', async () => {
  const f = historyDeletionHost({ ok: false, reason: 'shared' });
  await f.host.purgeTaskData(f.board.tasks.old, ['old']);
  assert.deepEqual(f.calls, { deleted: 0, destroyed: 0 });
  assert.equal(f.records.has('s'), true, 'the shared session stays with its other owner');
  assert.deepEqual(f.data.get('s').map(m => m.id), ['u1']);
});

test('a referenced history verdict aborts the task deletion and stays retryable', async () => {
  const tasks = [{ id: 'keep', title: '同壳任务', via: 'messages' }];
  const f = historyDeletionHost({ ok: false, reason: 'referenced', tasks, taskIds: ['keep'] });
  await assert.rejects(f.host.purgeTaskData(f.board.tasks.old, ['old']), error => {
    assert.equal(error.code, 'TASK_HISTORY_REFERENCED');
    assert.deepEqual(error.tasks, tasks);
    assert.deepEqual(error.taskIds, ['keep']);
    return true;
  });
  assert.deepEqual(f.calls, { deleted: 0, destroyed: 0 });
  assert.equal(f.records.has('s'), true);
  assert.deepEqual(f.data.get('s').map(m => m.id), ['u1'], 'no accepted history is dropped on refusal');
});

test('a deletable history verdict removes the session and its history', async () => {
  const f = historyDeletionHost({ ok: true });
  await f.host.purgeTaskData(f.board.tasks.old, ['old']);
  assert.deepEqual(f.calls, { deleted: 1, destroyed: 1 });
  assert.equal(f.data.has('s'), false);
  assert.equal(f.records.has('s'), true, 'session teardown owns record disposal, not this host');
});

// Independent frozen owner: never resolves the retired production module.
// Kept in this existing npm test entry, with its existing test-tiers registration.
test('native task lifecycle preserves frozen deletion ordering and failure boundaries', async () => {
  const legacy = require('./helpers/frozen-batch30/task-lifecycle').createTaskLifecycleHost;
  async function trace(create, mode) {
    const log = [];
    const record = { id: 's', dirId: 'd', taskBoundTaskId: 'old', taskState: { taskId: 'old' } };
    const records = new Map([['s', record]]);
    const state = { _currentTaskId: 'old' };
    const task = { id: 'old', title: 'new', refs: [{ sessionId: 's', userMsgId: 'owned' }] };
    const keep = { id: 'keep', refs: [{ sessionId: 's', userMsgId: 'joint' }] };
    const board = { tasks: { old: task, keep } };
    if (mode === 'shared-session') keep.chatSessionId = 's';
    else keep.refs = [];
    const host = create({ records, getBoard: () => board,
      getShell: () => ({ stateTarget: () => ({}), purgeTasks: ids => log.push(['purgeTasks', ids]) }),
      getState: () => state, getRunState: () => mode === 'background' ? 'background' : 'idle',
      isSessionBusy: () => mode === 'busy',
      getHistory: () => [{ id: 'owned', taskId: 'old' }, { id: 'unrelated', taskId: 'keep' }],
      async dropHistoryMessages(id, ids, opts) {
        log.push(['drop', id, ids, opts]);
        if (mode === 'drop-failure') throw Object.assign(Error('disk'), { code: 'DISK' });
      },
      resetTaskState(id) { log.push(['reset', id]); record.taskState = {}; },
      canDeleteHistory(id) {
        log.push(['verdict', id]);
        if (mode === 'boolean-false') return false;
        if (mode === 'unknown') return undefined;
        if (mode === 'referenced') return { ok: false, reason: 'referenced', tasks: [{ id: 'keep' }], taskIds: ['keep'] };
        if (mode === 'shared') return { ok: false, reason: 'shared' };
        return { ok: true };
      },
      async deleteHistory(id) { log.push(['delete', id]); if (mode === 'delete-failure') throw Error('delete disk'); },
      async destroySession(r, d, opts) { log.push(['destroy', r === record, d, opts]); return mode === 'destroy-failure' ? { ok: false, reasons: ['dirty', 'unmerged'] } : { ok: true }; },
      directories: new Map(), persist() { log.push(['persist']); if (mode === 'persist-failure') throw Error('persist disk'); },
    });
    let failure;
    const promise = host.purgeTaskData(task, ['old'], { force: true });
    assert.ok(promise instanceof Promise);
    try { await promise; } catch (e) { failure = { message: e.message, code: e.code, reasons: e.reasons, tasks: e.tasks, taskIds: e.taskIds }; }
    return { log, failure, record, state };
  }
  for (const mode of ['ok', 'background', 'busy', 'shared-session', 'drop-failure', 'boolean-false', 'unknown', 'referenced', 'shared', 'delete-failure', 'destroy-failure', 'persist-failure']) {
    assert.deepEqual(await trace(createTaskLifecycleHost, mode), await trace(legacy, mode), mode);
  }
});

test('native task lifecycle preserves frozen cleanup identity and synchronous title/idle hooks', async () => {
  const legacy = require('./helpers/frozen-batch30/task-lifecycle').createTaskLifecycleHost;
  async function trace(create, mode) {
    const log = [];
    const task = { id: 'old', dirId: 'd', title: 'renamed', worktreePath: '/synthetic/worktree', branch: 'multicc/s' };
    const record = { id: 's', dirId: 'd', taskBoundTaskId: 'old', worktreePath: task.worktreePath, branch: task.branch };
    const records = new Map(mode === 'unowned' ? [] : [['s', record]]);
    if (mode === 'mismatch') record.workspaceOwnerSessionId = 'parent';
    let active = false;
    const host = create({ records, getBoard: () => ({ tasks: { old: task }, modules: {} }),
      getShell: () => ({ stateTarget: () => ({}) }), getState: () => ({}), getRunState: () => 'idle',
      isSessionBusy: () => active,
      getHibernation: () => mode === 'unavailable' ? null : {
        isLocked: id => { log.push(['locked', id]); return mode === 'locked'; },
        async reclaimMergedWorkspace(id, t, remove, complete) {
          log.push(['reclaim', id, t]);
          return complete(await remove());
        },
      },
      mutate(source, fn) { log.push(['mutate', source]); fn(records); },
      workspaceBroadcast: (id, e) => log.push(['workspace', id, e]),
      chatBroadcast: (id, e) => log.push(['chat', id, e]),
    });
    assert.equal(host.assertTaskIdle(task, ['old']), undefined);
    assert.equal(host.syncTaskTitle(task), undefined);
    const result = await host.withTaskWorktreeCleanup(task, async opts => {
      log.push(['remove', opts.sessionId, opts.activeCheck?.()]);
      active = true;
      log.push(['active', opts.activeCheck?.()]);
      return { ok: true };
    }, value => { log.push(['complete', value]); return value; });
    return { log, result, record };
  }
  for (const mode of ['owned', 'unowned', 'mismatch', 'locked', 'unavailable']) {
    assert.deepEqual(await trace(createTaskLifecycleHost, mode), await trace(legacy, mode), mode);
  }
});

test('native lifecycle Git preflight matches frozen proof and refusal semantics without real repositories', async () => {
  const { createRequire } = require('node:module');
  const { runInThisContext } = require('node:vm');
  const frozenFile = path.join(__dirname, 'helpers/frozen-batch30/task-lifecycle.js');
  const frozenSource = fs.readFileSync(frozenFile, 'utf8');
  const binding = require('../src/native/binding');
  async function trace(native, mode) {
    const log = [];
    const task = { id: 'old', dirId: 'd', worktreePath: '/synthetic/absent', branch: 'topic', refs: [] };
    const safety = { ahead: 0, baseBranch: 'main', worktreeMissing: mode.startsWith('missing') };
    if (mode === 'dirty-ahead') Object.assign(safety, { dirty: true, ahead: 2 });
    if (mode === 'nan') safety.ahead = NaN;
    if (mode === 'conflict') safety.conflict = true;
    if (mode === 'no-base' || mode === 'mismatch-no-base') safety.baseBranch = '';
    const git = {
      async gitWorktreeMergeState(d, r) { log.push(['inspect', d, r]); return safety; },
      async gitRun(p, args) {
        log.push(['git', p, args]);
        switch (args[0]) {
          case 'for-each-ref':
            if (mode === 'missing-io') throw Error('git io');
            return mode === 'missing-planned' ? '' : 'refs/heads/topic';
          case 'worktree': return mode === 'missing-checked-out' ? 'branch refs/heads/topic' : '';
          case 'rev-list': return mode === 'missing-ahead' ? '2' : mode === 'missing-invalid' ? 'NaN' : '0';
          case 'symbolic-ref': return mode.startsWith('mismatch') ? 'other' : 'topic';
          case 'merge-base': if (mode === 'ancestor-failure' || mode === 'mismatch-ancestor-failure') throw Error('not ancestor'); return '';
          default: throw Error('unexpected command');
        }
      },
    };
    let create;
    if (native) create = binding.getNative().taskLifecycleApi({ git,
      isOpenRunState: binding.classifyVocab.isOpenRunState, taskDirId: binding.taskBoardCore.taskDirId }).createTaskLifecycleHost;
    else {
      const mod = { exports: {} }, req = createRequire(frozenFile);
      runInThisContext(`(function(require, module, exports) {\n${frozenSource}\n})`, { filename: frozenFile })(
        name => name === '../../../src/native/binding' ? { gitService: git, classifyVocab: binding.classifyVocab, taskBoardCore: binding.taskBoardCore } : req(name), mod, mod.exports);
      create = mod.exports.createTaskLifecycleHost;
    }
    const host = create({ records: new Map(), getBoard: () => ({ tasks: { old: task }, modules: {} }),
      directories: new Map([['d', { id: 'd', path: '/synthetic/base' }]]) });
    let failure;
    try { await host.prepareTaskDelete(task, ['old']); }
    catch (e) { failure = { message: e.message, code: e.code, reasons: e.reasons }; }
    return { log, failure };
  }
  for (const mode of ['clean', 'dirty-ahead', 'nan', 'conflict', 'no-base', 'ancestor-failure', 'mismatch',
    'mismatch-no-base', 'mismatch-ancestor-failure', 'missing-merged', 'missing-planned', 'missing-io',
    'missing-checked-out', 'missing-ahead', 'missing-invalid']) {
    assert.deepEqual(await trace(true, mode), await trace(false, mode), mode);
  }
});


test('purging many non-dedicated sessions clears every task selection before persisting', async () => {
  const task = { id: 'old', refs: [] };
  const records = new Map();
  for (let index = 0; index < 4096; index++) {
    const id = 'shell-' + index;
    records.set(id, { id, taskState: { taskId: task.id } });
  }
  const shell = { stateTarget: () => ({}), purgeTasks() {} };
  let cleared = 0, persisted = 0;
  const host = createTaskLifecycleHost({
    records, getBoard: () => ({ tasks: { old: task } }), getShell: () => shell,
    getHistory: () => [], getState: () => ({}), getRunState: () => 'idle',
    resetTaskState(id) { delete records.get(id).taskState; cleared++; },
    persist() { assert.equal(cleared, records.size); persisted++; },
  });
  await host.purgeTaskData(task, [task.id], { force: true });
  assert.equal(persisted, 1);
});

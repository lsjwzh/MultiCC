'use strict';

const assert = require('node:assert/strict');
const test = require('node:test');
const {
  DEFAULT_HIBERNATE_BATCH_SIZE,
  DEFAULT_HIBERNATE_IDLE_MS,
  createSessionHibernationRuntime,
  evaluateSessionEligibility,
  inferLastWorkAt,
  initializeSessionWorktrees,
  resolveSessionCwd,
} = require('../src/native/binding').sessionHibernation;

const DAY = 24 * 60 * 60 * 1000;
const iso = value => new Date(value).toISOString();

function harness(overrides = {}) {
  let nowMs = overrides.nowMs ?? 20 * DAY;
  const records = overrides.records || new Map();
  const directories = overrides.directories || new Map([
    ['dir-1', { id: 'dir-1', path: '/repo', baseBranch: 'main' }],
  ]);
  const writes = [];
  const events = [];
  const timers = [];
  const git = {
    inspect: async (_dir, record) => ({
      pathExists: record._pathExists !== false,
      branchExists: record._branchExists !== false,
      valid: record._valid !== false,
      code: record._inspectCode || null,
    }),
    detach: async (_dir, record) => {
      if (record._detachError) throw Object.assign(new Error('detach failed'), { code: record._detachError });
      record._pathExists = false;
      return { ok: true, snapshot: 'abc123' };
    },
    thaw: async (_dir, record) => {
      if (record._thawError) throw Object.assign(new Error('thaw failed'), { code: record._thawError });
      record._pathExists = true;
      return { ok: true, worktreePath: `/repo/.multicc-worktrees/${record.id}`, branch: record.branch };
    },
    ...overrides.git,
  };
  const runtime = createSessionHibernationRuntime({
    records,
    directories,
    persistence: overrides.persistence || {
      mutate(source, fn) {
        const value = fn(records);
        writes.push({ source, records: structuredClone([...records.values()]) });
        return value;
      },
    },
    git,
    loadHistory: overrides.loadHistory || (() => []),
    inspectBlockers: overrides.inspectBlockers || (async () => []),
    closePersistent: overrides.closePersistent || (async () => ({ closed: true })),
    updateChatCwd: overrides.updateChatCwd || (() => {}),
    now: () => nowMs,
    setTimeoutFn: fn => { const timer = { fn, unref() {}, cleared: false }; timers.push(timer); return timer; },
    clearTimeoutFn: timer => { timer.cleared = true; },
    onEvent: event => events.push(event),
    idleMs: overrides.idleMs,
    intervalMs: overrides.intervalMs,
    startupDelayMs: overrides.startupDelayMs,
    batchSize: overrides.batchSize,
    awakeLimit: overrides.awakeLimit,
    pathExists: overrides.pathExists,
  });
  return { runtime, records, directories, writes, events, timers, git, setNow: n => { nowMs = n; } };
}

function bound(id, lastWorkAt = iso(10 * DAY), extra = {}) {
  return {
    id, dirId: 'dir-1', kind: 'chat', taskBoundTaskId: `task-${id}`,
    branch: `multicc/${id}`, worktreePath: `/repo/.multicc-worktrees/${id}`,
    createdAt: iso(DAY), workspaceState: 'awake', lastWorkAt, ...extra,
  };
}

test('eligibility starts at the exact idle edge and uses a conservative exclusion table', () => {
  const now = 20 * DAY;
  assert.equal(DEFAULT_HIBERNATE_IDLE_MS, 6 * 60 * 60 * 1000);
  assert.equal(DEFAULT_HIBERNATE_BATCH_SIZE, 16);
  assert.equal(evaluateSessionEligibility(bound('edge', iso(now - DEFAULT_HIBERNATE_IDLE_MS)), { nowMs: now }).eligible, true);
  assert.equal(evaluateSessionEligibility(bound('fresh', iso(now - DEFAULT_HIBERNATE_IDLE_MS + 1)), { nowMs: now }).eligible, false);
  const excluded = [
    { kind: 'terminal' }, { taskBoundTaskId: null }, { taskExecutionSlot: true },
    { ephemeral: true }, { experimentalMode: 'tui' }, { type: 'commander' },
    { type: 'gateway' }, { type: 'worker' }, { type: 'aux' }, { type: 'system' },
    { loginFlow: 'codex-login' }, { triggers: [{ enabled: true }] },
    { workspaceState: 'hibernated' }, { rebaseInProgress: true }, { mergeInProgress: true },
  ];
  for (const patch of excluded) {
    assert.equal(evaluateSessionEligibility(bound('x', iso(now - 8 * DAY), patch), { nowMs: now }).eligible, false, JSON.stringify(patch));
  }
  assert.equal(evaluateSessionEligibility(bound('waiting', iso(now - 8 * DAY), {
    taskState: { classifyState: 'W' },
  }), { nowMs: now }).eligible, true, 'waiting for user is static and may hibernate');
  assert.equal(evaluateSessionEligibility(bound('blocked', iso(now - 8 * DAY)), {
    nowMs: now, blockers: ['scheduler_queue'],
  }).eligible, false);
});

test('legacy lastWorkAt backfill ignores lastActivity and interim rows but includes durable transcript and task times', () => {
  const record = {
    createdAt: iso(DAY),
    lastActivity: iso(19 * DAY),
    taskState: { runStartedAt: 4 * DAY, updatedAt: 5 * DAY },
  };
  const history = [
    { role: 'assistant', ts: 9 * DAY, _interim: true },
    { role: 'assistant', ts: 7 * DAY },
    { role: 'user', ts: 6 * DAY },
  ];
  assert.equal(inferLastWorkAt(record, history), iso(7 * DAY));
  assert.equal(inferLastWorkAt({ createdAt: iso(DAY), lastActivity: iso(19 * DAY) }, []), iso(DAY));
});

test('startup persists legacy lastWorkAt backfill before scanning', async () => {
  const record = bound('legacy', undefined, { lastWorkAt: null, createdAt: iso(DAY) });
  const h = harness({
    records: new Map([[record.id, record]]),
    loadHistory: () => [
      { role: 'assistant', ts: 8 * DAY, interim: true },
      { role: 'user', ts: 6 * DAY },
    ],
  });
  await h.runtime.reconcileStartup();
  assert.equal(record.lastWorkAt, iso(6 * DAY));
  assert.ok(h.writes.some(write => write.source === 'startup.hibernate-last-work-backfill'));
});

test('sweep is oldest-first, bounded and non-reentrant', async () => {
  const records = new Map();
  for (let i = 0; i < 18; i += 1) records.set(`s${i}`, bound(`s${i}`, iso((i + 1) * 30 * 60 * 1000)));
  let gateResolve;
  const gate = new Promise(resolve => { gateResolve = resolve; });
  let detaches = 0;
  const h = harness({ records, git: { detach: async (_dir, record) => {
    detaches += 1;
    if (detaches === 1) await gate;
    record._pathExists = false;
    return { ok: true, snapshot: record.id };
  } } });
  const first = h.runtime.sweep();
  const joined = h.runtime.sweep();
  assert.equal(first, joined, 'concurrent sweeps join the same promise');
  gateResolve();
  const result = await first;
  assert.equal(result.hibernated, 16);
  assert.deepEqual([...records.values()].filter(r => r.workspaceState === 'hibernated').map(r => r.id),
    Array.from({ length: 16 }, (_, index) => `s${index}`));
});

test('sweep skips an unsafe oldest checkout instead of starving safe younger candidates', async () => {
  const records = new Map([
    ['unsafe', bound('unsafe', iso(DAY), { _detachError: 'HIBERNATE_UNKNOWN_IGNORED' })],
    ['safe-a', bound('safe-a', iso(2 * DAY))],
    ['safe-b', bound('safe-b', iso(3 * DAY))],
  ]);
  const h = harness({ records, batchSize: 2 });
  const result = await h.runtime.sweep();
  assert.equal(result.hibernated, 2);
  assert.equal(result.failed, 1);
  assert.equal(records.get('unsafe').workspaceState, 'awake');
  assert.equal(records.get('safe-a').workspaceState, 'hibernated');
  assert.equal(records.get('safe-b').workspaceState, 'hibernated');
});

test('capacity reclaim is directory-scoped, ignores idle age and continues past blockers', async () => {
  const blocked = bound('blocked-old', iso(DAY), { _blocked: true });
  const fresh = bound('fresh-safe', iso(20 * DAY - 1), { dirId: 'dir-1' });
  const other = bound('other-directory', iso(DAY), { dirId: 'dir-2' });
  const records = new Map([blocked, fresh, other].map(record => [record.id, record]));
  const h = harness({
    records,
    directories: new Map([
      ['dir-1', { id: 'dir-1', path: '/repo', baseBranch: 'main' }],
      ['dir-2', { id: 'dir-2', path: '/other', baseBranch: 'main' }],
    ]),
    inspectBlockers: async (_id, record) => record._blocked ? ['active_writer'] : [],
  });
  const result = await h.runtime.reclaimForCapacity({ dirId: 'dir-1', count: 1 });
  assert.equal(result.hibernated, 1);
  assert.equal(result.attempted, 2);
  assert.equal(blocked.workspaceState, 'awake');
  assert.equal(fresh.workspaceState, 'hibernated', 'capacity pressure may reclaim a fresh but inactive checkout');
  assert.equal(other.workspaceState, 'awake', 'another directory cannot pay this directory capacity debt');
});

test('hibernate is idempotent, uses required transitions and records safe failure codes', async () => {
  const records = new Map([
    ['ok', bound('ok', iso(DAY))],
    ['bad', bound('bad', iso(DAY), { _detachError: 'GIT_REFUSED' })],
  ]);
  const h = harness({ records });
  assert.equal((await h.runtime.hibernate('ok')).ok, true);
  assert.equal(records.get('ok').workspaceState, 'hibernated');
  assert.ok(records.get('ok').hibernatedAt);
  assert.equal((await h.runtime.hibernate('ok')).already, true);
  const failed = await h.runtime.hibernate('bad');
  assert.equal(failed.ok, false);
  assert.equal(records.get('bad').workspaceState, 'awake');
  assert.equal(records.get('bad').workspaceStateErrorCode, 'GIT_REFUSED');
  assert.ok(h.writes.some(write => write.source === 'runtime.hibernate.preparing'));
  assert.ok(h.writes.some(write => write.source === 'runtime.hibernate.failed'));
});

test('concurrent admission thaws once, admits after path restore, then persists lastWorkAt', async () => {
  const record = bound('sleeping', iso(DAY), { workspaceState: 'hibernated', _pathExists: false, hibernatedAt: iso(10 * DAY) });
  const records = new Map([[record.id, record]]);
  let thaws = 0;
  const order = [];
  const h = harness({ records, git: { thaw: async (_dir, current) => {
    thaws += 1; order.push('thaw'); current._pathExists = true;
    return { ok: true, worktreePath: `/repo/.multicc-worktrees/${current.id}`, branch: current.branch };
  } } });
  const admit = async () => { order.push('admit'); return { ok: true, queued: false }; };
  const [a, b] = await Promise.all([
    h.runtime.admit(record.id, admit),
    h.runtime.admit(record.id, admit),
  ]);
  assert.equal(a.ok && b.ok, true);
  assert.equal(thaws, 1);
  assert.deepEqual(order, ['thaw', 'admit', 'admit']);
  assert.equal(record.workspaceState, 'awake');
  assert.equal(record.hibernatedAt, null);
  assert.equal(record.lastWorkAt, iso(20 * DAY));
});

test('thaw failure admits nothing, persists error, and never falls back to another cwd', async () => {
  const record = bound('missing', iso(DAY), {
    workspaceState: 'hibernated', _pathExists: false, _branchExists: false,
    _thawError: 'WORKTREE_BRANCH_MISSING',
  });
  const h = harness({ records: new Map([[record.id, record]]) });
  let admitted = 0;
  const result = await h.runtime.admit(record.id, async () => { admitted += 1; return { ok: true }; });
  assert.equal(result.ok, false);
  assert.equal(result.code, 'hibernate_branch_missing');
  assert.equal(result.workspaceUnavailable, true);
  assert.equal(admitted, 0);
  assert.equal(record.workspaceState, 'hibernated');
  assert.equal(record.workspaceStateErrorCode, 'hibernate_branch_missing');
  assert.throws(() => h.runtime.assertAwake(record.id), error => error.code === 'SESSION_HIBERNATED');
});

test('a missing retained branch reaches the recovery port instead of blocking admission up front', async () => {
  const record = bound('recreated', iso(DAY), {
    workspaceState: 'hibernated', _pathExists: false, _branchExists: false,
  });
  let thaws = 0;
  let admissions = 0;
  const h = harness({
    records: new Map([[record.id, record]]),
    git: {
      thaw: async (_dir, current) => {
        thaws += 1;
        current._pathExists = true;
        current._branchExists = true;
        return { ok: true, worktreePath: current.worktreePath, branch: current.branch };
      },
    },
  });
  const result = await h.runtime.admit(record.id, async () => {
    admissions += 1;
    return { ok: true };
  });
  assert.equal(result.ok, true);
  assert.equal(thaws, 1);
  assert.equal(admissions, 1);
  assert.equal(record.workspaceState, 'awake');
});

test('a resident detached or conflicted worktree remains available to its conversation', async () => {
  const record = bound('conflicted', iso(DAY), {
    workspaceState: 'hibernated',
    _pathExists: true,
    _branchExists: true,
    _valid: false,
    _inspectCode: 'WORKTREE_BRANCH_MISMATCH',
  });
  let thaws = 0;
  let admissions = 0;
  const h = harness({
    records: new Map([[record.id, record]]),
    git: { thaw: async () => { thaws += 1; throw new Error('must not replace the resident checkout'); } },
  });
  const result = await h.runtime.admit(record.id, async () => {
    admissions += 1;
    return { ok: true };
  });
  assert.equal(result.ok, true);
  assert.equal(thaws, 0);
  assert.equal(admissions, 1);
  assert.equal(record.workspaceState, 'awake');
  assert.equal(record.workspaceStateErrorCode, 'workspace_branch_mismatch');
});

test('required persistence failure stops before detach or admission', async () => {
  const awake = bound('persist-hibernate', iso(DAY));
  let detaches = 0;
  const failPersistence = { mutate() { const error = new Error('EIO'); error.code = 'SESSION_PERSISTENCE_FAILED'; throw error; } };
  const hibernateHarness = harness({
    records: new Map([[awake.id, awake]]), persistence: failPersistence,
    git: { detach: async () => { detaches += 1; return { ok: true }; } },
  });
  await assert.rejects(hibernateHarness.runtime.hibernate(awake.id), /EIO/);
  assert.equal(detaches, 0);
  assert.equal(awake.workspaceState, 'awake');

  const sleeping = bound('persist-thaw', iso(DAY), { workspaceState: 'hibernated', _pathExists: false });
  const thawHarness = harness({ records: new Map([[sleeping.id, sleeping]]), persistence: failPersistence });
  let admissions = 0;
  await assert.rejects(thawHarness.runtime.admit(sleeping.id, async () => { admissions += 1; return { ok: true }; }), /EIO/);
  assert.equal(admissions, 0);
  assert.equal(sleeping.workspaceState, 'hibernated');

  await assert.rejects(thawHarness.runtime.acquireDelivery(sleeping.id), /EIO/);
  assert.equal(thawHarness.runtime.status().activeOperations, 0);
  await thawHarness.runtime.stop();
});

test('cwd resolution is fail-closed and never falls back to the base repository', () => {
  const directories = new Map([['dir-1', { id: 'dir-1', path: '/repo/main' }]]);
  const cwd = resolveSessionCwd({
    id: 'bound-cold', dirId: 'dir-1', kind: 'chat', workspaceState: 'hibernated',
    worktreePath: '/repo/.multicc-worktrees/bound-cold',
  }, {
    directories, dataRoot: '/private/data', existsSync: () => false, homeDir: () => '/home/user',
  });
  assert.equal(cwd, '/private/data/unavailable-workspaces/bound-cold');
  assert.notEqual(cwd, '/repo/main');
  assert.notEqual(cwd, '/home/user');
});

test('resolveSessionCwd gives login terminals their dedicated gitless cwd', () => {
  const directories = new Map([['dir-1', { id: 'dir-1', path: '/Users/u/Desktop/project' }]]);
  const cwd = resolveSessionCwd({
    id: 'codex-acct-login-a', dirId: 'dir-1', kind: 'terminal', loginFlow: 'codex-login',
    cwd: '/data/login-workspaces/codex-acct-login-a',
  }, {
    directories, dataRoot: '/private/data',
    existsSync: p => p === '/data/login-workspaces/codex-acct-login-a',
    homeDir: () => '/home/user',
  });
  assert.equal(cwd, '/data/login-workspaces/codex-acct-login-a');
  assert.notEqual(cwd, '/Users/u/Desktop/project');
});

test('startup worktree initialization skips sleeping records and requires retained task branches', async () => {
  const records = new Map([
    ['sleeping', bound('sleeping', iso(DAY), { workspaceState: 'hibernated' })],
    ['bound-awake', bound('bound-awake', iso(DAY))],
    ['ordinary', { id: 'ordinary', dirId: 'dir-1', kind: 'chat', createdAt: iso(DAY) }],
    ['login', { id: 'login', dirId: 'dir-1', kind: 'terminal', loginFlow: 'codex-login', cwd: '/data/login-workspaces/login', createdAt: iso(DAY) }],
  ]);
  const calls = [];
  const progress = [];
  const invalidSessions = new Map();
  const result = await initializeSessionWorktrees({
    records, onProgress: row => progress.push(row),
    directories: new Map([['dir-1', { id: 'dir-1', path: '/repo', baseBranch: 'main' }]]),
    invalidSessions,
    realPathOf: value => value,
    isHomeOrAbove: () => false,
    ensureDirGitReady: async () => ({ ok: true }),
    addWorktree: async (_path, id, _base, options) => {
      calls.push({ id, options });
      return { worktreePath: `/repo/.multicc-worktrees/${id}`, branch: `multicc/${id}` };
    },
    existsSync: () => false,
    tmuxHasSession: async () => false,
    tmuxKillSession: async () => {},
    saveDirectories: () => {},
    saveSessions: () => {},
    auxSessionId: '__aux__',
    log: { log() {} },
  });
  assert.deepEqual(progress, [
    { phase: 'worktrees', completed: 0, total: 4 },
    { phase: 'worktrees', completed: 4, total: 4 },
  ]);
  assert.equal(result.built, 2);
  assert.deepEqual(calls.map(call => call.id), ['bound-awake', 'ordinary'], 'login terminals never get a worktree rebuilt');
  assert.equal(calls[0].options.requireExistingBranch, true);
  assert.equal(calls[1].options.requireExistingBranch, undefined);
  assert.equal(records.get('sleeping').worktreePath.includes('sleeping'), true);
});

test('启动仅将任务聊天缺失分支交给正常唤醒，保留其他失效保护', async t => {
  const cases = [
    { name: '任务聊天缺失分支', code: 'WORKTREE_BRANCH_MISSING', patch: {}, recoverable: true },
    { name: '分支不匹配', code: 'WORKTREE_BRANCH_MISMATCH', patch: {}, recoverable: false },
    { name: '其他 Git 错误', code: 'EACCES', patch: {}, recoverable: false },
    { name: '普通聊天缺失分支', code: 'WORKTREE_BRANCH_MISSING', patch: { taskBoundTaskId: null }, recoverable: false },
    { name: '任务终端缺失分支', code: 'WORKTREE_BRANCH_MISSING', patch: { kind: 'terminal' }, recoverable: false },
  ];
  for (const example of cases) await t.test(example.name, async () => {
    const record = bound('startup-recovery', iso(DAY), {
      _pathExists: false, _branchExists: false, cliSessionId: 'retained-native-thread',
      ...example.patch,
    });
    const before = structuredClone(record);
    const records = new Map([[record.id, record]]);
    const invalidSessions = new Map();
    const saved = [];
    const calls = [];
    const h = harness({ records });
    const result = await initializeSessionWorktrees({
      records, directories: h.directories, invalidSessions,
      realPathOf: value => value, isHomeOrAbove: () => false,
      ensureDirGitReady: async () => ({ ok: true }),
      addWorktree: async (_path, id, _base, options) => {
        calls.push({ id, options });
        throw Object.assign(new Error('startup git failure'), { code: example.code });
      },
      existsSync: () => false,
      tmuxHasSession: async () => false, tmuxKillSession: async () => {},
      saveDirectories: () => {},
      saveSessions: source => saved.push({ source, record: structuredClone(record) }),
      log: { log() {} },
    });
    assert.equal(result.built, 0);
    assert.equal(calls.length, 1, '启动不从主分支擅自重建');
    assert.equal(calls[0].options.requireExistingBranch, record.taskBoundTaskId ? true : undefined);
    assert.equal(saved.length, 1, '只有延迟恢复时也必须持久化');
    assert.equal(saved[0].source, 'startup.worktree-migration');
    assert.equal(records.get(record.id), record);
    if (!example.recoverable) {
      assert.equal(result.invalid, 1);
      assert.match(invalidSessions.get(record.id), /^worktree create failed:/);
      assert.deepEqual(record, before);
      return;
    }
    assert.equal(result.invalid, 0);
    assert.equal(invalidSessions.has(record.id), false, '聊天连接不能被启动失效标记挡住');
    assert.deepEqual(saved[0].record, {
      ...before, workspaceState: 'hibernated', workspaceStateErrorCode: 'hibernate_branch_missing',
    }, '保留会话、任务、原生对话及工作区标识');
    let admissions = 0;
    const awake = await h.runtime.admit(record.id, async () => {
      admissions += 1;
      return { ok: true };
    });
    assert.equal(awake.ok, true);
    assert.equal(admissions, 1);
    assert.equal(record.workspaceState, 'awake');
    assert.equal(record.workspaceStateErrorCode, null);
    assert.equal(record.cliSessionId, before.cliSessionId);
    assert.ok(h.events.some(event => event.action === 'thaw' && event.status === 'success'));
  });
});

test('startup reconcile implements the crash matrix without creating a branch', async () => {
  const cases = [
    bound('hp', iso(DAY), { workspaceState: 'hibernating', _pathExists: true }),
    bound('hm', iso(DAY), { workspaceState: 'hibernating', _pathExists: false }),
    bound('tp', iso(DAY), { workspaceState: 'thawing', _pathExists: true }),
    bound('tm', iso(DAY), { workspaceState: 'thawing', _pathExists: false }),
    bound('surprise', iso(DAY), { workspaceState: 'hibernated', _pathExists: true }),
    bound('lost', iso(DAY), { workspaceState: 'hibernated', _pathExists: false, _branchExists: false }),
  ];
  const h = harness({ records: new Map(cases.map(record => [record.id, record])),
    pathExists: record => record._pathExists !== false });
  await h.runtime.reconcileStartup();
  assert.equal(cases[0].workspaceState, 'awake');
  assert.equal(cases[1].workspaceState, 'hibernated');
  assert.equal(cases[2].workspaceState, 'awake');
  assert.equal(cases[3].workspaceState, 'hibernated');
  assert.equal(cases[4].workspaceState, 'awake');
  assert.equal(cases[5].workspaceState, 'hibernated');
  assert.equal(cases[5].workspaceStateErrorCode ?? null, null,
    'admission owns missing-branch recreation; startup does not manufacture a terminal error');
});

test('启动跳过已休眠且签出路径缺失的会话，旧路径和上次错误仍需校对', async () => {
  const sleeping = bound('sleeping', iso(DAY), { workspaceState: 'hibernated', workspaceStateUpdatedAt: iso(DAY) });
  const oldError = { ...sleeping, id: 'stale-error', workspaceStateErrorCode: 'wake_failed' };
  const legacy = { ...sleeping, id: 'legacy', worktreePath: null };
  const invalid = { ...sleeping, id: 'invalid' };
  const rows = [sleeping, oldError, legacy, invalid];
  const inspected = [], progress = [];
  const h = harness({ records: new Map(rows.map(r => [r.id, r])),
    pathExists: r => r === invalid,
    git: { inspect: async (_dir, r) => {
      inspected.push(r.id);
      return { pathExists: r !== oldError, valid: r === legacy };
    } },
  });
  await h.runtime.reconcileStartup(row => progress.push(row));
  assert.deepEqual(inspected, ['stale-error', 'legacy', 'invalid']);
  assert.equal(sleeping.workspaceStateUpdatedAt, iso(DAY));
  assert.equal(invalid.workspaceStateUpdatedAt, iso(DAY));
  assert.equal(oldError.workspaceStateErrorCode, null);
  assert.equal(legacy.workspaceState, 'awake');
  assert.equal(h.writes.length, 2);
  assert.deepEqual(progress, [
    { phase: 'history', completed: 0, total: 4 }, { phase: 'history', completed: 4, total: 4 },
    { phase: 'reconcile', completed: 0, total: 4 }, { phase: 'reconcile', completed: 4, total: 4 },
  ]);
});

test('delivery lease holds the keyed lock through durable admission and touch', async () => {
  const record = bound('due', iso(DAY), { workspaceState: 'hibernated', _pathExists: false });
  const h = harness({ records: new Map([[record.id, record]]) });
  const lease = await h.runtime.acquireDelivery(record.id);
  let swept = false;
  const pendingSweep = h.runtime.hibernate(record.id).then(() => { swept = true; });
  await Promise.resolve();
  assert.equal(swept, false);
  await lease.complete({ accepted: true, durable: true });
  await pendingSweep;
  assert.equal(record.lastWorkAt, iso(20 * DAY));
});

test('non-interim terminal outcomes touch under the session lock and interim events do not', async () => {
  const record = bound('terminal-touch', iso(DAY));
  const h = harness({ records: new Map([[record.id, record]]) });
  assert.equal(await h.runtime.touchTerminal(record.id, { status: 'running', interim: true }), false);
  assert.equal(record.lastWorkAt, iso(DAY));
  assert.equal(await h.runtime.touchTerminal(record.id, { status: 'failed' }), true);
  assert.equal(record.lastWorkAt, iso(20 * DAY));
  assert.ok(h.writes.some(write => write.source === 'runtime.hibernate.terminal'));
});

test('start schedules bounded sweeps and stop clears timers then joins in-flight work', async () => {
  const record = bound('slow', iso(DAY));
  let release;
  let entered;
  const started = new Promise(resolve => { entered = resolve; });
  const h = harness({
    records: new Map([[record.id, record]]), startupDelayMs: 10, intervalMs: 20,
    git: { detach: async (_dir, current) => {
      entered();
      await new Promise(resolve => { release = resolve; });
      current._pathExists = false;
      return { ok: true, snapshot: 'x' };
    } },
  });
  h.runtime.start();
  assert.equal(h.timers.length, 1);
  const running = h.timers[0].fn();
  await started;
  const stopping = h.runtime.stop();
  assert.equal(h.timers[0].cleared, true);
  release();
  await Promise.all([running, stopping]);
  assert.equal(h.runtime.status().stopped, true);
});

test('awake budget hibernates the least-recently-worked excess per directory, including idle worker slots', async () => {
  const records = new Map();
  // Three chats in one directory, budget two: the oldest (a worker slot whose
  // type would exclude it from the idle sweep) must hibernate first.
  const oldest = bound('slot', iso(DAY), { type: 'worker' });
  const middle = bound('middle', iso(2 * DAY));
  const fresh = bound('fresh', iso(3 * DAY));
  for (const record of [oldest, middle, fresh]) records.set(record.id, record);
  const h = harness({
    records,
    idleMs: 0, // idle sweep off: only the budget pass may act
    awakeLimit: 2,
    pathExists: record => record._pathExists !== false,
  });
  const result = await h.runtime.enforceAwakeBudget();
  assert.equal(result.considered, 1);
  assert.equal(result.hibernated, 1);
  assert.equal(records.get('slot').workspaceState, 'hibernated');
  assert.equal(records.get('middle').workspaceState, 'awake');
  assert.equal(records.get('fresh').workspaceState, 'awake');
});

test('awake budget leaves directories at or under the limit untouched and skips running sessions', async () => {
  const running = bound('running', iso(DAY), { taskState: { runState: 'running' } });
  const other = bound('other', iso(2 * DAY));
  const h = harness({
    records: new Map([[running.id, running], [other.id, other]]),
    idleMs: 0,
    awakeLimit: 1,
    pathExists: record => record._pathExists !== false,
  });
  const result = await h.runtime.enforceAwakeBudget();
  // Only 'other' counts toward the budget (running is excluded), so the
  // directory is at the limit and nothing hibernates.
  assert.equal(result.considered, 0);
  assert.equal(other.workspaceState, 'awake');
});

test('detach audit manifest persists deleted unknown ignored files on the record', async () => {
  const record = bound('audit', iso(DAY));
  const h = harness({
    records: new Map([[record.id, record]]),
    idleMs: 0,
    git: { detach: async (_dir, current) => {
      current._pathExists = false;
      return { ok: true, snapshot: 's', removedUnknownIgnored: [{ path: '.env', bytes: 12, mtime: iso(DAY) }] };
    } },
  });
  await h.runtime.hibernate(record.id, { ignoreIdle: true });
  assert.deepEqual(record.hibernateRemovedIgnored, { at: iso(20 * DAY), entries: [{ path: '.env', bytes: 12, mtime: iso(DAY) }] });
});

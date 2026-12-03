'use strict';
// Synthetic host ports: no service, credentials, user DB, process or timer runs.
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const { getNative } = require('../src/native/binding');
const { failure, cleanError } = require('../src/native/binding').taskOrchestration.runtime;

function world(native, scenario = {}) {
  const effects = [], timers = [], rows = new Map();
  const source = { id: 's', kind: 'chat', dirId: 'd', taskState: {} };
  const records = new Map([['s', source]]);
  const task = { id: 'tsk_a', sessionId: 's', dirId: 'd', title: 'A', ready: true };
  const shell = { id: 'sh', currentTaskId: task.id, dirId: 'd' };
  const board = { tasks: {}, deletedTaskIds: [] };
  const live = { isStreaming: false, _activeTurn: { turnId: 'ended' } };
  let rtPorts, pending = null;
  rows.set('task:tsk_a', task); rows.set('shell:sh', shell); rows.set('link:sh:tsk_a', {});
  const store = { get: (kind, id) => rows.get(`${kind}:${id}`), close: () => effects.push('close'),
    shellContextSeed: (...args) => args };
  const scope = { shellId: 'sh', sessionIds: ['s'], activeSessionId: 's' };
  const operations = { overlay: { apply: x => x, get: () => null },
    start: ms => effects.push(['operations.start', ms]), expireOlderThan: () => effects.push('sweep'), purgeShell: id => id };
  const decisions = { start: ms => effects.push(['decisions.start', ms]), record: (...args) => args };
  const rt = {
    owns: () => scenario.unavailable ? null : task, openForSession: () => shell,
    listTasks: () => [task], chatScope: () => scope, view: () => shell,
    ownerOf: () => ({ standalone: false, sourceSessionId: 's' }),
    taskAccess: () => ({ readOnly: false, status: 'active' }),
    guardAdmission: (...args) => ({ args }),
    dispatchFromSession: (...args) => args,
    bindPlannedTask: async () => ({ ownerShellId: 'sh', task, readOnly: scenario.readOnly }),
    detail: async () => ({ execution: { turnId: 'question' } }),
    send: async (...args) => { effects.push(['send', ...args]); return { sessionId: 's', taskId: 'tsk_a' }; },
    sendExplicit: async (...args) => { effects.push(['explicit', ...args]); return { sessionId: 's', taskId: 'tsk_a' }; },
    sendChatInput: async (id, message, target) => ({ id, message, target: target() }),
    independent: { start: () => effects.push('independent.start'), stop: () => effects.push('independent.stop') },
    separation: { heal: async () => effects.push('heal') }, relations: {},
    migrateTaskSessions: async () => ({ migrated: ['tsk_a'], tasks: [task] }),
  };
  const timer = kind => (fn, ms) => {
    effects.push([kind, ms]); const t = { fn, unref: () => effects.push(`${kind}.unref`) }; timers.push(t); return t;
  };
  const ports = {
    createRuntime: p => { effects.push('runtime'); rtPorts = p; return rt; },
    failure, cleanError, createStore: () => { effects.push('store'); return store; },
    createCandidates: () => ({ propose: (...args) => args, latest: id => id }),
    createWorkspace: () => ({ group: id => [id], busy: () => false }),
    createSettings: () => ({ getMode: () => 'suggest' }),
    createOperations: () => operations, createDecisions: () => decisions,
    createTransfer: () => input => input,
    snapshotHistory: (...args) => args, taskDirId: (_board, t) => t.dirId,
    resolveTask: (b, id) => b.tasks[id], taskDomainAsync: async () => [],
    isTerminalLetter: state => state === 'S', rollback: async (...args) => {
      effects.push(['rollback', ...args]); if (scenario.rollbackFails) throw new Error('rollback failed');
    },
    execFile: async (...args) => { effects.push(['exec', ...args]); return { stdout: 'commit\n' }; },
    uuid: () => 'fixed-uuid', collectIndex: (_scope, _read, _state, opts) => ({ target: opts.isTarget('tsk_a'), caps: opts.capabilitiesOf(task) }),
    clearHistory: async (_scope, _read, hide) => { await hide('s', ['m']); return { cleared: true }; },
    historyPage: () => ({ messages: ['page'], hasMore: false }), watchHistory: () => 'subscription',
    createArtifactsMemo: f => f, collectArtifacts: () => [], artifactFileExists: () => false, listDocs: () => [],
    isLocal: req => req.local === true,
    setTimeout: timer('timeout'), setInterval: timer('interval'),
    clearTimeout: () => effects.push('clearTimeout'), clearInterval: () => effects.push('clearInterval'),
  };
  const deps = {
    records, directories: new Map([['d', { path: '/synthetic', baseBranch: 'main' }]]),
    getChatState: () => live, loadHistory: () => scenario.history || [],
    pendingUserInput: () => pending, pendingUserInputAsync: async () => pending,
    getTaskBoard: () => ({ getBoard: () => board, isTaskLifecycleBusy: () => false }),
    getWorkHost: () => ({ isRunActive: () => false, getRunState: () => 'idle', cancelActiveTurn: (...a) => a }),
    getScheduler: () => ({ status: async () => ({ state: 'idle', classifyState: 'S', queued: [], active: null }) }),
    createSessionRecord: async input => {
      effects.push(['create', input]);
      if (scenario.createFails) return { ok: false, code: 'failed' };
      records.set(input.id, { id: input.id, taskBoundTaskId: input.taskBoundTaskId, dirId: 'd',
        workspaceState: scenario.planned ? 'planned' : 'ready', worktreePath: '/synthetic/wt', branch: 'branch' });
      return { ok: true };
    },
    persistRecords: (label, fn) => {
      effects.push(['persist', label]); if (scenario.persistFails) throw new Error('persist failed'); return fn(records);
    },
    resetChatState: id => effects.push(['reset', id]), hideHistory: async (...a) => effects.push(['hide', ...a]),
    attributionQueueIntervalMs: 77,
  };
  let api;
  if (native) api = getNative().taskShellOwnerApi(ports);
  else {
    const binding = {
      getNative, createCandidateStore: ports.createCandidates,
      classifyVocab: { isTerminalLetter: ports.isTerminalLetter },
      taskDomainHost: { createAttributionSettingsFromEnv: ports.createSettings, taskDomainAsync: ports.taskDomainAsync },
      taskBoardCore: { taskDirId: ports.taskDirId, resolveTask: ports.resolveTask },
      taskShellContext: { snapshotHistory: ports.snapshotHistory }, gitService: { gitWorktreeRollbackCreate: ports.rollback },
      requestLocality: { isLocalRequest: ports.isLocal }, docsRegistry: { list: ports.listDocs },
      taskShellPorts: {
        store: { createTaskShellStore: ports.createStore }, workspace: { createShellWorkspaceHost: ports.createWorkspace },
        transfer: { createSeparationTransfer: ports.createTransfer }, index: { collectTaskIndex: ports.collectIndex },
        history: { clearShellHistory: ports.clearHistory, shellHistoryPage: ports.historyPage, watchShellHistory: ports.watchHistory },
        artifacts: { createArtifactsMemo: ports.createArtifactsMemo, collectTaskArtifacts: ports.collectArtifacts, artifactFileExists: ports.artifactFileExists },
      },
    };
    const module = { exports: {} };
    const requirePort = name => {
      if (name.endsWith('/native/binding')) return binding;
      if (name.endsWith('/runtime')) return { createTaskShellRuntime: ports.createRuntime, failure, cleanError };
      if (name.endsWith('/task-operations')) return { createTaskOperations: ports.createOperations };
      if (name.endsWith('/attribution-decisions')) return { createAttributionDecisions: ports.createDecisions };
      if (name === 'node:crypto') return { randomUUID: ports.uuid };
      if (name === 'node:util') return { promisify: () => ports.execFile };
      if (name === 'node:child_process') return { execFile() {} };
      throw new Error(`unexpected frozen dependency ${name}`);
    };
    vm.runInNewContext(fs.readFileSync(require.resolve('./helpers/legacy-task-shell-host'), 'utf8'), {
      module, require: requirePort, console, setTimeout: ports.setTimeout, setInterval: ports.setInterval,
      clearTimeout: ports.clearTimeout, clearInterval: ports.clearInterval,
    });
    api = module.exports;
  }
  const host = api.createTaskShellHost(deps);
  return { host, api, effects, records, source, board, live, timers,
    get runtimePorts() { return rtPorts; }, setPending: value => { pending = value; } };
}
const plain = value => JSON.parse(JSON.stringify(value));
async function capture(work) {
  try { return { value: await work() }; }
  catch (error) { return { error: { code: error.code, message: error.message, status: error.status } }; }
}
test('native shell owner matches frozen host admission, identities, promises and mount order', async () => {
  async function run(native) {
    const w = world(native), h = w.host;
    if (native) {
      assert.equal(h.taskEmployeeId('tsk_a'), null);
      assert.equal(typeof h.updateReceiptText, 'function');
    }
    // The employee lookup, assignment and receipt-text sync are new production
    // ports (employee-host migration); compare the shared surface to the frozen
    // host without changing that independent oracle.
    const newPorts = ['assignEmployee', 'taskEmployeeId', 'updateReceiptText'];
    const values = [Object.keys(w.host).filter(key => !newPorts.includes(key)).sort()];
    values.push(h.accepts('s'), h.accepts('missing'), h.open('s'), h.taskSummary('tsk_a'), h.taskIndex('sh'));
    w.board.deletedTaskIds.push('tsk_a'); values.push(h.guardAdmission('s', 'go', { taskId: 'tsk_a' }));
    w.board.deletedTaskIds.length = 0;
    values.push(await h.sendFromSession('s', 'answer', { userInputRequestId: 'q', unattendedSystem: true, voice: { raw: 'voice' } }));
    values.push(await h.sendFromSession('s', 'go', { taskId: 'tsk_a', taskStart: true }));
    values.push(await h.sendTaskMessage('tsk_a', 'fixed'));
    values.push(await h.sendClientInput('s', { clientMsgId: 'c' }, 'sh'));
    values.push(await w.runtimePorts.getExecution('s'));
    values.push(await capture(() => w.runtimePorts.cancel('s', 'ended')));
    w.setPending({ turnId: 'q', resolved: false }); values.push(await w.runtimePorts.getExecution('s'));
    values.push(await w.runtimePorts.cancel('s', 'q'));
    values.push(await h.clearChatHistory('sh', 's', 0));
    const routes = [];
    h.mountRoutes({ post: (path, handler) => routes.push([path, handler]) });
    assert.equal(routes.length, 1);
    await w.timers[0].fn();
    values.push(await h.migrateTaskSessions(), w.records.get('s').taskBoundTaskId);
    h.close();
    return plain({ values, effects: w.effects });
  }
  assert.deepEqual(await run(true), await run(false));
});
test('native shell creation and cancellation preserve failure boundaries', async () => {
  for (const scenario of [{}, { planned: true }, { createFails: true }, { rollbackFails: true }, { persistFails: true }, { history: ['existing'] }]) {
    async function run(native) {
      const w = world(native, scenario); w.host.open('s');
      const p = w.runtimePorts;
      const creation = p.createExecution({ id: 'tsk_new', sessionId: 'task-new', dirId: 'd', title: 'new' }, { cli: 'codex' });
      assert.equal(typeof creation.then, 'function');
      const created = await capture(() => creation);
      const discarded = await capture(() => p.discardExecution('task-new', { taskId: 'tsk_new' }));
      const remaining = [...w.records.keys()]; w.host.close();
      return plain({ created, discarded, remaining, effects: w.effects });
    }
    assert.deepEqual(await run(true), await run(false), JSON.stringify(scenario));
  }
});
test('native shell transport preserves local gate, microtask deferral and refusal facts', async () => {
  async function run(native) {
    const w = world(native), out = [];
    let handler, calls = 0;
    w.api.mountTaskShellHostRoute({ post: (_path, fn) => { handler = fn; } }, {
      getRuntime: () => ({ view: () => { calls++; throw Object.assign(new Error('Bearer private'), {
        code: 'refused', status: 409, conflicts: ['a'], detail: { why: 'busy' }, receiptId: 'r', taskId: 't', notDelivered: true,
      }); } }),
    });
    for (const [local, body] of [[false, { op: 'view' }], [true, []], [true, { op: 'view', shellId: 'sh' }]]) {
      const res = { statusCode: 200, status(n) { this.statusCode = n; return this; }, json(v) { this.body = v; return this; } };
      const before = calls, result = handler({ local, body }, res);
      assert.equal(calls, before, 'handler defers runtime calls');
      await result; out.push([res.statusCode, res.body]);
    }
    return plain({ calls, out });
  }
  assert.deepEqual(await run(true), await run(false));
});

test('shell dispatch forwards a missing session and owned artifacts avoid the record fallback', () => {
  for (const native of [false, true]) {
    const { host, records } = world(native);
    try {
      assert.deepEqual(host.dispatchFromSession(), [undefined]);
      assert.deepEqual(host.dispatchFromSession('s', 'text', 1, 2), ['s', 'text', 1, 2]);
      records.get = () => { throw new Error('unexpected fallback lookup'); };
      assert.equal(host.artifactTaskId('s'), 'tsk_a');
    } finally {
      host.close();
    }
  }
});

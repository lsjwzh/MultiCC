'use strict';

// Frozen batch-27 oracle: response shapes, mutations, lazy getters and ordered
// effects are compared through fake transports; no real session/process is used.
const test = require('node:test');
const assert = require('node:assert/strict');
const legacy = require('./helpers/frozen-session-lifecycle-batch27');
const native = require('../src/native/binding').sessionLifecycle;
const { buildDeps } = require('./helpers/session-routes-scripted-world');
const record = { id: 's1', dirId: 'd1', kind: 'chat', cli: 'claude', cliSessionId: 'thread' };
const dirs = [{ id: 'd1', path: '/one' }, { id: 'd2', path: '/two' }];
const fail = () => { throw new Error('injected failure'); };
const rejected = () => Promise.reject(new Error('injected failure'));

async function run(api, spec) {
  const bag = buildDeps({ records: [{ ...record, ...spec.record }], directories: dirs, ...spec.world });
  const d = bag.deps.lifecycle, trace = bag.effects.calls, routes = new Map();
  const note = (call, ...args) => trace.push({ call, args });
  const move = d.gitRelocateWorktree;
  d.gitRelocateWorktree = async (from, to, rec, opts) => {
    note('move.begin', opts.force, opts.active, opts.carry);
    if (opts.activeCheck) note('activeCheck', opts.activeCheck());
    if (spec.blockMove) return { ok: false, blocked: true };
    await opts.beforeRemove();
    note('move.remove');
    if (spec.moveReject) throw new Error('move failed');
    return move(from, to, rec, opts);
  };
  d.replay = { clear: id => note('replay.clear', id), drop: id => note('replay.drop', id) };
  if (spec.backgroundThrows) d.hasLiveBackgroundTasks = fail;
  if (spec.cancelFail) d.getSessionWorkHost = () => ({ cancelActiveTurn: spec.cancelFail === 'sync' ? fail : rejected });
  if (spec.cancelDeferred) d.getSessionWorkHost = () => ({ cancelActiveTurn: async () => {
    note('cancel.begin'); await Promise.resolve(); note('cancel.end'); return { ok: true };
  } });
  if (spec.noWorkHost) delete d.getSessionWorkHost;
  if (spec.closeFail) d.getChatStream = () => ({ status: () => null, close: fail });
  if (spec.spawnFail) d.createSession = spec.spawnFail === 'sync' ? fail : rejected;
  if (spec.addFail) d.gitWorktreeAdd = spec.addFail === 'sync' ? fail : rejected;
  if (spec.stopFail) d.stopOutputCapture = rejected;
  if (spec.persistFail) d.sessionPersistence.mutate = (reason, fn) => {
    note('persist.begin', reason);
    const before = structuredClone([...d.persistedSessions]);
    try { fn(d.persistedSessions); throw new Error('persist failed'); }
    catch (error) {
      for (const [id, saved] of before) {
        const current = d.persistedSessions.get(id);
        if (current) { for (const key of Object.keys(current)) delete current[key]; Object.assign(current, saved); }
        else d.persistedSessions.set(id, saved);
      }
      note('persist.rollback'); throw error;
    }
  };
  for (const cs of d.chatSessions.values()) {
    cs._activeRunner = { providerAttempt: { routeAttemptId: 'attempt' } };
    cs.claudeProc = { kill: signal => note('kill', signal) };
  }
  const runtime = api.createSessionLifecycleRuntime(d);
  const mounted = runtime.mountRoutes({
    delete: (path, handler) => routes.set('DELETE ' + path, handler),
    post: (path, handler) => routes.set('POST ' + path, handler),
  });
  assert.equal(mounted, runtime);
  let promise, result, error;
  const res = { statusCode: 200, status(n) { this.statusCode = n; return this; }, json(body) { this.body = body; return this; } };
  try {
    if (spec.release) result = runtime.releaseTaskBoundSession('s1');
    else if (spec.direct) result = runtime.relocateSessionWorkspace('s1', 'd2', spec.opts);
    else result = routes.get((spec.method || 'POST') + ' /api/sessions/:id' + (spec.route || ''))({
      params: { id: 's1' }, body: spec.body || {}, query: spec.query || {},
    }, res);
    promise = typeof result?.then === 'function';
    assert.equal(promise, true, 'public async operations must always return a Promise');
    result = await result;
  } catch (e) { result = undefined; error = { name: e.name, message: e.message }; }
  const chats = [...d.chatSessions].map(([id, cs]) => [id, {
    isStreaming: cs.isStreaming, lineBuf: cs.lineBuf, currentAssistantText: cs.currentAssistantText,
    currentToolCalls: cs.currentToolCalls, activeTurn: cs._activeTurn, activeRunner: cs._activeRunner,
    hasProc: !!cs.claudeProc,
  }]);
  assert.deepEqual([...routes.keys()], ['DELETE /api/sessions/:id', 'POST /api/sessions/:id/relocate',
    'POST /api/sessions/:id/restart', 'POST /api/sessions/:id/restart-spawn']);
  if (!spec.persistFail && !spec.moveReject && !spec.stopFail) assert.equal(error, undefined);
  return { promise, returnKind: result === res ? 'response' : result === undefined ? 'undefined' : 'value', result: spec.direct || spec.release ? result : undefined, error,
    response: { status: res.statusCode, body: res.body }, trace, records: [...d.persistedSessions],
    sessions: [...d.sessions.keys()], chats, invalid: [...d.invalidSessions], routes: [...routes.keys()] };
}

const materialized = { worktreePath: '/old', branch: 'old' };
for (const [name, spec] of [
  ['delete missing', { method: 'DELETE', world: { records: [] } }],
  ['delete commander despite force', { method: 'DELETE', record: { type: 'commander' }, query: { force: '1' } }],
  ['delete task binding', { method: 'DELETE', record: { taskBoundTaskId: 'task' } }],
  ['delete task forced', { method: 'DELETE', record: { taskBoundTaskId: 'task' }, body: { force: true } }],
  ['delete blocked cascade', { method: 'DELETE', world: { answers: { destroySessionCascade: { ok: false, code: 'TASK_HISTORY_REFERENCED' } } } }],
  ['delete active only', { method: 'DELETE', world: { records: [], sessions: { s1: { clients: 2 } }, chats: { s1: {} } } }],
  ['delete persistence rollback', { method: 'DELETE', persistFail: true }],
  ['relocate requires target', { route: '/relocate' }],
  ['relocate planned', { direct: true }],
  ['relocate unchanged', { route: '/relocate', body: { dirId: 'd1' } }],
  ['relocate missing target', { route: '/relocate', body: { dirId: 'absent' } }],
  ['relocate missing disk', { direct: true, world: { missingPaths: ['/two'] } }],
  ['relocate failed readiness', { direct: true, world: { answers: { ensureDirGitReady: { ok: false, reason: 'not git' } } } }],
  ['relocate background probe fails closed', { direct: true, backgroundThrows: true }],
  ['relocate moves with carry', { direct: true, record: materialized, opts: { carry: true } }],
  ['relocate forced teardown', { direct: true, record: materialized, opts: { force: true }, world: { sessions: { s1: {} }, chats: { s1: {} } } }],
  ['blocked move does not teardown', { direct: true, record: materialized, opts: { force: true }, blockMove: true, world: { sessions: { s1: {} }, chats: { s1: {} } } }],
  ['move rejection does not mutate', { direct: true, record: materialized, moveReject: true }],
  ['move persistence rollback', { direct: true, record: materialized, persistFail: true }],
  ['move terminal spawn sync failure', { direct: true, record: { ...materialized, kind: 'terminal' }, spawnFail: 'sync' }],
  ['move terminal spawn rejection', { direct: true, record: { ...materialized, kind: 'terminal' }, spawnFail: 'async' }],
  ['restart missing', { route: '/restart', world: { records: [] } }],
  ['restart refuses chat', { route: '/restart' }],
  ['restart terminal', { route: '/restart', record: { kind: 'terminal' }, world: { sessions: { s1: { clients: 2 } } } }],
  ['restart stop failure', { route: '/restart', record: { kind: 'terminal' }, world: { sessions: { s1: {} } }, stopFail: true }],
  ['restart recreate sync failure', { route: '/restart', record: { kind: 'terminal' }, addFail: 'sync' }],
  ['restart recreate rejection', { route: '/restart', record: { kind: 'terminal' }, addFail: 'async' }],
  ['restart spawn sync failure', { route: '/restart', record: { kind: 'terminal' }, spawnFail: 'sync' }],
  ['restart spawn rejection', { route: '/restart', record: { kind: 'terminal' }, spawnFail: 'async' }],
  ['spawn cancellation must settle first', { route: '/restart-spawn', world: { chats: { s1: {} } }, cancelDeferred: true }],
  ['spawn cancellation sync failure', { route: '/restart-spawn', world: { chats: { s1: {} } }, cancelFail: 'sync' }],
  ['spawn cancellation rejection', { route: '/restart-spawn', world: { chats: { s1: {} } }, cancelFail: 'async' }],
  ['spawn without host', { route: '/restart-spawn', world: { chats: { s1: {} } }, noWorkHost: true }],
  ['spawn close failure', { route: '/restart-spawn', world: { chats: { s1: {} } }, closeFail: true }],
  ['spawn archive', { route: '/restart-spawn', record: { cli: 'codex' }, world: { answers: { codexGuard: { action: 'archived', archived: [{ file: 'rollout', sizeBytes: 16, archivedTo: 'backup', ignored: true }] } } } }],
  ['release keeps history', { release: true }],
]) {
  test('lifecycle frozen differential: ' + name, async () => {
    assert.deepEqual(await run(native, spec), await run(legacy, spec));
  });
}

test('lifecycle factory validates every required port synchronously', () => {
  for (const key of ['replay', 'sessions', 'chatSessions', 'persistedSessions', 'directories', 'invalidSessions',
    'sessionPersistence', 'fs', 'getChatStream', 'hasLiveBackgroundTasks', 'reapBackgroundTasks', 'asyncHandler',
    'destroySessionCascade', 'tmuxKillSession', 'appendEvent', 'ensureDirGitReady', 'gitRelocateWorktree',
    'gitWorktreeAdd', 'broadcastTo', 'stopOutputCapture', 'assignKillReason', 'finishProviderAttempt',
    'createSession', 'cwdForSession', 'cleanupPushMonitor', 'getSessionGitRuntime']) {
    const errors = [legacy, native].map(api => {
      const d = buildDeps().deps.lifecycle; delete d[key];
      try { api.createSessionLifecycleRuntime(d); assert.fail('missing port accepted: ' + key); }
      catch (error) { return { name: error.name, message: error.message }; }
    });
    assert.equal(errors[0].name, 'TypeError');
    assert.deepEqual(errors[1], errors[0]);
  }
});

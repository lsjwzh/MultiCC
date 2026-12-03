'use strict';

// POST /api/sessions/:id/restart-spawn — the chat counterpart to the
// terminal-only /restart. It exists because "refresh the session list" cannot
// fix a session whose CLI process and whose in-memory runtime state disagree:
// the list re-reads the same stale state and the session keeps refusing work.
//
// The invariant that matters most here is ORDER. The scheduler slot has to be
// released through the canonical cancel BEFORE the process is destroyed —
// cancel the other way round and the scheduler is left parked on a turn whose
// runner has already vanished, which is the stuck state this route is for.

const assert = require('node:assert/strict');
const test = require('node:test');

const { createSessionLifecycleRuntime } = require('../src/native/binding').sessionLifecycle;
const { createTestChatHub } = require('./helpers/native-chat-hub');

function fakeApp() {
  const routes = new Map();
  const register = method => (route, handler) => routes.set(`${method} ${route}`, handler);
  return { routes, post: register('POST'), delete: register('DELETE') };
}

async function invoke(handler, { params = {}, body = {}, query = {} } = {}) {
  const response = { statusCode: 200, body: undefined };
  const res = {
    status(code) { response.statusCode = code; return this; },
    json(value) { response.body = value; return this; },
  };
  await handler({ params, body, query }, res);
  return response;
}

function fixture({
  chat, persisted, workHost = true, streamStatus, closeThrows = false,
  codexRolloutGuard, cascadeResult, backgroundActive = false,
} = {}) {
  const calls = [];
  const events = [];
  const chatSessions = new Map();
  const persistedSessions = new Map();
  if (chat) chatSessions.set('s1', chat);
  if (persisted) persistedSessions.set('s1', persisted);
  // A real native replay buffer + client membership: the restart reset and the
  // delete cascade drive the same RustWsHost the product drives.
  const { hub, attach } = createTestChatHub();

  const chatStream = {
    status: () => (streamStatus === undefined
      ? { alive: true, busy: true, queued: 2, started: true, pid: 4242 }
      : streamStatus),
    close: id => {
      calls.push(`close:${id}`);
      if (closeThrows) throw new Error('close boom');
    },
  };
  const sessionWorkHost = {
    cancelActiveTurn: async (id, opts) => {
      calls.push(`cancel:${id}:${opts.reason}`);
      return { ok: true, classifyState: 'E' };
    },
  };
  let liveBackground = backgroundActive;

  const app = fakeApp();
  let pushRuntime;
  const { hostPushMonitorCleanup } = require('../src/native/binding').getNative();
  const runtime = createSessionLifecycleRuntime({
    sessions: new Map(), chatSessions, persistedSessions,
    directories: new Map([
      ['d1', { id: 'd1', path: '/tmp/d1' }],
      ['d2', { id: 'd2', path: '/tmp/d2' }],
    ]),
    invalidSessions: new Map(),
    sessionPersistence: { mutate: (_reason, fn) => fn(persistedSessions) },
    getChatStream: () => chatStream,
    hasLiveBackgroundTasks: () => liveBackground,
    reapBackgroundTasks: (id, reason) => {
      if (!liveBackground) return 0;
      liveBackground = false;
      calls.push(`reap:${id}:${reason}`);
      return 1;
    },
    getSessionWorkHost: () => (workHost ? sessionWorkHost : null),
    asyncHandler: handler => handler,
    destroySessionCascade: async record => { calls.push(`cascade:${record.id}`); return cascadeResult || { ok: true }; },
    tmuxKillSession: async () => {},
    appendEvent: (...args) => events.push(args),
    ensureDirGitReady: async () => ({ ok: true }),
    gitRelocateWorktree: async (_oldDir, _targetDir, _record, options) => {
      if (options?.activeCheck) assert.equal(await options.activeCheck(), false);
      if (options?.beforeRemove) await options.beforeRemove();
      return { ok: true, worktreePath: '/tmp/wt-2', branch: 'b-2' };
    },
    gitWorktreeAdd: async () => ({ worktreePath: '/tmp/wt', branch: 'b' }),
    fs: { existsSync: () => true },
    broadcastTo: () => {},
    stopOutputCapture: async () => {},
    assignKillReason: () => {},
    finishProviderAttempt: (attempt, facts) => {
      calls.push(`finish:${attempt.routeAttemptId}:${facts.reasonCode}`);
      return { ok: true };
    },
    createSession: async () => {},
    cwdForSession: () => '/tmp/d1',
    cleanupPushMonitor: hostPushMonitorCleanup(() => pushRuntime),
    sessionGitRuntime: { isWorktreeActive(id) { assert.equal(id, 's1'); return false; } },
    codexRolloutGuard,
    replay: hub,
  });
  pushRuntime = { cleanup() { assert.equal(this, pushRuntime); } };
  runtime.mountRoutes(app);

  const handler = app.routes.get('POST /api/sessions/:id/restart-spawn');
  assert.ok(handler, 'restart-spawn route is mounted');
  const deleteHandler = app.routes.get('DELETE /api/sessions/:id');
  assert.ok(deleteHandler, 'DELETE route is mounted');
  const relocateHandler = app.routes.get('POST /api/sessions/:id/relocate');
  assert.ok(relocateHandler, 'relocate route is mounted');
  return {
    handler, deleteHandler, relocateHandler, runtime,
    calls, events, chatSessions, persistedSessions, hub, attach,
  };
}

function liveChatSession() {
  return {
    cli: 'claude',
    isStreaming: true,
    claudeProc: { kill() { this.killed = true; }, killed: false },
    lineBuf: 'half a json line',
    currentAssistantText: 'partial reply',
    currentToolCalls: [{ name: 'Bash' }],
    _activeTurn: { turnId: 't1' },
    _activeRunner: {
      runnerId: 'r1',
      providerAttempt: { sessionId: 's1', routeAttemptId: 'attempt-1' },
    },
  };
}

test('persisted cascade waits for worktree, terminal, provider and history teardown in order', async () => {
  const { sessionCascadeDisposer } = require('../src/native/binding').getNative();
  const record = { id: 's', worktreePath: '/repo/worktree', branch: 'multicc/s' };
  const records = new Map([['s', record]]);
  const calls = [];
  const note = name => (...args) => { calls.push(name); return args[0]; };
  const sessions = new Map([['s', {
    exitCheckTimer: 1, captureTimer: 2, clients: new Set([{ terminate: note('client') }]),
  }]]);
  const chatSessions = new Map([['s', {
    _activeRunner: { providerAttempt: {} }, claudeProc: { kill: note('signal') },
  }]]);
  const invalidSessions = new Map([['s', 'stale']]);
  const workspaceStatus = new Map([['s', {}]]);
  let ownsWorktree = true;
  const destroy = sessionCascadeDisposer({
    persistedSessions: records, invalidSessions, chatSessions, getSessions: () => sessions,
    getHistoryService: () => ({ assertCanDeleteSession: note('preflight') }),
    slotOwnsWorktree: () => ownsWorktree,
    async gitWorktreeRemove(_path, _worktree, _branch, options) {
      assert.equal(options.force, true);
      calls.push('worktree');
      return { ok: true, operationId: 'op', queueDepth: 1 };
    },
    clearInterval: timer => calls.push(timer), cleanupPushMonitor: note('push'),
    stopOutputCapture: async () => calls.push('stop-output'), tmuxKillSession: async () => calls.push('tmux'),
    assignKillReason: note('reason'), getProviderAttempts: () => ({ finishAttempt: note('attempt') }),
    getBackgroundTasks: () => ({ reapSessionShadows: note('reap'), stopSession: note('background') }),
    getChatStream: () => ({ close: note('stream') }), chatReplay: { drop: note('replay') },
    getWaitInjector: () => ({ cancelForSession: note('wait') }),
    getOrchestration: () => ({ cancelForSession: async () => calls.push('orchestration') }),
    getShare: () => ({ removeForSession: note('share') }),
    getHistoryRuntime: () => ({ removeSession: async () => calls.push('history') }),
    teardownTriggers: note('triggers'), purgeNotesForSession: note('notes'), getWorkspaceStatus: () => workspaceStatus,
  });
  const result = await destroy(record, { path: '/repo', baseBranch: 'main' }, { force: true, removeRecord: false });
  assert.deepEqual(result, { ok: true, operationId: 'op', queueDepth: 1, backup: null });
  assert.deepEqual(calls, [
    'preflight', 'worktree', 1, 2, 'push', 'stop-output', 'tmux', 'client',
    'reason', 'attempt', 'reap', 'signal', 'stream', 'replay', 'background', 'wait',
    'orchestration', 'share', 'history', 'triggers', 'notes',
  ]);
  assert.equal(records.get('s'), record);
  for (const map of [sessions, chatSessions, invalidSessions, workspaceStatus]) assert.equal(map.has('s'), false);
  ownsWorktree = false;
  assert.deepEqual(await destroy(record, { path: '/repo' }), {
    ok: true, operationId: null, queueDepth: 0, backup: null,
  });
  assert.equal(calls.filter(call => call === 'worktree').length, 1);
});

test('restart-spawn 404s when the session is unknown', async () => {
  const { handler } = fixture({});
  const res = await invoke(handler, { params: { id: 's1' } });
  assert.equal(res.statusCode, 404);
});

test('restart-spawn refuses terminal sessions and points at /restart', async () => {
  const { handler, calls } = fixture({ persisted: { id: 's1', kind: 'terminal', dirId: 'd1' } });
  const res = await invoke(handler, { params: { id: 's1' } });
  assert.equal(res.statusCode, 400);
  assert.match(res.body.error, /\/restart/);
  assert.deepEqual(calls, [], 'a rejected request must not tear anything down');
});

test('restart-spawn releases the scheduler slot BEFORE destroying the process', async () => {
  const { handler, calls } = fixture({
    chat: liveChatSession(),
    persisted: { id: 's1', kind: 'chat', dirId: 'd1', label: 'chat-1', cli: 'claude' },
  });
  const res = await invoke(handler, { params: { id: 's1' } });
  assert.equal(res.statusCode, 200);
  assert.deepEqual(calls, ['cancel:s1:restart_spawn', 'close:s1'],
    'cancel must precede close, or the scheduler parks on a runner that no longer exists');
});

test('restart-spawn reaps live background work exactly once before destroying the stream', async () => {
  const { handler, calls } = fixture({
    chat: liveChatSession(), backgroundActive: true,
    persisted: { id: 's1', kind: 'chat', dirId: 'd1', cli: 'claude' },
  });
  const res = await invoke(handler, { params: { id: 's1' } });
  assert.equal(res.statusCode, 200);
  assert.deepEqual(calls, [
    'cancel:s1:restart_spawn',
    'reap:s1:restart_spawn',
    'close:s1',
  ]);
});

test('restart-spawn clears the runtime state the stream module does not own', async () => {
  const chat = liveChatSession();
  const proc = chat.claudeProc;
  const { handler, hub } = fixture({
    chat, persisted: { id: 's1', kind: 'chat', dirId: 'd1', cli: 'claude' },
  });
  hub.push('s1', { type: 'assistant' });
  assert.equal(hub.size('s1'), 1, 'precondition: a buffered frame exists');
  await invoke(handler, { params: { id: 's1' } });

  assert.equal(chat.isStreaming, false, 'a stale isStreaming keeps rejecting delivery as session-busy');
  assert.equal(chat.claudeProc, null);
  assert.equal(proc.killed, true, 'the non-stream child process is signalled too');
  assert.equal(hub.size('s1'), 0, 'the native replay buffer is cleared');
  assert.equal(chat.lineBuf, '');
  assert.equal(chat.currentAssistantText, '');
  assert.deepEqual(chat.currentToolCalls, []);
  assert.equal(chat._activeTurn, null);
  assert.equal(chat._activeRunner, null);
});

test('restart-spawn reports what it actually found, not just success', async () => {
  const { handler, events } = fixture({
    chat: liveChatSession(),
    persisted: { id: 's1', kind: 'chat', dirId: 'd1', label: 'chat-1', cli: 'claude' },
  });
  const res = await invoke(handler, { params: { id: 's1' } });
  assert.equal(res.body.ok, true);
  assert.deepEqual(res.body.before,
    { alive: true, busy: true, queued: 2, pid: 4242, isStreaming: true });
  assert.equal(res.body.cancelled.classifyState, 'E');
  assert.equal(res.body.cli, 'claude');
  assert.equal(events.length, 1, 'the teardown is recorded on the directory timeline');
  assert.equal(events[0][1], 'session_spawn_restarted');
});

test('restart-spawn works on a session with no live stream entry', async () => {
  // The common stuck case: the process already died, so status() is null. The
  // route must still run the cancel and clear the runtime rather than bail.
  const chat = liveChatSession();
  const { handler, calls } = fixture({
    chat, streamStatus: null,
    persisted: { id: 's1', kind: 'chat', dirId: 'd1', cli: 'claude' },
  });
  const res = await invoke(handler, { params: { id: 's1' } });
  assert.equal(res.statusCode, 200);
  assert.deepEqual(res.body.before,
    { alive: false, busy: false, queued: 0, pid: null, isStreaming: true });
  assert.deepEqual(calls, ['cancel:s1:restart_spawn', 'close:s1']);
  assert.equal(chat.isStreaming, false);
});

test('restart-spawn still tears down when the work host is absent', async () => {
  const chat = liveChatSession();
  const { handler, calls } = fixture({
    chat, workHost: false,
    persisted: { id: 's1', kind: 'chat', dirId: 'd1', cli: 'claude' },
  });
  const res = await invoke(handler, { params: { id: 's1' } });
  assert.equal(res.statusCode, 200);
  assert.equal(res.body.cancelled, null);
  assert.deepEqual(calls, ['finish:attempt-1:restart_spawn', 'close:s1']);
  assert.equal(chat.isStreaming, false);
});

test('chat-only DELETE terminalizes and reaps background work before signalling the child', async () => {
  const chat = liveChatSession();
  const { deleteHandler, calls, hub, attach } = fixture({ chat, backgroundActive: true });
  // The delete cascade terminates every live member of the chat session before
  // forgetting it; the membership is the native hub's, not `chat.clients`.
  const { id: connId, socket } = attach({});
  hub.join('s1', connId);
  assert.equal(hub.clientCount('s1'), 1, 'precondition: one member is attached');
  const res = await invoke(deleteHandler, { params: { id: 's1' } });
  assert.equal(res.statusCode, 200);
  assert.deepEqual(calls, [
    'finish:attempt-1:session_delete',
    'reap:s1:session_delete',
    'close:s1',
  ]);
  assert.equal(socket.terminated, true, 'every member socket is terminated');
  assert.equal(hub.clientCount('s1'), 0, 'the session membership is forgotten');
  assert.equal(hub.size('s1'), 0);
});

test('relocate blocks live background work unless forced, then reaps it before closing the old stream', async () => {
  let fx = fixture({
    chat: { cli: 'claude', isStreaming: false, claudeProc: null, clients: new Set() },
    backgroundActive: true,
    persisted: { id: 's1', kind: 'chat', dirId: 'd1', cli: 'claude' },
  });
  let res = await invoke(fx.relocateHandler, {
    params: { id: 's1' }, body: { dirId: 'd2' },
  });
  assert.equal(res.statusCode, 409);
  assert.deepEqual(fx.calls, []);
  assert.equal(fx.persistedSessions.get('s1').dirId, 'd1');

  const chat = liveChatSession();
  fx = fixture({
    chat,
    backgroundActive: true,
    persisted: { id: 's1', kind: 'chat', dirId: 'd1', cli: 'claude' },
  });
  res = await invoke(fx.relocateHandler, {
    params: { id: 's1' }, body: { dirId: 'd2', force: true },
  });
  assert.equal(res.statusCode, 200);
  assert.deepEqual(fx.calls, [
    'finish:attempt-1:relocate',
    'reap:s1:relocate',
    'close:s1',
  ]);
});

test('restart-spawn survives a failing stream close and still clears runtime', async () => {
  // A teardown that gives up halfway would leave the session in a worse state
  // than before — half-cancelled, still marked streaming, and no way back.
  const chat = liveChatSession();
  const { handler } = fixture({
    chat, closeThrows: true,
    persisted: { id: 's1', kind: 'chat', dirId: 'd1', cli: 'claude' },
  });
  const res = await invoke(handler, { params: { id: 's1' } });
  assert.equal(res.statusCode, 200);
  assert.equal(chat.isStreaming, false);
});

test('restart-spawn force-archives the codex rollout and drops cliSessionId', async () => {
  // The restart-process button is the user's explicit "rebuild" action: the
  // native rollout must be archived even when it is UNDER the size budget, or
  // the lazy respawn resumes the same possibly-wedged history and the restart
  // visibly "does nothing" (the incident this guard was written for).
  const guardCalls = [];
  const archivedInfo = [{ file: '/h/.codex/sessions/rollout-t.jsonl', sizeBytes: 16, archivedTo: '/h/.codex/multicc-archived-rollouts/rollout-t.jsonl' }];
  const codexRolloutGuard = {
    enforce: (record, options) => {
      guardCalls.push([record.cli, options]);
      return { action: 'archived', cliSessionId: record.cliSessionId, archived: archivedInfo };
    },
  };
  const persisted = { id: 's1', kind: 'chat', dirId: 'd1', cli: 'codex', cliSessionId: 'thread-1' };
  const { handler, persistedSessions } = fixture({
    chat: { cli: 'codex', isStreaming: true }, persisted, codexRolloutGuard,
  });
  const res = await invoke(handler, { params: { id: 's1' } });
  assert.equal(res.statusCode, 200);
  assert.deepEqual(guardCalls, [['codex', { force: true }]]);
  assert.deepEqual(res.body.rolloutArchived, archivedInfo);
  assert.equal(persisted.cliSessionId, null, 'memory record cleared');
  assert.equal(persistedSessions.get('s1').cliSessionId, null, 'persisted store cleared via mutate');
});

test('DELETE refuses a task-bound session without force and tears nothing down', async () => {
  // A task-bound hidden session is the task's resume file and the only copy of
  // that task's chat evidence. The fleet never lists it, so a DELETE reaching
  // this route is a sweep script, not a UI click — default-refuse so bulk
  // cleanup cannot orphan task chat history. The refusal must also send the
  // operator to the supported disposal (delete the owning task), because a
  // force=1 hard reset is still refused by task-history retention while that
  // task archives the room.
  const persisted = { id: 's1', kind: 'chat', dirId: 'd1', taskBoundTaskId: 't-1' };
  const { deleteHandler, calls, persistedSessions } = fixture({ persisted });
  const res = await invoke(deleteHandler, { params: { id: 's1' } });
  assert.equal(res.statusCode, 400);
  assert.equal(res.body.code, 'task_bound_session');
  assert.equal(res.body.taskId, 't-1');
  assert.match(res.body.error, /task-bound/);
  assert.match(res.body.error, /所属任务/);
  assert.match(res.body.error, /force=1/);
  assert.deepEqual(calls, [], 'a refused delete must not cascade');
  assert.ok(persistedSessions.has('s1'), 'the record survives');
});

test('DELETE force=1 reaches the cascade for a task-bound session (route-level escape hatch)', async () => {
  // Route-level contract only: force clears THIS guard. Retention is a separate
  // service and still refuses (409 TASK_HISTORY_REFERENCED) while the owning
  // task archives the room, which is why the orphaned-binding case — not the
  // live-task case — is what force is for. The stub cascade below returns ok,
  // so this test pins the guard semantics, not the retention outcome.
  const persisted = { id: 's1', kind: 'chat', dirId: 'd1', taskBoundTaskId: 't-1' };
  const { deleteHandler, calls, persistedSessions } = fixture({ persisted });
  const res = await invoke(deleteHandler, { params: { id: 's1' }, query: { force: '1' } });
  assert.equal(res.statusCode, 200);
  assert.deepEqual(calls, ['cascade:s1']);
  assert.equal(persistedSessions.has('s1'), false, 'record removed');
});

test('DELETE still removes ordinary chat sessions without force', async () => {
  const persisted = { id: 's1', kind: 'chat', dirId: 'd1' };
  const { deleteHandler, calls, persistedSessions } = fixture({ persisted });
  const res = await invoke(deleteHandler, { params: { id: 's1' } });
  assert.equal(res.statusCode, 200);
  assert.deepEqual(calls, ['cascade:s1']);
  assert.equal(persistedSessions.has('s1'), false);
});

test('restart-spawn leaves non-codex sessions and guard failures untouched', async () => {
  // claude: the guard skips, so classic --resume behavior is preserved.
  const claudePersisted = { id: 's1', kind: 'chat', dirId: 'd1', cli: 'claude', cliSessionId: 'uuid-1' };
  const claudeRes = await invoke(fixture({
    chat: liveChatSession(), persisted: claudePersisted,
    codexRolloutGuard: { enforce: () => ({ action: 'skipped' }) },
  }).handler, { params: { id: 's1' } });
  assert.equal(claudeRes.body.rolloutArchived, null);
  assert.equal(claudePersisted.cliSessionId, 'uuid-1');

  // codex with a failing guard: restart still succeeds (fail-open).
  const codexPersisted = { id: 's1', kind: 'chat', dirId: 'd1', cli: 'codex', cliSessionId: 'thread-1' };
  const failRes = await invoke(fixture({
    chat: { cli: 'codex', isStreaming: true }, persisted: codexPersisted,
    codexRolloutGuard: { enforce: () => ({ action: 'error', error: 'boom' }) },
  }).handler, { params: { id: 's1' } });
  assert.equal(failRes.statusCode, 200);
  assert.equal(failRes.body.rolloutArchived, null);
  assert.equal(codexPersisted.cliSessionId, 'thread-1', 'a guard failure never clears the session id');
});

/* ── releaseTaskBoundSession: the archive-time disposal primitive ── */

test('archive compatibility release preserves the session and its history', async () => {
  const persisted = { id: 's1', kind: 'chat', dirId: 'd1', taskBoundTaskId: 't-1' };
  const { runtime, calls, events, persistedSessions } = fixture({ persisted });
  assert.deepEqual(await runtime.releaseTaskBoundSession('s1'), { ok: false, code: 'task_history_retained' });
  assert.deepEqual(calls, []);
  assert.equal(persistedSessions.has('s1'), true);
  assert.deepEqual(events, []);
});

test('releaseTaskBoundSession refuses missing and non-bound sessions', async () => {
  const { runtime, calls } = fixture({ persisted: { id: 's1', kind: 'chat', dirId: 'd1' } });
  assert.deepEqual(await runtime.releaseTaskBoundSession('s1'), { ok: false, code: 'task_history_retained' });
  assert.deepEqual(await runtime.releaseTaskBoundSession('nope'), { ok: false, code: 'task_history_retained' });
  assert.deepEqual(calls, [], 'a refused release tears nothing down');
});

test('releaseTaskBoundSession surfaces a blocked cascade without touching the record', async () => {
  // e.g. an active run or a dirty worktree: the DELETE branch refuses, so the
  // archive keeps the binding — a surviving session is never dangled.
  const persisted = { id: 's1', kind: 'chat', dirId: 'd1', taskBoundTaskId: 't-1' };
  const blocked = { ok: false, blocked: true, reasons: ['active'] };
  const { runtime, events, persistedSessions } = fixture({ persisted, cascadeResult: blocked });
  const result = await runtime.releaseTaskBoundSession('s1');
  assert.deepEqual(result, { ok: false, code: 'task_history_retained' });
  assert.ok(persistedSessions.has('s1'), 'record survives a blocked release');
  assert.equal(events.length, 0, 'no release event for a kept session');
});

test('mountRoutes returns the runtime itself — chainable host wiring', () => {
  // server.js wires `createSessionLifecycleRuntime({...}).mountRoutes(app)` and
  // reads `.releaseTaskBoundSession` off the result. When mountRoutes returned
  // undefined that read threw at module load and the server could not boot
  // (6a068f3). Pin the chain: same object back, port surface intact.
  const { runtime } = fixture();
  const chained = runtime.mountRoutes(fakeApp());
  assert.equal(chained, runtime, 'mountRoutes must return the runtime, not undefined');
  assert.equal(typeof chained.releaseTaskBoundSession, 'function');
});

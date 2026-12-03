'use strict';

// An API failure that reaches turn end has a known outcome — the centralized
// policy already chose retry or fail_fast, and only fail_fast reaches finalize.
// These tests pin the consequence: the classify centre publishes E from that
// structured decision instead of asking Aux to infer a state from a transcript
// that is usually empty (empty reply → prompt rule says P → P renders as W →
// the dispatcher reported an API error as 「等待用户操作」).

const assert = require('node:assert/strict');
const test = require('node:test');

const { createClassifyStateMachine } = require('../src/native/binding').signalPorts.attribution;
const { createBackgroundTaskRuntime } = require('../src/native/binding').backgroundTaskRuntime;
const { createUnattendedHost } = require('../src/native/binding').unattendedHost;
const { recordsOf, appendClassifyHistory } = require('./helpers/session-records');

test('production classification resolves current owners for state, effects and memory', () => {
  const { hostClassifyWorkspacePorts, hostClassifyTurnPorts, hostClassifyTaskPorts } = require('../src/native/binding').getNative();
  let workspace, errors, push, states, distiller;
  const directories = new Map();
  const records = new Map([['s1', { dirId: 'd1' }]]);
  const ports = {
    ...hostClassifyWorkspacePorts(() => workspace),
    ...hostClassifyTurnPorts({ getApiErrorHost: () => errors, getPushRuntime: () => push }),
    ...hostClassifyTaskPorts({
      directories, records, getTaskStates: () => states, getDistiller: () => distiller,
    }),
  };
  const effects = [];
  const remember = name => (...args) => effects.push([name, ...args]);
  const status = { status: 'idle' };
  const event = { type: 'notify' };
  workspace = {
    summaries: new Map([['s1', 'goal']]),
    setSummary: remember('summary'),
    setStatus: remember('status'),
    broadcast: remember('broadcast'),
  };
  errors = { evaluateTurnApiError: remember('error'), turnHasSideEffects: turn => turn === event };
  push = { notify: remember('push') };
  states = { appendClassifyHistory(...args) { assert.equal(this, states); remember('history')(...args); } };
  distiller = { record(input) { assert.equal(this, distiller); remember('memory')(input); } };
  const directory = { id: 'd1' };
  directories.set('d1', directory);
  assert.equal(ports.getSessionSummaries(), workspace.summaries);
  assert.deepEqual(ports.getDirectories(), [directory]);
  assert.equal(ports.turnHasSideEffects(event), true);
  ports.setSessionSummary('s1', 'goal');
  ports.setSessionStatus('s1', status);
  ports.workspaceBroadcast('d1', event);
  ports.evaluateTurnApiError(event);
  ports.triggerPush('s1', 'task', 'goal', status);
  ports.appendClassifyHistory('s1', event, 123);
  ports.writeTaskMemoryCandidate('s1', 't1', 'candidate');
  ports.writeTaskMemoryCandidate('missing', 't2', 'unscoped');
  assert.deepEqual(effects, [
    ['summary', 's1', 'goal'], ['status', 's1', status], ['broadcast', 'd1', event],
    ['error', event], ['push', 's1', 'task', 'goal', status], ['history', 's1', event, 123],
    ['memory', { dirId: 'd1', taskId: 't1', text: 'candidate', tag: 'aux' }],
    ['memory', { dirId: undefined, taskId: 't2', text: 'unscoped', tag: 'aux' }],
  ]);
});

const FAIL_FAST = Object.freeze({
  category: 'unknown', provider: 'qoder', code: 'error_during_execution',
  retryable: true, safeToRetry: true, phase: 'before_first_token',
  partialOutput: false, attempt: 1, maxAttempts: 1,
  action: 'fail_fast', reason: 'retry_budget_exhausted',
  userAction: '检查错误详情后决定是否手动重试',
});

function fixture({
  classifyState = 'P',
  apiError = null,
  lastDecision = { action: 'fail_fast', error: FAIL_FAST },
  retryPlanned = false,
  auxReply = '定位 codex 冷启瓶颈\n规划中\nP',
  auxUnhealthy = false,
  backgroundPending = false,
  hasBackgroundPending = () => backgroundPending,
  unattendedHost = null,
  realUnattended = null,
  pendingUserInput = false,
} = {}) {
  const record = {
    id: 's1', kind: 'chat', cli: 'qoder',
    taskState: {
      classifyState, goal: '定位 codex 冷启瓶颈', phase: 'planning',
      startedAt: Date.now() - 60_000, classifyHistory: [], apiError,
      cancelledAt: null,
    },
  };
  // The turn is over: no live child, not streaming — exactly the state the
  // finalize effects leave behind before classify-turn-end runs.
  const chatState = {
    cli: 'qoder', isStreaming: false, claudeProc: null,
    currentAssistantText: '', currentUserText: '排查冷启动',
    currentTask: { goal: '定位 codex 冷启瓶颈', phase: 'planning' },
    _currentTaskId: 'task-1',
    _lastApiErrorDecision: lastDecision,
    _activeRunner: retryPlanned ? { retryPlanned: true } : null,
  };
  const history = [{
    id: 'msg-1', role: 'assistant', content: 'x'.repeat(40),
    taskId: 'task-1', taskName: '定位 codex 冷启瓶颈',
  }];
  const persistedSessions = recordsOf([['s1', record]]);
  const chatSessions = new Map([['s1', chatState]]);
  const observed = {
    enqueued: 0, enqueuedTasks: [], cancelledFor: [], transitions: 0,
    transitionTaskIds: [],
    broadcasts: [], pushes: [], evaluated: 0, evaluatedRaw: [], boardTurnEnds: 0,
    auxRuns: [], annotations: [], taskAttributionSettled: [],
    injected: [], unattendedNotices: [],
  };
  let releaseAux = () => {};
  const auxQueue = {
    queue: [],
    isUnhealthy: () => auxUnhealthy,
    hasPendingFor: () => false,
    enqueue(task) {
      observed.enqueued += 1;
      observed.enqueuedTasks.push(task);
      return new Promise(resolve => { releaseAux = () => resolve({ text: auxReply }); });
    },
    cancelClassifyFor(sessionKey) { observed.cancelledFor.push(sessionKey); return 1; },
  };
  // A REAL unattended host (real Rust kernel) when a test wants the actual
  // turn-end policy instead of a call recorder. Only its external ports are
  // doubles: the record, history and an immediate aux verdict.
  if (realUnattended) {
    const verdict = realUnattended.auxReply
      || '{"verdict":"continue","reason":"more","nextInstruction":"keep going"}';
    unattendedHost = createUnattendedHost({
      getRecord: id => persistedSessions.get(id),
      persistState: (id, next) => {
        const stored = persistedSessions.get(id);
        if (!stored) return null;
        if (next == null) delete stored.unattended;
        else stored.unattended = next;
        return stored.unattended || null;
      },
      getHistory: () => history,
      setTaskState: (_id, patch) => { record.taskState = { ...record.taskState, ...(patch || {}) }; },
      getPendingQuestion: () => null,
      getAuxQueue: () => ({
        enqueue: async () => ({ text: verdict }),
      }),
      deliver: async (_id, text, options) => observed.injected.push({ text, options }),
      inject: (_id, text) => observed.injected.push({ text }),
      notify: (...args) => observed.unattendedNotices.push(args),
      broadcast: () => {},
      appendMessage: () => true,
      hasQueuedDeliveries: async () => false,
      isRunActive: () => false,
      now: Date.now,
    });
  }
  const machine = createClassifyStateMachine({
    persistedSessions,
    chatSessions,
    getSessionSummaries: () => new Map(),
    logger: { info() {}, warn() {}, error() {} },
    getAuxQueue: () => auxQueue,
    getSessionWorkHost: () => ({
      classifyTransition(_sessionId, taskId) {
        observed.transitions += 1;
        observed.transitionTaskIds.push(taskId);
        return { ok: true };
      },
      classifyUnavailable() {},
    }),
    getLivenessRuntime: () => ({
      ownership() {
        const state = chatSessions.get('s1');
        if (!state) return { state: 'unknown', reason: 'no_chat_runtime' };
        if (state._activeRunner?.retryPlanned) {
          return { state: 'active', reason: 'owned_retry_pending' };
        }
        return state.isStreaming
          ? { state: 'active', reason: 'fixture_runner' }
          : { state: 'inactive', reason: 'no_owned_turn' };
      },
    }),
    getTaskContextHost: () => ({ recordGoal() {} }),
    getTaskBoardRuntime: () => ({
      onTurnEnd() { observed.boardTurnEnds += 1; },
      onTaskAttributionSettled(...args) { observed.taskAttributionSettled.push(args); },
    }),
    getUserInputSignalHost: () => ({ apply: (_sessionId, result) => result, pending: () => pendingUserInput }),
    getApiErrorHost: () => ({ recordApiError() {} }),
    getWaitInjector: () => ({ SYS_PREFIX: '[system]', resetAuto() {}, resetInterrupted() {} }),
    setTaskState: (_sessionId, patch) => {
      record.taskState = { ...record.taskState, ...patch };
    },
    getTaskState: value => ({ apiError: null, cancelledAt: null, ...(value?.taskState || {}) }),
    appendClassifyHistory: (id, entry, cutoff) => appendClassifyHistory(persistedSessions, id, entry, cutoff),
    setSessionSummary() {},
    setSessionStatus() {},
    chatBroadcast: (_sessionId, event) => observed.broadcasts.push(event),
    workspaceBroadcast() {},
    terminalBroadcast() {},
    triggerPush: (_sessionId, ...args) => observed.pushes.push(args),
    evaluateTurnApiError(args) { observed.evaluated += 1; observed.evaluatedRaw.push(args); },
    turnHasSideEffects: () => false,
    retryNotice: () => '上游 API 请求失败，未自动重试。检查错误详情后决定是否手动重试',
    loadChatHistory: () => history,
    appendChatMessage() {},
    annotateChatTurn: (...args) => { observed.annotations.push(args); return []; },
    getAuxRunLog: () => ({
      record: (_sessionId, run) => { observed.auxRuns.push(run); return run; },
    }),
    hasBackgroundPending,
    getUnattendedHost: () => unattendedHost,
  });
  return { machine, record, chatState, history, observed, unattendedHost,
    releaseAux: () => releaseAux() };
}

// Builds a real background-task-runtime instance (not a stubbed boolean) so the
// gate tests below wire hasBackgroundPending exactly like server.js does:
// `sessionName => backgroundTaskRuntime.hasProcessBackgroundTasks(sessionName)`.
// This is what actually caught production bug tsk_d1cfdfd2da8fdeb85c33ed43b0eec714 —
// a persistent Monitor task was still running when the turn ended, but classify
// published D anyway because the wiring used to call the narrower
// hasLiveBackgroundTasks, which only inspects tail-shadowed tasks and never sees
// Monitor-tool watches.
function makeBackgroundRuntime() {
  // The background-task owner is native now: the facade only needs host ports.
  const runtime = createBackgroundTaskRuntime({
    broadcast() {},
    observeTask() {},
    noteBgResultInjected() {},
    deliverSystem() {},
    readFile: () => { throw new Error('ENOENT'); },
    realpath: value => value,
    tmpdir: () => '/tmp',
    getuid: () => 501,
    setTimer: () => ({}),
    clearTimer() {},
    now: () => Date.now(),
    logger: { info() {}, warn() {}, error() {} },
  });
  return { runtime };
}

test('a turn ending while a persistent Monitor is still live must not be classified D', () => {
  const { runtime } = makeBackgroundRuntime();
  // Mirrors the real SDK event: the Agent tool started a persistent Monitor
  // watch and it has not reported completion yet when the main turn's result
  // event arrives.
  runtime.handleEvent('s1', {
    cwd: '/repo',
    currentToolCalls: [{ id: 'mon-tool', name: 'Monitor', input: { pattern: 'DONE', persistent: true } }],
  }, {
    subtype: 'task_started', task_id: 'mon-task', tool_use_id: 'mon-tool',
    session_id: 'native', description: 'full flutter test result',
  });

  // The bug: hasLiveBackgroundTasks only checks tail-shadowed tasks, and
  // persistent Monitor tasks deliberately skip the shadow (they have their own
  // hook-based delivery). So the narrow function is blind to this live task.
  assert.equal(runtime.hasLiveBackgroundTasks('s1'), false,
    'documents the exact gap: the narrow function cannot see a live Monitor');
  // The fix: hasProcessBackgroundTasks additionally checks monitorWatches.
  assert.equal(runtime.hasProcessBackgroundTasks('s1'), true,
    'the broad function must see the still-running Monitor');

  const h = fixture({ hasBackgroundPending: sessionName => runtime.hasProcessBackgroundTasks(sessionName) });
  h.machine.classifyTurnEnd(h.chatState, 's1', { classification: 'succeeded' });
  assert.equal(h.record.taskState.classifyState, 'B',
    'classify must not drain the FIFO while the Monitor the turn started is still running');
  assert.equal(h.record.taskState.classifyHistory.at(-1).evidence, 'background_pending');

  // Regression pin: if classify were wired back to the narrow function (the
  // actual production bug), this same still-running Monitor would be invisible
  // and the turn would wrongly reach D.
  const regressed = fixture({ hasBackgroundPending: sessionName => runtime.hasLiveBackgroundTasks(sessionName) });
  regressed.machine.classifyTurnEnd(regressed.chatState, 's1', { classification: 'succeeded' });
  assert.equal(regressed.record.taskState.classifyState, 'D',
    'proves the narrow wiring is the exact production bug this test guards against');
});

test('a turn ending while a background sub-agent (Agent tool) is still live must not be classified D', () => {
  const { runtime } = makeBackgroundRuntime();
  // A background Agent-tool task: tool_use_id present but no matching entry in
  // currentToolCalls (the sub-agent's own tool call, not a Bash/Monitor call on
  // the main turn) — this is how background-task-runtime recognizes a subagent.
  runtime.handleEvent('s1', { cwd: '/repo', currentToolCalls: [] }, {
    subtype: 'task_started', task_id: 'sub-task', tool_use_id: 'sub-tool',
    session_id: 'native', description: 'background research agent',
  });

  assert.equal(runtime.hasProcessBackgroundTasks('s1'), true,
    'a live sub-agent shadow must be visible to the classify gate');

  const h = fixture({ hasBackgroundPending: sessionName => runtime.hasProcessBackgroundTasks(sessionName) });
  h.machine.classifyTurnEnd(h.chatState, 's1', { classification: 'succeeded' });
  assert.equal(h.record.taskState.classifyState, 'B',
    'classify must not drain the FIFO while the sub-agent the turn started is still running');
});

test('an exhausted API failure publishes E from rules before best-effort Aux naming', () => {
  const h = fixture();
  h.machine.classifyTurnEnd(h.chatState, 's1', { classification: 'api-error' });

  assert.equal(h.observed.enqueued, 1, 'Aux still records task attribution for the message');
  assert.equal(h.record.taskState.classifyState, 'E');
  assert.equal(h.observed.transitions, 1, 'the verdict still crosses the scheduler boundary');
  assert.equal(h.observed.boardTurnEnds, 1, 'the task board turn-end hook still runs');

  const history = h.record.taskState.classifyHistory;
  assert.equal(history.length, 1);
  assert.equal(history[0].state, 'E');
  assert.equal(history[0].error, true);
  assert.equal(history[0].evidence, 'api_error_policy');

  const notify = h.observed.broadcasts.find(event => event.type === 'notify');
  assert.equal(notify.classifyState, 'E');
  assert.equal(notify.state, 'error');
  assert.match(notify.message, /未自动重试/);
});

test('a reserved provider handoff reaches the real supervisor with its turn identity', async () => {
  const h = fixture({ realUnattended: {} });
  h.unattendedHost.armFromRequest('s1', { goal: '定位 codex 冷启瓶颈', maxDurationMinutes: 30 },
    { defaultGoal: '定位 codex 冷启瓶颈' });
  h.machine.classifyTurnEnd(h.chatState, 's1', {
    classification: 'api-error', turnId: 'turn-handoff', handoffPending: true,
  });
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(h.record.taskState.classifyState, 'E');
  assert.equal(h.observed.injected.length, 0);
  assert.equal(h.unattendedHost.handoffAccepted('s1', 'turn-handoff'), true);
  assert.equal(h.unattendedHost.get('s1').lastTurnEndId, 'turn-handoff');
  h.unattendedHost.shutdown();
});

test('the same turn cancels this session queued and in-flight classify work', () => {
  const h = fixture();
  h.machine.classifyTurnEnd(h.chatState, 's1', { classification: 'api-error' });
  assert.deepEqual(h.observed.cancelledFor, ['s1']);
  assert.equal(typeof h.chatState._classifyTaskId, 'string',
    'the cancelled stale request is replaced by one naming-only request for this turn');
});

test('a classify already in flight cannot overwrite the deterministic E when it lands', async () => {
  const h = fixture();
  // A judgement was already running when the API failed.
  h.machine.runClassifyNow(h.chatState, 's1');
  assert.equal(h.observed.enqueued, 1);

  h.machine.classifyTurnEnd(h.chatState, 's1', { classification: 'api-error' });
  assert.equal(h.record.taskState.classifyState, 'E');

  h.releaseAux();
  await new Promise(resolve => setImmediate(resolve));
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(h.record.taskState.classifyState, 'E', 'the stale P verdict must be dropped');
  assert.equal(h.record.taskState.classifyHistory.length, 1,
    'the superseded verdict must not even be recorded');
});

test('a new-task Aux result indexes its run by the resolved task, not the prior task', async () => {
  const h = fixture({
    auxReply: '{"taskName":"账单下载","phase":"planning","relation":"new","taskId":null}',
  });
  h.machine.classifyTurnEnd(h.chatState, 's1', {
    classification: 'succeeded', turnId: 'turn-new-task',
  });
  h.releaseAux();
  await new Promise(resolve => setImmediate(resolve));
  const run = h.observed.auxRuns.at(-1);
  assert.equal(run.priorTaskId, 'task-1');
  assert.match(run.taskId, /^tsk_[a-f0-9]{32}$/);
  assert.notEqual(run.taskId, 'task-1');
  assert.equal(h.record.taskState.taskId, run.taskId);
  assert.equal(h.observed.taskAttributionSettled.length, 1);
  assert.equal(h.observed.taskAttributionSettled[0][0], 's1');
  assert.equal(h.observed.taskAttributionSettled[0][1], run.taskId,
    'module classification starts only after the final task identity settles');
});

test('a task-bound room keeps its explicit board identity when Aux says new task', async () => {
  const h = fixture({
    auxReply: '{"taskName":"错误的新任务","phase":"planning","relation":"new","taskId":null}',
  });
  h.record.taskBoundTaskId = 'task-1';
  h.machine.classifyTurnEnd(h.chatState, 's1', {
    classification: 'succeeded', turnId: 'turn-bound-task',
  });
  h.releaseAux();
  await new Promise(resolve => setImmediate(resolve));

  const run = h.observed.auxRuns.at(-1);
  assert.equal(run.priorTaskId, 'task-1');
  assert.equal(run.taskId, 'task-1');
  assert.equal(h.record.taskState.taskId, 'task-1');
  assert.equal(h.chatState._currentTaskId, 'task-1');
  assert.equal(h.observed.taskAttributionSettled.length, 1);
  assert.equal(h.observed.taskAttributionSettled[0][1], 'task-1');
});

test('a delayed Aux result is audit-only once the last message anchor changes', async () => {
  const h = fixture({
    auxReply: '{"taskName":"旧任务重命名","phase":"done","relation":"same","taskId":"task-1"}',
  });
  h.machine.runClassifyNow(h.chatState, 's1', { turnId: 'turn-old' });
  assert.equal(h.observed.enqueuedTasks[0].meta.anchorMessageId, 'msg-1');
  assert.equal(h.observed.enqueuedTasks[0].meta.taskId, 'task-1');

  // A newer turn has become authoritative while Aux is still running.
  h.chatState._currentTaskId = 'task-2';
  h.chatState.currentTask = { goal: '当前新任务', phase: 'implementing' };
  h.record.taskState = {
    ...h.record.taskState,
    taskId: 'task-2', goal: '当前新任务', phase: 'implementing',
  };
  h.history.push({
    id: 'msg-2', role: 'user', content: '开始当前新任务',
    taskId: 'task-2', taskName: '当前新任务',
  });

  h.releaseAux();
  await new Promise(resolve => setImmediate(resolve));
  await new Promise(resolve => setImmediate(resolve));

  assert.equal(h.chatState._currentTaskId, 'task-2');
  assert.deepEqual(h.chatState.currentTask, { goal: '当前新任务', phase: 'implementing' });
  assert.equal(h.record.taskState.taskId, 'task-2');
  assert.equal(h.record.taskState.goal, '当前新任务');

  const run = h.observed.auxRuns.at(-1);
  assert.equal(run.anchorMessageId, 'msg-1');
  assert.equal(run.observedAnchorMessageId, 'msg-2');
  assert.equal(run.superseded, true);
  assert.equal(run.supersededReason, 'anchor_changed');
  assert.equal(run.taskId, 'task-1', 'the stale run stays indexed under its captured task');
  assert.equal(h.observed.taskAttributionSettled.length, 0,
    'a superseded attribution must never start module classification');

  const annotation = h.observed.annotations.at(-1);
  assert.equal(annotation[1], 'turn-old');
  assert.equal(annotation[2].taskId, 'task-1');
  assert.equal(annotation[3].anchorMessageId, 'msg-1');
});

test('turn-end scheduler transition uses the task id captured at admission', () => {
  const h = fixture({ auxUnhealthy: true });
  h.chatState._currentTaskId = 'task-mutated-by-late-aux';
  h.machine.classifyTurnEnd(h.chatState, 's1', {
    classification: 'succeeded', turnId: 'turn-stable', taskId: 'task-admitted',
  });
  assert.deepEqual(h.observed.transitionTaskIds, ['task-admitted']);
});

test('a turn end without a boundary verdict fails closed and still attributes the task', () => {
  const h = fixture();
  h.machine.classifyTurnEnd(h.chatState, 's1');
  assert.equal(h.observed.enqueued, 1);
  assert.deepEqual(h.observed.cancelledFor, ['s1'], 'runClassifyNow owns its own dedup');
  assert.equal(h.record.taskState.classifyState, 'E');
});

test('a planned retry owns the turn, so no premature E is published', () => {
  const h = fixture({ retryPlanned: true });
  h.machine.classifyTurnEnd(h.chatState, 's1', { classification: 'api-error' });
  assert.equal(h.record.taskState.classifyState, 'P', 'liveness holds the candidate');
  assert.equal(h.observed.transitions, 0);
});

test('clean turn success reaches D and still attempts Aux after an earlier Aux failure', () => {
  const h = fixture({ auxUnhealthy: true });
  h.machine.classifyTurnEnd(h.chatState, 's1', {
    classification: 'succeeded', turnId: 'turn-offline',
  });
  assert.equal(h.record.taskState.classifyState, 'D');
  assert.equal(h.observed.enqueued, 1,
    'historical Aux health must not suppress a new attribution request');
  assert.equal(h.record.taskState.classifyHistory.at(-1).evidence, 'turn_succeeded');
  assert.equal(h.observed.auxRuns.length, 0,
    'the newly admitted request remains pending in this fixture');
});

test('clean turn with authoritative background work reaches B and still attempts Aux', () => {
  const h = fixture({ auxUnhealthy: true, backgroundPending: true });
  h.machine.classifyTurnEnd(h.chatState, 's1', { classification: 'succeeded' });
  assert.equal(h.record.taskState.classifyState, 'B');
  assert.equal(h.record.taskState.classifyHistory.at(-1).evidence, 'background_pending');
  assert.equal(h.observed.enqueued, 1);
});

test('a legacy API error with no policy decision still records one before publishing E', () => {
  const h = fixture({ lastDecision: null });
  h.machine.classifyTurnEnd(h.chatState, 's1', { classification: 'api-error' });
  assert.equal(h.observed.evaluated, 1);
  assert.equal(h.record.taskState.classifyState, 'E');
  // The fallback must not invent provider evidence it never saw: no upstream
  // code is claimed, so the notice cannot announce an upstream API outage.
  assert.equal(h.observed.evaluatedRaw[0].raw.source, 'classifier_legacy');
  assert.equal(h.observed.evaluatedRaw[0].raw.code, null);
});

test('a host-stopped turn reports its kill reason instead of a fabricated provider error', () => {
  // /api/restart kills the active runner with killReason 'shutdown'; cli_switch
  // and relocate do the same. The verdict must carry the real host reason so the
  // E branch records cancel_shutdown rather than 「上游 API 中断」.
  for (const killReason of ['shutdown', 'cli_switch', 'relocate']) {
    const h = fixture({ lastDecision: null });
    h.machine.classifyTurnEnd(h.chatState, 's1', {
      classification: 'interrupted', killReason,
    });
    assert.equal(h.observed.evaluated, 1, `${killReason}: the verdict is recorded once`);
    const raw = h.observed.evaluatedRaw[0].raw;
    assert.equal(raw.source, 'host_interruption', `${killReason}: host-side evidence, not a provider one`);
    assert.equal(raw.code, killReason);
    assert.equal(h.record.taskState.classifyState, 'E');
  }
});

test('a host reason never overrides a decision the boundary already made', () => {
  const h = fixture({ lastDecision: { action: 'fail_fast', error: FAIL_FAST } });
  h.machine.classifyTurnEnd(h.chatState, 's1', {
    classification: 'api-error', killReason: 'shutdown',
  });
  assert.equal(h.observed.evaluated, 0, 'an existing structured decision is reused as-is');
  assert.equal(h.record.taskState.classifyState, 'E');
});

test('an E with no bounded retry asks the unattended supervisor to continue; a planned retry does not', () => {
  const faults = [];
  const unattendedHost = { onTurnEnd: (id, detail) => faults.push({ id, detail }) };
  const h = fixture({ unattendedHost });
  h.machine.classifyTurnEnd(h.chatState, 's1', { classification: 'api-error' });
  assert.equal(faults.length, 1, 'the turn end is reported exactly once');
  assert.equal(faults[0].id, 's1');
  assert.equal(faults[0].detail.kind, 'fault', 'an E fault is not a settle');
  assert.equal(faults[0].detail.retryScheduled, false);

  faults.length = 0;
  const retried = fixture({ unattendedHost, lastDecision: { ...FAIL_FAST, action: 'retry' } });
  retried.machine.classifyTurnEnd(retried.chatState, 's1', { classification: 'api-error' });
  assert.equal(faults.length, 1, 'the turn end is still reported');
  assert.equal(faults[0].detail.retryScheduled, true,
    'the fact that the API policy owns the retry travels to the kernel; it decides no action');
});

test('every host-side cancel reaches the supervisor through the one turn-end entry', () => {  // The incident: a watchdog/stalled-recovery/shutdown cancel ended the turn but
  // reached none of the supervisor entries, so an unattended session stayed
  // active with nothing running. One entry, one fact envelope, for every cause.
  for (const source of ['process_watchdog', 'stalled_recovery', 'shutdown', 'cli_switch', 'manual_cancel']) {
    const events = [];
    const h = fixture({ unattendedHost: { onTurnEnd: (id, detail) => events.push({ id, detail }) } });
    h.machine.dispatchStateAction({
      state: 'E', goal: '定位 codex 冷启瓶颈', phase: 'planning',
      cancel: { source, reason: source, at: Date.now(), runnerStopped: true },
    }, { sessionName: 's1', sessionId: 's1', cs: h.chatState, isTerminal: false, source: 'multicc/cancel',
      turnId: 'turn-cancel-1' });
    assert.equal(events.length, 1, `${source}: exactly one supervisor turn end`);
    assert.equal(events[0].id, 's1');
    assert.equal(events[0].detail.kind, 'cancel');
    assert.equal(events[0].detail.cancelSource, source);
    assert.equal(events[0].detail.turnId, 'turn-cancel-1',
      'the dedupe key travels with the cancel observer');
    assert.equal(h.record.taskState.turnId, 'turn-cancel-1',
      'the persisted task state carries the same turn identity for restart replay');
  }
});

const settleMicrotasks = async (rounds = 4) => {
  for (let index = 0; index < rounds; index += 1) {
    await new Promise(resolve => setImmediate(resolve));
  }
};

function observerContext(h, turnId, killReason = null) {
  return {
    sessionName: 's1', sessionId: 's1', cs: h.chatState, isTerminal: false,
    source: 'multicc/turn-rules', liveness: { state: 'inactive', reason: 'test' },
    turnId, killReason,
  };
}

test('the settle and host-cancel observers act exactly once per turn in either arrival order', async () => {
  // High 2: the turn-finalize observer and the cancel observer both report the
  // same turn. The persisted turn identity makes the second report a no-op, so
  // a host-side interrupt injects exactly one continuation.
  for (const order of ['settle-first', 'cancel-first']) {
    const h = fixture({ realUnattended: {} });
    h.unattendedHost.armFromRequest('s1', { goal: '定位 codex 冷启瓶颈', maxDurationMinutes: 30 },
      { defaultGoal: '定位 codex 冷启瓶颈' });
    const ctx = observerContext(h, 'turn-race');
    const settle = () => h.machine.dispatchStateAction(
      { state: 'D', goal: '定位 codex 冷启瓶颈', phase: 'implementing' }, ctx);
    const cancel = () => h.machine.dispatchStateAction({
      state: 'E', goal: '定位 codex 冷启瓶颈', phase: 'implementing',
      cancel: { source: 'process_watchdog', reason: 'process_watchdog', at: Date.now(), runnerStopped: true },
    }, ctx);
    if (order === 'settle-first') {
      settle();
      await settleMicrotasks();
      cancel();
    } else {
      cancel();
      await settleMicrotasks();
      settle();
    }
    await settleMicrotasks();
    assert.equal(h.observed.injected.length, 1, `${order}: exactly one supervisor action`);
    assert.match(h.observed.injected[0].text, /无人值守/);
    assert.equal(h.unattendedHost.get('s1').lastTurnEndId, 'turn-race');
    assert.equal(h.record.taskState.turnId, 'turn-race');
  }
});

test('the fault and user-cancel observers never inject and end paused in either arrival order', async () => {
  // High 1: a user cancel can reach turn end as an E fault (stream reject) or as
  // the cancel writer. Source attribution is independent of `kind`: both report
  // the same user source and the supervisor pauses, never injects.
  for (const order of ['fault-first', 'cancel-first']) {
    const h = fixture({ realUnattended: {} });
    h.unattendedHost.armFromRequest('s1', { goal: '定位 codex 冷启瓶颈', maxDurationMinutes: 30 },
      { defaultGoal: '定位 codex 冷启瓶颈' });
    const ctx = observerContext(h, 'turn-user', 'user_cancel');
    const fault = () => h.machine.dispatchStateAction(
      { state: 'E', goal: '定位 codex 冷启瓶颈', phase: 'implementing' }, ctx);
    const cancel = () => h.machine.dispatchStateAction({
      state: 'E', goal: '定位 codex 冷启瓶颈', phase: 'implementing',
      cancel: { source: 'manual_cancel', reason: 'user_cancel', at: Date.now(), runnerStopped: true },
    }, ctx);
    if (order === 'fault-first') {
      fault();
      await settleMicrotasks();
      cancel();
    } else {
      cancel();
      await settleMicrotasks();
      fault();
    }
    await settleMicrotasks();
    assert.equal(h.observed.injected.length, 0, `${order}: a user cancel never injects`);
    assert.equal(h.unattendedHost.get('s1').status, 'stopped');
    assert.equal(h.unattendedHost.get('s1').pausedBy, 'cancel');
    assert.equal(h.observed.unattendedNotices.length, 0, `${order}: no continuation notice`);
  }
});

test('a D settle holds its classic push for the supervisor and hands it back as the fallback', () => {
  const settled = [];
  const unattendedHost = {
    shouldHoldPush: () => true,
    onTurnEnd: (id, detail) => settled.push({ id, detail }),
  };
  const h = fixture({ unattendedHost });
  h.machine.classifyTurnEnd(h.chatState, 's1', { classification: 'succeeded' });
  assert.equal(h.record.taskState.classifyState, 'D');
  assert.deepEqual(h.observed.pushes, [], 'the classic succeeded push is held while the verdict runs');
  assert.equal(settled.length, 1);
  assert.equal(settled[0].id, 's1');
  assert.equal(settled[0].detail.kind, 'settle');
  assert.equal(settled[0].detail.settle, 'D');
  assert.equal(typeof settled[0].detail.fallbackPush, 'function');
  settled[0].detail.fallbackPush();
  assert.equal(h.observed.pushes.length, 1, 'a no-op verdict still releases the held push');
  assert.equal(h.observed.pushes[0][0], 'succeeded');
});

test('a W settle also holds its waiting push; a B settle never does', () => {
  const settled = [];
  const unattendedHost = {
    shouldHoldPush: () => true,
    onTurnEnd: (id, detail) => settled.push({ id, detail }),
  };
  const waiting = fixture({ unattendedHost, pendingUserInput: true });
  waiting.machine.classifyTurnEnd(waiting.chatState, 's1', { classification: 'succeeded' });
  assert.equal(waiting.record.taskState.classifyState, 'W');
  assert.deepEqual(waiting.observed.pushes, [], 'W holds its waiting push');
  assert.equal(settled.length, 1);
  assert.equal(settled[0].detail.kind, 'settle');
  assert.equal(settled[0].detail.settle, 'W');
  assert.equal(typeof settled[0].detail.fallbackPush, 'function');

  settled.length = 0;
  const background = fixture({ unattendedHost, backgroundPending: true });
  background.machine.classifyTurnEnd(background.chatState, 's1', { classification: 'succeeded' });
  assert.equal(background.record.taskState.classifyState, 'B');
  assert.equal(background.observed.pushes.length, 1, 'B is owned by its own policy and still pushes');
  assert.deepEqual(background.observed.pushes[0][2], { classifyState: 'B' });
  assert.equal(settled.length, 0);
});

test('the naming scan cannot rewrite a fail_fast E', () => {
  const h = fixture({ classifyState: 'E', apiError: FAIL_FAST });
  h.machine.scanAndReclassify();
  const decision = h.machine.scanHistory.passes[0].decisions.find(entry => entry.sid === 's1');
  assert.equal(decision.decision, 'skipped-goal-resolved');
  assert.equal(h.observed.enqueued, 0);
  assert.equal(h.record.taskState.classifyState, 'E');
});

test('the naming scan skips any already-resolved goal regardless of turn state', () => {
  const h = fixture({ classifyState: 'E', apiError: null });
  h.machine.scanAndReclassify();
  const decision = h.machine.scanHistory.passes[0].decisions.find(entry => entry.sid === 's1');
  assert.equal(decision.decision, 'skipped-goal-resolved');
  assert.equal(h.observed.enqueued, 0);
});

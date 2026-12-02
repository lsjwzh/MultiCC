'use strict';

const assert = require('node:assert/strict');
const test = require('node:test');

const { createClassifyStateMachine } = require('../src/native/binding').signalPorts.attribution;
const { classifyDisplay } = require('../src/native/binding').classifyVocab;
const { recordsOf, appendClassifyHistory } = require('./helpers/session-records');

function fixture({
  cli = 'opencode', goal = '已识别任务', isStreaming = true, type = 'worker',
  history = null, auxText = null, auxError = null, taskShell = false, toolCalls = [], separationResult = null,
  board = null, messageSearch = null, ports = {},
} = {}) {
  const record = {
    id: 's1', kind: 'chat', cli, type,
    taskState: {
      classifyState: 'P', goal, phase: 'implementing',
      startedAt: Date.now() - 20 * 60_000,
      classifyHistory: [],
    },
  };
  const liveChild = {
    pid: 4242, killed: false, exitCode: null, signalCode: null,
  };
  const chatState = {
    cli,
    isStreaming,
    // Reproduce the incident: more than ten minutes without a JSONL event while
    // the OpenCode child remains alive inside a long-running tool.
    lastStreamAt: Date.now() - 11 * 60_000,
    turnStartedAt: Date.now() - 12 * 60_000,
    claudeProc: cli === 'claude' ? null : liveChild,
    currentTask: { goal, phase: 'implementing' },
    _currentTaskId: 'task-1',
    _taskShellReceiptId: taskShell ? 'sr-shell-turn' : null,
    currentToolCalls: toolCalls,
  };
  const persistedSessions = recordsOf([['s1', record]]);
  const chatSessions = new Map([['s1', chatState]]);
  const observed = {
    enqueued: 0, enqueuedTasks: [], transitions: 0,
    transitionResults: [], transitionOptions: [], broadcasts: [], summaries: [],
    statuses: [], pushes: [],
    boardReassignments: [], boardGroupLinks: [], shellSettlements: [], separations: [], annotations: [],
  };
  const auxQueue = {
    queue: [],
    isUnhealthy: () => false,
    hasPendingFor: () => false,
    cancelClassifyFor() {},
    enqueue(task) {
      observed.enqueued += 1;
      observed.enqueuedTasks.push(task);
      if (auxError) return Promise.reject(new Error(auxError));
      return Promise.resolve({ text: auxText || '已识别任务\n实现中\nW' });
    },
  };
  const machine = createClassifyStateMachine({
    persistedSessions,
    chatSessions,
    getSessionSummaries: () => new Map(),
    logger: { info() {}, warn() {}, error() {} },
    getAuxQueue: () => auxQueue,
    getSessionWorkHost: () => ({
      classifyTransition(_sessionId, _taskId, result, options) {
        observed.transitions += 1;
        observed.transitionResults.push(result);
        observed.transitionOptions.push(options);
      },
      classifyUnavailable() {},
    }),
    getLivenessRuntime: () => ({
      ownership() {
        const state = chatSessions.get('s1');
        if (!state) return { state: 'unknown', reason: 'no_chat_runtime' };
        const child = state.claudeProc;
        const liveChild = !!child && child.killed !== true
          && child.exitCode == null && child.signalCode == null;
        if (state.isStreaming || liveChild) return { state: 'active', reason: 'fixture_runner' };
        return { state: 'inactive', reason: 'fixture_idle' };
      },
    }),
    getTaskContextHost: () => ({
      recordGoal() {},
      continues: (_state, previous, forceNew) => !!previous && !forceNew,
      ownsTaskShell: () => taskShell,
      taskShellRecentTasks: () => taskShell ? [
        { taskId: 'task-1', taskName: '已识别任务' },
        { taskId: 'task-older', taskName: '历史任务' },
      ] : [],
      proposeTaskSeparation: (...args) => { observed.separations.push(args); return separationResult; },
      settleTaskShellAttribution: (...args) => observed.shellSettlements.push(args),
    }),
    getTaskBoardRuntime: () => ({
      getBoard: () => board,
      onTurnEnd() {},
      onMessagePersisted() {},
      reassignTurnTask(...args) { observed.boardReassignments.push(args); },
      linkRelatedTasks(...args) {
        observed.boardGroupLinks.push(args);
        return { ok: true, groupId: 'group-related' };
      },
      onTaskAttributionSettled() {},
    }),
    getUserInputSignalHost: () => ({ apply: (_sessionId, result) => result, pending: () => null }),
    getMessageSearch: () => messageSearch,
    getApiErrorHost: () => ({ recordApiError() {} }),
    getWaitInjector: () => ({ SYS_PREFIX: '[system]', resetAuto() {}, resetInterrupted() {} }),
    setTaskState: (_sessionId, patch) => {
      record.taskState = { ...record.taskState, ...patch };
    },
    getTaskState: value => value?.taskState || {},
    appendClassifyHistory: (id, entry, cutoff) => appendClassifyHistory(persistedSessions, id, entry, cutoff),
    setSessionSummary: (_sessionId, summary) => observed.summaries.push(summary),
    setSessionStatus: (_sessionId, patch) => observed.statuses.push(patch),
    chatBroadcast: (_sessionId, event) => observed.broadcasts.push(event),
    workspaceBroadcast() {},
    terminalBroadcast() {},
    triggerPush: (...args) => { observed.pushes.push(args); },
    evaluateTurnApiError() {},
    turnHasSideEffects: () => false,
    retryNotice: () => '',
    loadChatHistory: () => history || [{
      id: 'msg-scan-1', role: 'assistant', content: 'x'.repeat(40), taskId: 'task-1',
    }],
    appendChatMessage() {},
    annotateChatTurn: (...args) => { observed.annotations.push(args); return []; },
    ...ports,
  });
  return { machine, record, chatState, chatSessions, observed };
}

test('silent live turns remain P across OpenCode, Codex and Claude scans', () => {
  for (const cli of ['opencode', 'codex', 'claude']) {
    const h = fixture({ cli });
    h.machine.scanAndReclassify();
    assert.equal(h.observed.enqueued, 0, `${cli}: resolved live goal must be scan-skipped`);
    assert.equal(h.observed.transitions, 0, `${cli}: scan cannot transition a live turn`);
    assert.equal(h.record.taskState.classifyState, 'P', `${cli}: canonical state remains processing`);
    assert.equal(h.chatState.isStreaming, true, `${cli}: scan must not mutate turn liveness`);
  }
});

test('OpenCode live child protects the turn even if isStreaming was cleared early', () => {
  const h = fixture({ cli: 'opencode', isStreaming: false });
  h.machine.scanAndReclassify();
  assert.equal(h.observed.enqueued, 0);
  assert.equal(h.observed.transitions, 0);
  assert.equal(h.record.taskState.classifyState, 'P');
});

test('mid-turn goal discovery is observational and cannot publish a W verdict', async () => {
  const h = fixture({ cli: 'opencode', goal: '新任务' });
  h.machine.scanAndReclassify();
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(h.observed.enqueued, 1, 'unresolved goal may be classified for display');
  assert.equal(h.observed.enqueuedTasks[0].meta.anchorMessageId, 'msg-scan-1');
  assert.equal(h.observed.enqueuedTasks[0].meta.taskId, 'task-1');
  assert.equal(h.observed.transitions, 0, 'mid-turn W cannot reach the scheduler');
  assert.equal(h.record.taskState.classifyState, 'P');
  assert.equal(h.chatState.isStreaming, true);
});

test('scan retries a provisional identity even when its temporary title is resolved text', async () => {
  const h = fixture({ cli: 'opencode', goal: '跨平台桌面包壳与 GitHub Release' });
  h.record.taskState.taskIdentityPending = true;
  h.machine.scanAndReclassify();
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(h.observed.enqueued, 1);
  assert.match(h.observed.enqueuedTasks[0].systemPrompt, /候选 ID/);
  assert.equal(h.record.taskState.taskId, 'task-1', 'scan new/same fallback keeps the provisional id');
  assert.equal(h.record.taskState.classifyState, 'P');
});

test('scan never re-judges turn state after the runner is inactive', async () => {
  const h = fixture({ cli: 'opencode', isStreaming: false });
  h.chatState.claudeProc = null;
  h.machine.scanAndReclassify();
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(h.observed.enqueued, 0);
  assert.equal(h.observed.transitions, 0);
  assert.equal(h.record.taskState.classifyState, 'P');
});

test('unknown liveness fails closed before classify admission', () => {
  const h = fixture({ cli: 'opencode', isStreaming: false });
  h.chatSessions.delete('s1');
  h.machine.scanAndReclassify();
  assert.equal(h.observed.enqueued, 0);
  assert.equal(h.observed.transitions, 0);
  assert.equal(h.record.taskState.classifyState, 'P');
});

test('a B verdict waits on a background job, so its copy never asks the user to answer', () => {
  // B is the letter for "this turn idles on work running somewhere else". It
  // used to broadcast W's 「等待交互」 and write the canonical `waiting` status,
  // which is how a card with nothing to answer ended up telling the user to
  // answer it. Both now come from the letter: its own label, and its own
  // run state.
  const h = fixture({ cli: 'claude', type: 'gateway', isStreaming: false });
  h.chatState.claudeProc = null;
  h.machine.classifyTurnEnd(h.chatState, 's1', { classification: 'background-pending' });
  assert.equal(h.record.taskState.classifyState, 'B');
  assert.equal(h.observed.statuses.at(-1).status, 'background', 'not a blanket waiting');
  const notify = h.observed.broadcasts.filter(event => event.type === 'notify').pop();
  assert.equal(notify.classifyState, 'B');
  // Nobody can answer a background job — no copy on this path may ask.
  assert.match(notify.message, /^后台等待：已识别任务$/);
  assert.doesNotMatch(notify.message, /等待交互|等待你|回答/);
  // W keeps its own phrasing: the two letters must not share one sentence.
  const wLabel = classifyDisplay('W').label;
  assert.notEqual(wLabel, classifyDisplay('B').label);
});

test('a succeeded gateway turn deterministically reaches D without Aux classification', () => {
  const h = fixture({ cli: 'claude', type: 'gateway', isStreaming: false });
  h.chatState.claudeProc = null;
  h.machine.classifyTurnEnd(h.chatState, 's1', { classification: 'succeeded' });
  assert.equal(h.observed.enqueued, 0, 'gateway completion must not depend on Aux health');
  assert.equal(h.observed.transitions, 1);
  assert.equal(h.observed.transitionResults[0].state, 'D');
  assert.equal(h.observed.transitionResults[0].evidence, 'gateway_turn_succeeded');
  assert.equal(h.record.taskState.classifyState, 'D');
  const notify = h.observed.broadcasts.find(event => event.type === 'notify');
  assert.match(notify.taskShortCode, /^[0-9A-Z]{4}$/);
  assert.equal(notify.taskGoal, '已识别任务');
  assert.equal(
    notify.voiceMessage,
    `任务 ${notify.taskShortCode}，已识别任务，本轮执行成功`,
  );
});

function admissionHistory() {
  return [
    {
      id: 'msg-old', role: 'user', content: '修复 iOS 文件选择器',
      taskId: 'task-1', taskName: 'iOS文件选择器兼容相册图片',
    },
    {
      id: 'msg-new', role: 'user', content: '跨平台桌面包壳与 GitHub Release',
      taskId: 'task-candidate', taskStart: true, taskSource: 'router-tool',
    },
  ];
}

test('new admission first frame uses its provisional id/title while prior task is unfinished', () => {
  const h = fixture({ goal: 'iOS文件选择器兼容相册图片', history: admissionHistory() });
  h.chatState.currentTask.phase = 'wrapping';
  h.record.taskState.phase = 'wrapping';
  h.machine.ensureCurrentTask(
    h.chatState,
    's1',
    '跨平台桌面包壳与 GitHub Release',
    true,
    {
      taskId: 'task-candidate',
      taskText: '【任务派发方：Commander】\n\n跨平台桌面包壳与 GitHub Release',
    },
  );
  assert.equal(h.chatState._currentTaskId, 'task-candidate');
  assert.equal(h.chatState.currentTask.goal, '跨平台桌面包壳与 GitHub Release');
  assert.equal(h.record.taskState.taskIdentityPending, true);
  assert.equal(h.record.taskState.classifyState, 'P');
  assert.equal(h.observed.summaries.at(-1), '归类中：跨平台桌面包壳与 GitHub Release');
});

test('admission classify new promotes the provisional id without changing turn state', async () => {
  const h = fixture({
    goal: 'iOS文件选择器兼容相册图片',
    history: admissionHistory(),
    auxText: JSON.stringify({
      taskName: 'MultiCC 跨平台桌面壳', phase: 'implementing', relation: 'new', taskId: null,
    }),
  });
  h.chatState.currentUserText = '跨平台桌面包壳与 GitHub Release';
  h.machine.ensureCurrentTask(h.chatState, 's1', h.chatState.currentUserText, true, {
    taskId: 'task-candidate', taskText: h.chatState.currentUserText,
  });
  h.machine.runClassifyNow(h.chatState, 's1', {
    turnId: 'turn-new', source: 'admission', admittedTaskId: 'task-candidate',
  });
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(h.chatState._currentTaskId, 'task-candidate');
  assert.equal(h.record.taskState.taskId, 'task-candidate');
  assert.equal(h.record.taskState.goal, 'MultiCC 跨平台桌面壳');
  assert.equal(h.record.taskState.taskIdentityPending, false);
  assert.equal(h.record.taskState.classifyState, 'P', 'Aux must not rewrite D/W/B/E/P');
});

test('admission classify groups a related new task without replacing either task id', async () => {
  const h = fixture({
    goal: 'iOS文件选择器兼容相册图片',
    history: admissionHistory(),
    auxText: JSON.stringify({
      taskName: 'iOS 相册回归测试', phase: 'implementing', relation: 'new', taskId: null,
      relatedTaskId: 'task-1',
    }),
  });
  h.chatState.currentUserText = '为刚才的 iOS 文件选择器新增相册回归测试';
  h.machine.ensureCurrentTask(h.chatState, 's1', h.chatState.currentUserText, true, {
    taskId: 'task-candidate', taskText: h.chatState.currentUserText,
  });
  h.machine.runClassifyNow(h.chatState, 's1', {
    turnId: 'turn-related', source: 'admission', admittedTaskId: 'task-candidate',
  });
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(h.chatState._currentTaskId, 'task-candidate');
  assert.equal(h.record.taskState.taskId, 'task-candidate');
  assert.deepEqual(h.observed.boardGroupLinks, [['task-candidate', 'task-1']]);
  assert.equal(h.observed.boardReassignments.length, 0);
});

test('admission classify same re-points to the old canonical id and preserves rule facts', async () => {
  const h = fixture({
    goal: 'iOS文件选择器兼容相册图片',
    history: admissionHistory(),
    auxText: JSON.stringify({
      taskName: 'iOS文件选择器兼容相册图片',
      phase: 'verifying', relation: 'same', taskId: 'task-1',
    }),
  });
  h.chatState.currentUserText = '继续 #旧任务 的验证';
  h.machine.ensureCurrentTask(h.chatState, 's1', h.chatState.currentUserText, true, {
    taskId: 'task-candidate', taskText: h.chatState.currentUserText,
  });
  h.record.taskState.classifyState = 'B';
  h.record.taskState.classifyHistory.push({
    at: h.chatState.currentTask.startedAt + 1,
    taskId: 'task-candidate', goal: '候选标题', phase: 'planning',
    state: 'B', evidence: 'background_work_pending',
  });
  h.machine.runClassifyNow(h.chatState, 's1', {
    turnId: 'turn-same', source: 'admission', admittedTaskId: 'task-candidate',
  });
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(h.chatState._currentTaskId, 'task-1');
  assert.equal(h.record.taskState.taskId, 'task-1');
  assert.equal(h.record.taskState.classifyState, 'B');
  assert.deepEqual(
    {
      taskId: h.record.taskState.classifyHistory[0].taskId,
      goal: h.record.taskState.classifyHistory[0].goal,
      state: h.record.taskState.classifyHistory[0].state,
      evidence: h.record.taskState.classifyHistory[0].evidence,
    },
    {
      taskId: 'task-1', goal: 'iOS文件选择器兼容相册图片',
      state: 'B', evidence: 'background_work_pending',
    },
  );
});

test('explicit old-task continuation keeps its canonical id/title without a pending stale frame', () => {
  const h = fixture({ goal: 'iOS文件选择器兼容相册图片', history: admissionHistory() });
  h.record.taskState.taskId = 'task-1';
  h.machine.ensureCurrentTask(h.chatState, 's1', '#ABCD 继续验证', true, {
    taskId: 'task-1', explicitContinuation: true,
  });
  assert.equal(h.chatState._currentTaskId, 'task-1');
  assert.equal(h.chatState.currentTask.goal, 'iOS文件选择器兼容相册图片');
  assert.equal(h.record.taskState.taskIdentityPending, false);
  assert.equal(h.observed.summaries.at(-1), '处理中：iOS文件选择器兼容相册图片');
});

test('identity-locked continuation ignores a malformed new-related model verdict', async () => {
  const h = fixture({
    goal: 'iOS文件选择器兼容相册图片',
    history: admissionHistory(),
    auxText: JSON.stringify({
      taskName: '错误拆分', phase: 'planning', relation: 'new', taskId: null,
      relatedTaskId: 'task-candidate',
    }),
  });
  h.record.taskState.taskId = 'task-1';
  h.chatState.currentUserText = '#ABCD 继续验证';
  h.machine.runClassifyNow(h.chatState, 's1', {
    turnId: 'turn-locked', source: 'admission', identityLocked: true,
    admittedTaskId: 'task-1',
  });
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(h.chatState._currentTaskId, 'task-1');
  assert.equal(h.record.taskState.taskId, 'task-1');
  assert.equal(h.observed.boardGroupLinks.length, 0);
  assert.equal(h.observed.boardReassignments.length, 0);
});

test('task-shell turn settles a new business task after a read-only response', async () => {
  const h = fixture({
    taskShell: true,
    isStreaming: false,
    history: [
      { id: 'u-shell', role: 'user', content: 'new topic', taskId: 'task-1', turnId: 'turn-shell' },
      { id: 'a-shell', role: 'assistant', content: 'completed answer', taskId: 'task-1', turnId: 'turn-shell' },
    ],
    auxText: JSON.stringify({
      taskName: '全新主题', phase: 'planning', relation: 'new', taskId: null,
    }),
  });
  h.record.taskBoundTaskId = 'task-1';
  h.record.taskState.classifyState = 'D';
  h.chatState.currentUserText = '现在讨论一个全新主题';
  h.machine.runClassifyNow(h.chatState, 's1', { turnId: 'turn-shell', admittedTaskId: 'task-1' });
  await new Promise(resolve => setImmediate(resolve));
  assert.notEqual(h.record.taskState.taskId, 'task-1');
  assert.equal(h.observed.shellSettlements.length, 1);
  assert.equal(h.observed.shellSettlements[0][1], 'sr-shell-turn');
  assert.equal(h.observed.shellSettlements[0][2].taskName, '全新主题');
});

test('task-shell attribution is independent of execution side effects', async () => {
  const h = fixture({
    taskShell: true,
    toolCalls: [{ name: 'apply_patch' }],
    auxText: JSON.stringify({
      taskName: '错误迁移目标', phase: 'implementing', relation: 'new', taskId: null,
    }),
  });
  h.record.taskBoundTaskId = 'task-1';
  h.chatState.currentUserText = '修改代码';
  h.machine.runClassifyNow(h.chatState, 's1', { turnId: 'turn-write', admittedTaskId: 'task-1' });
  await new Promise(resolve => setImmediate(resolve));
  assert.notEqual(h.record.taskState.taskId, 'task-1');
  assert.notEqual(h.observed.shellSettlements[0][2].taskId, 'task-1');
  assert.equal(h.observed.shellSettlements[0][2].relation, 'new');
});

test('task-shell attribution advances independently of success, waiting or partial output', async () => {
  for (const [state, partial] of [['E', true], ['W', false], ['B', false], ['P', false], ['D', true]]) {
    const h = fixture({ taskShell: true, isStreaming: false,
      history: [
        { id: 'u', role: 'user', content: 'list products', taskId: 'task-1', turnId: 'turn-failed' },
        { id: 'a', role: 'assistant', content: 'progress', partial, taskId: 'task-1', turnId: 'turn-failed' },
      ], auxText: JSON.stringify({ taskName: 'listing', relation: 'new', taskId: null }) });
    h.record.taskState.classifyState = state;
    h.chatState.currentUserText = 'continue';
    h.machine.runClassifyNow(h.chatState, 's1', { turnId: 'turn-failed' });
    // Mimic cleared buffers/a later healthy state before asynchronous Aux resolves.
    h.chatState.currentToolCalls = []; h.record.taskState.classifyState = 'D';
    await new Promise(resolve => setImmediate(resolve));
    assert.notEqual(h.observed.shellSettlements[0][2].taskId, 'task-1', state);
    assert.equal(h.observed.shellSettlements[0][2].turnId, 'turn-failed', state);
  }
});

test('delayed attribution with a superseded anchor cannot overwrite the newer task', async () => {
  const h = fixture({ goal: '更新后的任务', history: admissionHistory() });
  h.chatState._currentTaskId = 'task-newer';
  h.record.taskState.taskId = 'task-newer';
  const result = await h.machine.applyTaskAttributionResult(h.chatState, 's1', {
    taskName: '过期任务', phase: 'planning', relation: 'new', taskId: null,
  }, {
    taskId: 'task-candidate', resolvedTaskId: 'task-candidate',
    anchorMessageId: 'msg-old',
    anchorStatus: { changed: true, observedAnchorMessageId: 'msg-new' },
  });
  assert.equal(result.superseded, true);
  assert.equal(h.chatState._currentTaskId, 'task-newer');
  assert.equal(h.record.taskState.taskId, 'task-newer');
  assert.equal(h.chatState.currentTask.goal, '更新后的任务');
});

// ── 规则判定提交 D 时不得宣布「达成目标」 ────────────────────────────────────
//
// D 只描述「这一轮正常收尾」，不是「任务做完了」。轮次规则没有任何目标证据，所以
// 它提交的 D 必须保持无子状态（首屏/推送都是「执行成功」），phase 也不能被它强制
// 成 done（vocab 的 phase 映射正是拿 done 当「达成目标」的兜底）。子状态只由随后
// 的 Aux 归因答案或用户手动「标记达成目标」写入。线上事故：Aux 因 429/超忙没有
// 回来，规则判定的「达成目标 · 已完成」就永久留在了卡片上。

test('a rule-committed D keeps no goal sub-state and the task phase', () => {
  // No currentUserText/currentAssistantText: runClassifyNow returns early, so this
  // is exactly the "rule verdict committed and Aux never answered" shape.
  const h = fixture({ goal: '把登录页改成暗色', isStreaming: false });
  h.chatState.claudeProc = null;
  h.chatState.currentTask.phase = 'implementing';
  h.machine.classifyTurnEnd(h.chatState, 's1', { classification: 'succeeded' });
  assert.equal(h.observed.enqueued, 0, 'no Aux answer in this scenario');

  assert.equal(h.record.taskState.classifyState, 'D');
  assert.equal(h.record.taskState.goalState, null, '规则只证明这一轮收尾，不能宣布达成目标');
  assert.equal(h.record.taskState.phase, 'implementing', '规则判定不得把 phase 推成 done');
  assert.equal(h.chatState.currentTask.phase, 'implementing');

  const row = h.record.taskState.classifyHistory.at(-1);
  assert.equal(row.state, 'D');
  assert.equal(row.goalState, null, '历史行回放也不能带「达成目标」');
  assert.equal(row.phase, 'implementing');

  const notify = h.observed.broadcasts.filter(event => event.type === 'notify').pop();
  assert.equal(notify.goalState, null);
  assert.match(notify.message, /^执行成功：把登录页改成暗色$/);
  const push = h.observed.pushes.at(-1);
  assert.equal(push[3].goalState, null, '锁屏推送同样只说「执行成功」');
  assert.doesNotMatch(push[2], /达成目标|需要交互/);
});

test('the model attribution answer still refines the rule D into 达成目标', async () => {
  const h = fixture({
    goal: '把登录页改成暗色', isStreaming: false,
    auxText: JSON.stringify({
      taskName: '把登录页改成暗色', phase: 'done', goalState: 'achieved',
      relation: 'same', taskId: 'task-1',
    }),
  });
  h.chatState.claudeProc = null;
  h.chatState.currentUserText = '把登录页改成暗色';
  h.machine.classifyTurnEnd(h.chatState, 's1', { classification: 'succeeded' });
  assert.equal(h.record.taskState.goalState, null, '规则提交时还没有答案');
  await new Promise(resolve => setImmediate(resolve));

  assert.equal(h.record.taskState.classifyState, 'D', '精修只动子状态/阶段，不动字母');
  assert.equal(h.record.taskState.goalState, 'achieved');
  assert.equal(h.record.taskState.phase, 'done');
  assert.equal(h.record.taskState.classifyHistory.at(-1).goalState, 'achieved');
});

test('an interact answer from the model lands on the rule D unchanged', async () => {
  const h = fixture({
    goal: '把登录页改成暗色', isStreaming: false,
    auxText: JSON.stringify({
      taskName: '把登录页改成暗色', phase: 'verifying', goalState: 'interact',
      relation: 'same', taskId: 'task-1',
    }),
  });
  h.chatState.claudeProc = null;
  h.chatState.currentUserText = '把登录页改成暗色';
  h.machine.classifyTurnEnd(h.chatState, 's1', { classification: 'succeeded' });
  await new Promise(resolve => setImmediate(resolve));

  assert.equal(h.record.taskState.goalState, 'interact');
  assert.equal(h.record.taskState.phase, 'verifying');
  assert.equal(h.record.taskState.classifyHistory.at(-1).goalState, 'interact');
});

test('a failed Aux answer leaves the rule D with no fabricated sub-state', async () => {
  const h = fixture({ goal: '把登录页改成暗色', isStreaming: false, auxError: 'Service is too busy' });
  h.chatState.claudeProc = null;
  h.chatState.currentUserText = '把登录页改成暗色';
  h.machine.classifyTurnEnd(h.chatState, 's1', { classification: 'succeeded' });
  await new Promise(resolve => setImmediate(resolve));

  assert.equal(h.observed.enqueued, 1, '归因仍会尝试一次');
  assert.equal(h.record.taskState.classifyState, 'D');
  assert.equal(h.record.taskState.goalState, null, 'Aux 失败时不得留下任何子状态');
  assert.equal(h.record.taskState.phase, 'implementing');
});

test('a manual 达成目标 mark inside the current task survives the rule commit', () => {
  const h = fixture({ goal: '把登录页改成暗色', isStreaming: false });
  h.chatState.claudeProc = null;
  // 用户已把同一任务里上一轮手动标成「达成目标」。
  h.record.taskState.goalState = 'achieved';
  h.record.taskState.goalStateManualAt = Date.now();
  h.machine.classifyTurnEnd(h.chatState, 's1', { classification: 'succeeded' });
  assert.equal(h.record.taskState.goalState, 'achieved', '手动标记是规则层唯一的真实证据，必须保住');

  // 旧任务留下的手动标记不算当前任务的证据。
  const stale = fixture({ goal: '把登录页改成暗色', isStreaming: false });
  stale.chatState.claudeProc = null;
  stale.record.taskState.goalState = 'achieved';
  stale.record.taskState.goalStateManualAt = stale.record.taskState.startedAt - 1;
  stale.machine.classifyTurnEnd(stale.chatState, 's1', { classification: 'succeeded' });
  assert.equal(stale.record.taskState.goalState, null, '任务之外的手动标记不得泄漏到这一轮');
});

test('gateway turns keep their own D sub-state (their transaction is the evidence)', () => {
  const h = fixture({ goal: '把登录页改成暗色', isStreaming: false, type: 'gateway' });
  h.chatState.claudeProc = null;
  h.machine.classifyTurnEnd(h.chatState, 's1', { classification: 'succeeded' });
  assert.equal(h.record.taskState.classifyState, 'D');
  assert.equal(h.record.taskState.phase, 'done');
  assert.equal(h.record.taskState.goalState, 'achieved', 'gateway_turn_succeeded 保留原 phase 映射');
});

// ── D 判定落地后，归因答案把 goalState 精修回去 ──────────────────────────────
//
// 轮次规则的 D 判定先提交，此刻它不带任何子状态（首屏/推送只说「执行成功」）；
// 归因 aux 的答案后到：applyTaskAttributionResult 在判定仍是 D 时用模型直出的
// goalState 精修 taskState 与对应 D 历史行。三件事要钉住：模型值优先、模型没给
// 但带来新鲜 phase 时按映射重算、非 D 不采信。

function dRefineFixture({ classifyState, historyGoalState, taskGoalState }) {
  const h = fixture({ goal: '把登录页改成暗色' });
  h.chatState._currentTaskId = 'task-1';
  h.record.taskState = {
    ...h.record.taskState,
    classifyState,
    taskId: 'task-1',
    goalState: taskGoalState,
    classifyHistory: [{
      at: h.record.taskState.startedAt + 1000,
      taskId: 'task-1', goal: '把登录页改成暗色', phase: 'done',
      state: 'D', goalState: historyGoalState,
    }],
  };
  return h;
}

test('a still-D verdict is refined by the model goalState when attribution lands', async () => {
  const h = dRefineFixture({ classifyState: 'D', historyGoalState: 'achieved', taskGoalState: 'achieved' });
  const result = await h.machine.applyTaskAttributionResult(h.chatState, 's1', {
    taskName: '把登录页改成暗色', phase: 'verifying', goalState: 'interact',
    relation: 'same', taskId: 'task-1',
  }, {
    taskId: 'task-1', resolvedTaskId: 'task-1',
    anchorMessageId: 'msg-scan-1',
    anchorStatus: { changed: false, observedAnchorMessageId: 'msg-scan-1' },
  });
  assert.equal(result.superseded, false);
  // 模型值优先：即使精修后的 phase=verifying 按映射会是 interact、原值是 achieved，
  // 这里也直接采信模型的 interact。
  assert.equal(h.record.taskState.goalState, 'interact');
  assert.equal(h.record.taskState.classifyState, 'D', '精修只动子状态，不动规则判定的字母');
  const row = h.record.taskState.classifyHistory.at(-1);
  assert.equal(row.goalState, 'interact', 'D 历史行跟着精修，回放出来的就是卡片最终显示的子状态');
  assert.equal(row.state, 'D');
});

test('model goalState missing falls back to the fresh phase mapping, un-polluting the forced done', async () => {
  // 盘上仍是「旧规则提交留下的 achieved + phase=done」这种被污染的状态；归因答案
  // 没有 goalState，但带来了自己的 phase=verifying → 按映射重算成 interact，污染被纠正。
  const h = dRefineFixture({ classifyState: 'D', historyGoalState: 'achieved', taskGoalState: 'achieved' });
  await h.machine.applyTaskAttributionResult(h.chatState, 's1', {
    taskName: '把登录页改成暗色', phase: 'verifying', goalState: null,
    relation: 'same', taskId: 'task-1',
  }, {
    taskId: 'task-1', resolvedTaskId: 'task-1',
    anchorMessageId: 'msg-scan-1',
    anchorStatus: { changed: false, observedAnchorMessageId: 'msg-scan-1' },
  });
  assert.equal(h.record.taskState.goalState, 'interact');
  assert.equal(h.record.taskState.classifyHistory.at(-1).goalState, 'interact');
});

test('a non-D verdict never adopts the model goalState', async () => {
  const h = dRefineFixture({ classifyState: 'W', historyGoalState: 'achieved', taskGoalState: null });
  await h.machine.applyTaskAttributionResult(h.chatState, 's1', {
    taskName: '把登录页改成暗色', phase: 'verifying', goalState: 'achieved',
    relation: 'same', taskId: 'task-1',
  }, {
    taskId: 'task-1', resolvedTaskId: 'task-1',
    anchorMessageId: 'msg-scan-1',
    anchorStatus: { changed: false, observedAnchorMessageId: 'msg-scan-1' },
  });
  // 非 D 不采信：W 的卡片说的是 W 自己的词，goalState 不落盘、历史 D 行原样保留。
  assert.equal(h.record.taskState.goalState, null);
  assert.equal(h.record.taskState.classifyState, 'W');
  assert.equal(h.record.taskState.classifyHistory.at(-1).goalState, 'achieved');
});

test('low relevance in a locked shell allocates the related task identity without changing rule state', async () => {
  const history = [
    { id: 'u0', role: 'user', content: 'Original', taskId: 'task-1' },
    { id: 'u1', role: 'user', content: 'Unrelated work', taskId: 'task-1', turnId: 'turn-low' },
    { id: 'a1', role: 'assistant', content: 'Finished', taskId: 'task-1', turnId: 'turn-low' },
  ];
  const h = fixture({ taskShell: true, isStreaming: false, history,
    separationResult: { id: 'sep-1', state: 'pending', taskId: 'task-split', title: 'Unrelated work' },
    auxText: JSON.stringify({ relation: 'new', taskName: 'Wrong rename', contextRelevance: 'low', splitTaskName: 'Unrelated work' }) });
  h.record.taskState.taskId = 'task-1'; h.record.taskState.classifyState = 'D';
  h.chatState.currentUserText = 'Unrelated work';
  h.machine.runClassifyNow(h.chatState, 's1', { turnId: 'turn-low', identityLocked: true });
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(h.observed.separations.length, 1);
  assert.equal(h.observed.separations[0][2].separation.title, 'Unrelated work');
  assert.equal(h.record.taskState.taskId, 'task-1');
  assert.equal(h.record.taskState.goal, '已识别任务');
  assert.equal(h.record.taskState.classifyState, 'D');
  assert.equal(h.observed.annotations.at(-1)[2].taskId, 'task-split');
  assert.equal(h.observed.shellSettlements.length, 0);
  assert.equal(h.observed.boardReassignments.length, 0);
});

// relation=new 配 relevance=high 是同仓库连续迭代的常态（模型认为「同主题有
// 关联」），只听 low 信号弹窗永远不出现——新任务判定本身也要汇到同一个
// 用户确认弹窗，标题取模型给新任务起的名字。
test('relation=new with high relevance still raises the separation confirmation', async () => {
  const history = [
    { id: 'u0', role: 'user', content: 'Original feature', taskId: 'task-1' },
    { id: 'u1', role: 'user', content: 'Different feature', taskId: 'task-1', turnId: 'turn-new' },
    { id: 'a1', role: 'assistant', content: 'Done', taskId: 'task-1', turnId: 'turn-new' },
  ];
  const h = fixture({ taskShell: true, isStreaming: false, history,
    separationResult: { id: 'sep-2', state: 'pending', taskId: 'task-split', title: '修复 limit bar 不更新' },
    auxText: JSON.stringify({ relation: 'new', taskName: '修复 limit bar 不更新', contextRelevance: 'high', splitTaskName: null }) });
  h.record.taskState.taskId = 'task-1'; h.record.taskState.classifyState = 'D';
  h.chatState.currentUserText = 'Different feature';
  h.machine.runClassifyNow(h.chatState, 's1', { turnId: 'turn-new' });
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(h.observed.separations.length, 1);
  assert.equal(h.observed.separations[0][2].separation.title, '修复 limit bar 不更新');
  assert.equal(h.record.taskState.taskId, 'task-1', '规则状态仍属于原执行会话');
  assert.equal(h.observed.annotations.at(-1)[2].taskId, 'task-split', '显示归属在弹框时已经拆分');
  assert.equal(h.observed.shellSettlements.length, 0);
  assert.equal(h.observed.boardReassignments.length, 0);
});

// 弹窗不可提出（首轮无前序/锚点过期 → propose 返回 null）时必须落回原来的
// 归属候选路径，新任务判定不能就这么丢掉。
test('relation=new falls back to attribution handling when no separation can be proposed', async () => {
  const history = [
    { id: 'u0', role: 'user', content: 'Original feature', taskId: 'task-1' },
    { id: 'u1', role: 'user', content: 'Different feature', taskId: 'task-1', turnId: 'turn-new' },
    { id: 'a1', role: 'assistant', content: 'Done', taskId: 'task-1', turnId: 'turn-new' },
  ];
  const h = fixture({ taskShell: true, isStreaming: false, history, separationResult: null,
    auxText: JSON.stringify({ relation: 'new', taskName: '修复 limit bar 不更新', contextRelevance: 'high', splitTaskName: null }) });
  h.record.taskState.taskId = 'task-1'; h.record.taskState.classifyState = 'D';
  h.chatState.currentUserText = 'Different feature';
  h.machine.runClassifyNow(h.chatState, 's1', { turnId: 'turn-new' });
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(h.observed.separations.length, 1, '仍然尝试过提出分离建议');
  assert.equal(h.observed.shellSettlements.length, 1, 'propose 无果后回归归属结算路径');
});

// 用户已经对这个标题点过「留在当前会话」：propose 返回同一个 kept 任务，后续轮
// 继续归到它名下，但不能再建归属候选或弹出新的任务。
test('a previously kept split title reuses its task identity without attribution churn', async () => {
  const history = [
    { id: 'u0', role: 'user', content: 'Original feature', taskId: 'task-1' },
    { id: 'u1', role: 'user', content: 'Different feature', taskId: 'task-1', turnId: 'turn-new' },
    { id: 'a1', role: 'assistant', content: 'Done', taskId: 'task-1', turnId: 'turn-new' },
  ];
  const h = fixture({ taskShell: true, isStreaming: false, history,
    separationResult: { id: 'sep-3', state: 'kept', taskId: 'task-split', title: '修复 limit bar 不更新' },
    auxText: JSON.stringify({ relation: 'new', taskName: '修复 limit bar 不更新', contextRelevance: 'high', splitTaskName: null }) });
  h.record.taskState.taskId = 'task-1'; h.record.taskState.classifyState = 'D';
  h.chatState.currentUserText = 'Different feature';
  h.machine.runClassifyNow(h.chatState, 's1', { turnId: 'turn-new' });
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(h.observed.separations.length, 1);
  assert.equal(h.record.taskState.taskId, 'task-1');
  assert.equal(h.observed.annotations.at(-1)[2].taskId, 'task-split');
  assert.equal(h.observed.shellSettlements.length, 0);
  assert.equal(h.observed.boardReassignments.length, 0);
});

// ── 消息索引接线 ─────────────────────────────────────────────────────────────
// 归因可以问两份语料：任务板自己的摘录，以及消息索引里的完整对话正文。后者是可
// 选的宿主 port，所以两件事都要钉住——接上时它确实被问到、被排除掉自身，不接或
// 报错时归因结果一个字都不变。

const MESSAGE_BOARD = {
  modules: {},
  deletedTaskIds: [],
  tasks: {
    'task-silent': {
      id: 'task-silent', title: '收尾', dirId: 'dir-web', status: 'active', updatedAt: 1,
      areas: [], refs: [{ sessionId: 'sess-silent' }],
    },
  },
};

test('a message-only candidate reaches the attribution prompt, asked without this session', async () => {
  const queries = [];
  const h = fixture({
    goal: '新任务',
    board: MESSAGE_BOARD,
    messageSearch: {
      findMessages(options) {
        queries.push(options);
        return [{ sessionId: 'sess-silent', messageId: 'm1', kind: 'user', score: 3,
          snippet: { text: '当时在讨论检索命中的排序', ranges: [] } }];
      },
      syncSession: () => null,
    },
  });
  h.chatState.currentUserText = '全文检索';
  h.machine.scanAndReclassify();
  await new Promise(resolve => setImmediate(resolve));

  assert.equal(queries.length, 1, '扫描路径问了一次消息索引');
  assert.deepEqual(queries[0].excludeRefIds, ['s1'],
    '正在被判定的一轮就在自己的历史里，自检索不算证据');
  assert.ok(queries[0].limit > 1, '给的是候选页而不是单条');
  assert.equal(h.observed.enqueued, 1);
  const prompt = h.observed.enqueuedTasks[0].systemPrompt;
  assert.match(prompt, /内容相关任务（/);
  assert.match(prompt, /task-silent: 收尾（.*检索命中的排序.*）/,
    '任务板上搜不到的候选，靠会话正文找回来');
  assert.match(prompt, /不要仅因命中就复用它的 taskId/);
});

test('the turn that just ended is nudged into the message index', () => {
  const synced = [];
  const h = fixture({
    cli: 'claude', type: 'gateway', isStreaming: false,
    messageSearch: { findMessages: () => [], syncSession: id => { synced.push(id); return {}; } },
  });
  h.chatState.claudeProc = null;
  h.machine.classifyTurnEnd(h.chatState, 's1', { classification: 'succeeded' });
  // 轮到这一轮就会话自己增量同步，而不是等下一次 60s 扫描——刚说完的话正是下一轮最
  // 可能被检索到的内容。
  assert.deepEqual(synced, ['s1']);
  assert.equal(h.record.taskState.classifyState, 'D');
});

test('an unwired or broken message index changes no verdict and no prompt', async () => {
  // 宿主没接 port：候选只有任务板那一份。
  const unwired = fixture({ goal: '新任务', board: MESSAGE_BOARD });
  unwired.chatState.currentUserText = '全文检索';
  unwired.machine.scanAndReclassify();
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(unwired.observed.enqueued, 1);
  assert.doesNotMatch(unwired.observed.enqueuedTasks[0].systemPrompt, /内容相关任务/);

  // 接了一个坏掉的索引：报错只能少一批候选，判定与状态都不受影响。
  const throwing = fixture({
    cli: 'claude', type: 'gateway', isStreaming: false, board: MESSAGE_BOARD,
    messageSearch: {
      findMessages() { throw new Error('database is closed'); },
      syncSession() { throw new Error('database is closed'); },
    },
  });
  throwing.chatState.claudeProc = null;
  throwing.machine.classifyTurnEnd(throwing.chatState, 's1', { classification: 'succeeded' });
  assert.equal(throwing.record.taskState.classifyState, 'D', '索引坏了不能改变回合判定');
  assert.equal(throwing.observed.transitions, 1);
  assert.equal(throwing.observed.enqueued, 0);
});

test('分类扫描历史按实例隔离，只保留最近 100 轮和每轮前 400 条决定', () => {
  const first = fixture().machine.scanHistory;
  const second = fixture().machine.scanHistory;
  for (let i = 0; i < 101; ++i) first.push({ decisions: [i] });
  const record = { decisions: Array.from({ length: 402 }, (_, i) => i) };
  first.push(record);
  assert.equal(first.seq, 102);
  assert.equal(first.passes.length, 100);
  assert.equal(first.passes.at(-1).pass, 3);
  assert.equal(first.passes[0], record);
  assert.equal(record.decisionsTruncated, true);
  assert.equal(record.decisions.length, 400);
  assert.equal(record.decisions.at(-1), 399);
  assert.deepEqual([second.seq, second.passes], [0, []]);
});

test('attribution rejects with the original activation error and annotates superseded turns best-effort', async () => {
  const fault = new Error('activation failed');
  for (const activateTurnAsync of [() => { throw fault; }, () => Promise.reject(fault)]) {
    const { machine, chatState } = fixture({ ports: { getUserInputSignalHost: () => ({ activateTurnAsync }) } });
    const pending = machine.applyTaskAttributionResult(chatState, 's1', { relation: 'same' }, {
      anchorStatus: { changed: false },
    });
    assert.ok(pending instanceof Promise);
    await assert.rejects(pending, error => error === fault);
  }
  const warnings = [];
  const { machine, chatState } = fixture({ ports: {
    annotateChatTurn: () => Promise.reject(fault),
    logger: { info() {}, warn: (event, details) => warnings.push([event, details]) },
  } });
  const settled = await machine.applyTaskAttributionResult(chatState, 's1', {}, { supersededReason: 'newer_aux_request' });
  assert.deepEqual(settled.annotated, []);
  assert.equal(settled.superseded, true);
  assert.deepEqual(warnings, [['aux_message_annotation_failed', { sessionId: 's1', error: fault.message }]]);
});

test('admission preserves legacy title serialization and sequence coercion exceptions', () => {
  const { machine, chatState } = fixture();
  const title = { toJSON(key) { assert.equal(key, 'value'); return '从历史记录恢复任务'; } };
  assert.equal(machine.ensureCurrentTask(chatState, 's1', title, true).goal, '从历史记录恢复任务');
  chatState.currentTask.turnSeq = { [Symbol.toPrimitive](hint) { assert.equal(hint, 'default'); return '07'; } };
  assert.equal(machine.ensureCurrentTask(chatState, 's1', '').turnSeq, '071');
  const fault = new Error('legacy getter');
  chatState.currentTask.turnSeq = { valueOf() { throw fault; } };
  assert.throws(() => machine.ensureCurrentTask(chatState, 's1', ''), error => error === fault);
  assert.throws(() => machine.ensureCurrentTask(chatState, 's1', { toJSON() { throw fault; } }, true), error => error === fault);
});

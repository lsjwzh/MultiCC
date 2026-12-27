'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');
const vm = require('node:vm');

const liveUiApi = require('../public/chat-live-ui');
require('../public/chat-rate-limit'); // registers global.MultiCCChatRateLimit for the rate_limit_event case
require('../public/chat-session-queue');
const userInputCardApi = require('../public/chat-user-input-card');
const eventApi = require('../public/chat-event-controller');

const ROOT = path.join(__dirname, '..');

// 目录是断言的中文来源：界面文案走 t()，测试就注入同一份 Web 目录，见 zhT。
const I18N_CTX = { window: {} };
vm.runInNewContext(fs.readFileSync(path.join(ROOT, 'public/i18n-catalog.js'), 'utf8'), I18N_CTX, {
  filename: 'public/i18n-catalog.js',
});
const ZH = I18N_CTX.window.MULTICC_I18N_CATALOG.zh;
const EN = I18N_CTX.window.MULTICC_I18N_CATALOG.en;
const dictT = dict => (key, params) => String(dict[key] ?? key)
  .replace(/\{(\w+)\}/g, (_, name) => (params && name in params ? String(params[name]) : `{${name}}`));
const zhT = dictT(ZH);
// 暂存消息的 dock 也走 t()：页面在 chat.js 里注入 tt，测试在这里注入目录。
global.MultiCCChatSessionQueue.configure({ translate: zhT });

function classList() {
  const values = new Set();
  return {
    add(...names) { names.forEach(name => values.add(name)); },
    remove(...names) { names.forEach(name => values.delete(name)); },
    contains(name) { return values.has(name); },
    toggle(name, force) {
      if (force === true) values.add(name);
      else if (force === false) values.delete(name);
      else if (values.has(name)) values.delete(name);
      else values.add(name);
    },
  };
}

class FakeElement {
  constructor(tag = 'div') {
    this.tagName = tag.toUpperCase();
    this.children = [];
    this.className = '';
    this.classList = classList();
    this.style = {};
    this.textContent = '';
    this.dataset = {};
    this.parentNode = null;
  }

  append(...children) { children.forEach(child => this.appendChild(child)); }
  replaceChildren(...children) {
    this.children.forEach(child => { child.parentNode = null; });
    this.children = [];
    this.append(...children);
  }
  appendChild(child) {
    if (child == null) return child;
    child.parentNode = this;
    this.children.push(child);
    return child;
  }
  prepend(child) { child.parentNode = this; this.children.unshift(child); }
  remove() {
    if (!this.parentNode) return;
    this.parentNode.children = this.parentNode.children.filter(child => child !== this);
    this.parentNode = null;
  }
  addEventListener(type, handler) {
    if (type === 'click') (this._onClick = this._onClick || []).push(handler);
  }
  click() { for (const fn of this._onClick || []) fn({ stopPropagation() {} }); }
  focus() {}
  select() {}
  querySelector(selector) {
    const className = selector.startsWith('.') ? selector.slice(1) : null;
    if (!className) return null;
    return this.walk().find(element => String(element.className || '').split(/\s+/).includes(className)) || null;
  }
  querySelectorAll(selector) {
    const className = selector.startsWith('.') ? selector.slice(1) : null;
    return className
      ? this.walk().filter(element => String(element.className || '').split(/\s+/).includes(className))
      : [];
  }
  walk() { return this.children.flatMap(child => [child, ...(child.walk ? child.walk() : [])]); }
}

function fakeDocument() {
  const ids = new Map();
  const document = {
    title: 'MultiCC Chat',
    body: new FakeElement('body'),
    createElement: tag => new FakeElement(tag),
    createTextNode(text) { const node = new FakeElement('#text'); node.textContent = text; return node; },
    getElementById: id => ids.get(id) || null,
    addEventListener() {},
    removeEventListener() {},
  };
  return { document, ids };
}

function controllerFixture(hostOverrides) {
  const { document } = fakeDocument();
  const messages = new FakeElement('div');
  const rawLiveUi = liveUiApi.createLiveUi({
    document,
    messagesEl: messages,
    translate: key => key,
    maybeScrollToBottom() {},
    retryTransport() {},
    isRestarting: () => false,
    debug() {},
  });
  const progressCalls = [];
  const liveUi = {
    ...rawLiveUi,
    pushDanmaku: (...args) => progressCalls.push(args),
  };
  const calls = [];
  const debugCalls = [];
  let pendingInputId = null;
  const content = new FakeElement('div');
  content.className = 'msg-content';
  const bubble = new FakeElement('div');
  bubble.appendChild(content);
  const tools = [];
  const clientMessages = new Map();
  const historyView = {
    createAssistantBubble() { calls.push('create-bubble'); return bubble; },
    createToolCard(name, id) { return { name, id }; },
    appendToolCard(_content, card) { tools.push(card); },
    updateToolInput(tool) { calls.push(['tool-input', tool.inputJson]); },
    addToolResult(tool, text, error) { calls.push(['tool-result', tool.id, text, !!error]); },
    tagLatestMessage(role, id) { calls.push(['tag', role, id]); },
    commitMessage(message, hostState = {}) {
      calls.push(['commit', message]);
      return {
        node: null,
        currentElement: hostState.currentElement || null,
        lastUserElement: hostState.lastUserElement || null,
      };
    },
    findByClientMsgId(clientMsgId) { return clientMessages.get(clientMsgId) || null; },
    visibleIds() { return []; },
    clearMessages() { calls.push('clear'); },
    renderStepsProgress(_content, steps) { calls.push(['steps-progress', steps]); },
    removeStepsProgress() { calls.push(['steps-remove']); },
  };
  const historyStore = {
    acceptHistory(message) { calls.push(['history', message.messages?.length || 0]); return { message }; },
  };
  const state = {
    sessionId: null,
    pendingCancel: false,
    isStreaming: false,
    sessionEffort: '',
    sessionEffectiveEffort: '',
    sessionProvider: '',
    sessionProviderDisplayName: '',
    sessionCliStates: {},
    cliAvailability: {},
    sessionAgent: '',
    pendingCliHandoff: null,
    sessionEffectiveModel: '',
    sessionModel: '',
    providerId: null,
    providerName: null,
    providerTokenWindows: null,
    claudeFiveHourRateLimit: null,
    roleTokens: { main: null, sub: null, subByProvider: [] },
    currentMsgEl: null,
    currentTextContent: '',
    currentToolCards: new Map(),
    activeContentType: null,
    activeContentIndex: -1,
    currentCli: 'claude',
    liveStreamUsage: null,
    turnStartMs: 0,
    turnMeta: null,
    sessionTokens: { input: 0, output: 0 },
    lastUserBubble: null,
    lastInitInfoLine: '',
  };
  const host = {
    debug(...args) { debugCalls.push(args); },
    warn(...args) { calls.push(['warn', ...args]); },
    // 文案现在全走 t()，所以夹具注入真实目录：断言仍然看中文，和页面一致。
    translate: (key, params) => (key in ZH ? zhT(key, params) : `${key}:${JSON.stringify(params || {})}`),
    getSessionName: () => 'session-1',
    refreshNotifyPreference() { calls.push('notify-pref'); },
    updateTabIdentity() {},
    updateCwdDisplay(value) { calls.push(['cwd', value]); },
    applyCliUi(value) { state.currentCli = value; calls.push(['cli', value]); },
    addSystemMsg(value) { calls.push(['system', value]); },
    addUserMessage(text, clientMsgId) {
      calls.push(['user', text, clientMsgId]);
      const node = new FakeElement('div');
      node.dataset.clientMsgId = clientMsgId;
      clientMessages.set(clientMsgId, node);
      return node;
    },
    addAgentNotes(value) { calls.push(['notes', value.length]); },
    updateEffortBtn() {},
    updateProviderBtn() { calls.push(['provider', state.sessionProvider, state.activeProviderId]); },
    updateModelBtn() {},
    transportSend(value) { calls.push(['send', value]); return true; },
    startTitleAnimation() { calls.push('title-start'); },
    stopTitleAnimation() { calls.push('title-stop'); },
    updateUI() { calls.push('ui'); },
    loadSessionModel() {},
    applyCliSwitchState() {},
    cliMeta: { claude: { label: 'Claude' }, codex: { label: 'Codex' } },
    updateContextBar() { calls.push('context'); },
    resetHistoryPagination() {},
    applyHistoryPlan() {},
    removeHistoryMessageById() {},
    showNotifyToast(...args) { calls.push(['toast', ...args]); },
    speakNotify(...args) { calls.push(['speak', ...args]); },
    maybeScrollToBottom() {},
    renderCurrentText() { calls.push(['render', state.currentTextContent]); },
    renderSessionQueue(items, metadata) {
      calls.push(['queue', items.map(item => item.text), metadata]);
    },
    renderPendingUserInput(message) {
      calls.push(['pending-input', message]);
      return true;
    },
    consumeUserInputRequestId(requestId) { calls.push(['consume-input', requestId]); },
    getUserInputRequestId: () => pendingInputId,
    rearmUnread() {},
    ...hostOverrides,
  };
  const controller = eventApi.createEventController({ state, host, liveUi, historyStore, historyView });
  return {
    controller, state, calls, debugCalls, progressCalls, tools, bubble, content, liveUi, messages,
    setPendingInputId(value) { pendingInputId = value; },
  };
}

test('event module exports a frozen narrow API and codex reconnect classifier', () => {
  assert.equal(Object.isFrozen(eventApi), true);
  assert.equal(eventApi.isRecoverableCodexReconnectErrorText(
    'Codex 出错：Reconnecting... 1/5 (stream disconnected before completion)',
  ), true);
  assert.equal(eventApi.isRecoverableCodexReconnectErrorText('permission denied'), false);
});

test('unattended_state is forwarded to the host, including the null reset', () => {
  const seen = [];
  const fixture = controllerFixture({
    applyUnattendedState(value) { seen.push(value); },
  });
  const state = { status: 'active', goal: 'ship it', criteria: [], maxDurationMinutes: 120, rounds: 0 };
  const generation = fixture.controller.beginGeneration();
  fixture.controller.handleEvent({ type: 'unattended_state', unattended: state }, generation);
  fixture.controller.handleEvent({ type: 'unattended_state', unattended: null }, generation);
  // 缺字段也按 null 归一：旧服务端可能只发 type，面板要回到「未启用」而不是沿用旧状态。
  fixture.controller.handleEvent({ type: 'unattended_state' }, generation);
  assert.deepEqual(seen, [state, null, null]);
});

test('unattended_trace broadcasts forward the persisted entry for dedupe', () => {
  const seen = [];
  const fixture = controllerFixture({
    applyUnattendedTrace(trace) { seen.push(trace); },
  });
  const generation = fixture.controller.beginGeneration();
  const entry = {
    id: 'trace-1', role: 'system', kind: 'unattended_trace',
    content: '[无人值守 Unattended] 判定：继续 · 需要构建', ts: 1234, taskId: 't1',
  };
  fixture.controller.handleEvent({
    type: 'unattended_trace', kind: 'unattended_trace', message: entry.content, entry,
  }, generation);
  // 缺 entry 的旧服务端只发文本：按整帧退化成一条轨迹，行仍要出现。
  fixture.controller.handleEvent({ type: 'unattended_trace', message: '判定：完成' }, generation);
  assert.deepEqual(seen, [entry, '判定：完成']);
});

test('unattended_state carries an optional trace before the state itself', () => {
  const order = [];
  const fixture = controllerFixture({
    applyUnattendedState(value) { order.push(['state', value.status]); },
    applyUnattendedTrace(trace) { order.push(['trace', trace.id]); },
  });
  const generation = fixture.controller.beginGeneration();
  fixture.controller.handleEvent({
    type: 'unattended_state',
    unattended: { status: 'achieved' },
    trace: { id: 'trace-2', content: '[无人值守 Unattended] 目标达成' },
  }, generation);
  assert.deepEqual(order, [['trace', 'trace-2'], ['state', 'achieved']]);
});

test('chat_msg_meta of an unattended_trace commits without a speaking role', () => {
  const fixture = controllerFixture();
  const generation = fixture.controller.beginGeneration();
  const entry = {
    id: 'trace-3', kind: 'unattended_trace',
    content: '[无人值守 Unattended] 判定：完成', ts: 2345,
  };
  fixture.controller.handleEvent({ type: 'chat_msg_meta', message: entry }, generation);
  assert.deepEqual(
    fixture.calls.filter(call => Array.isArray(call) && call[0] === 'commit').at(-1),
    ['commit', entry],
  );
  // 没有 message 的旧 meta 帧仍然走 tagLatestMessage 路径（不发明一条提交）。
  fixture.controller.handleEvent({
    type: 'chat_msg_meta', id: 'msg-9', role: 'assistant',
  }, generation);
  assert.deepEqual(
    fixture.calls.filter(call => Array.isArray(call) && call[0] === 'tag').at(-1),
    ['tag', 'assistant', 'msg-9'],
  );
});

test('progress heartbeat formatter exposes only safe bounded status fields', () => {
  // 时长由 shared/format.js 的 formatDuration 出：150.9 秒进到「分」那一档时秒数按
  // 四舍五入（2m 31s），而不是先把总秒数截断再取模（2m 30s）。
  assert.equal(eventApi.formatProgressHeartbeat({
heartbeatPhase: 'tool', elapsedMs: 150_900, toolKind: 'subagent',
    prompt: 'secret prompt', output: 'secret output', token: 'sk-secret',
  }, zhT), '正在调用工具 · 2m 31s · 子 Agent');
  // 负数不是一个「零秒」的读数，是垃圾值 —— 那一格直接不画，不编一个 0s 出来。
  assert.equal(eventApi.formatProgressHeartbeat({ heartbeatPhase: 'unknown', elapsedMs: -1 }, zhT), '仍在执行');
});

test('memory admission progress shows the user message immediately and updates one loading bubble', () => {
  const fixture = controllerFixture();
  const generation = fixture.controller.beginGeneration();
  const waiting = {
    type: 'message_admission_progress',
    state: 'waiting',
    stage: 'memory_distill',
    message: '继续处理 502',
    clientMsgId: 'client-memory-1',
  };
  fixture.controller.handleEvent(waiting, generation);
  fixture.controller.handleEvent(waiting, generation);
  assert.deepEqual(
    fixture.calls.filter(call => Array.isArray(call) && call[0] === 'user'),
    [['user', '继续处理 502', 'client-memory-1']],
    'replayed progress never duplicates the optimistic-looking server-confirmed bubble',
  );
  assert.equal(
    fixture.liveUi.getThinkingElement().querySelector('.thinking-label').textContent,
    '已收到消息 · 正在整理会话记忆，完成后自动继续',
  );

  fixture.controller.handleEvent({ ...waiting, state: 'ready' }, generation);
  assert.equal(
    fixture.liveUi.getThinkingElement().querySelector('.thinking-label').textContent,
    '记忆整理完成 · 正在提交消息',
  );
  fixture.controller.handleEvent({
    type: 'session_queue', event: 'queued', queued: false,
    message: waiting.message, clientMsgId: waiting.clientMsgId, items: [],
  }, generation);
  assert.equal(fixture.calls.filter(call => Array.isArray(call) && call[0] === 'user').length, 1,
    'formal scheduler admission reuses the progress bubble');
  assert.equal(
    fixture.liveUi.getThinkingElement().querySelector('.thinking-label').textContent,
    '消息已提交 · 正在启动',
  );
  fixture.controller.handleEvent({ type: 'stream_start' }, generation);
  assert.equal(
    fixture.liveUi.getThinkingElement().querySelector('.thinking-label').textContent,
    '正在处理…',
  );
});

test('a difficulty-routing wait and a memory wait share one bubble', () => {
  const fixture = controllerFixture();
  const generation = fixture.controller.beginGeneration();
  // Auto Provider difficulty routing rides the admission window *before* the
  // memory distill, so a routed pool emits this stage first and the memory stage
  // second — two frames, one message, the same clientMsgId. The client keys the
  // bubble on clientMsgId alone, so the second frame must reuse the first's.
  const base = { type: 'message_admission_progress', state: 'waiting', message: '重构 provider 层', clientMsgId: 'client-routing-1' };
  fixture.controller.handleEvent({
    ...base, stage: 'auto_provider_routing', reason: 'auto_provider_routing_pending',
  }, generation);
  fixture.controller.handleEvent({
    ...base, stage: 'memory_distill', reason: 'memory_distill_pending',
  }, generation);
  assert.deepEqual(
    fixture.calls.filter(call => Array.isArray(call) && call[0] === 'user'),
    [['user', '重构 provider 层', 'client-routing-1']],
    'two admission stages for one message never draw two bubbles',
  );
  assert.ok(fixture.liveUi.getThinkingElement(),
    'the loader survives the second stage instead of being torn down');
});

test('memory failure stays visible while queued admission retires its transient loader', () => {
  const fixture = controllerFixture();
  const generation = fixture.controller.beginGeneration();
  const base = {
    type: 'message_admission_progress', stage: 'memory_distill',
    message: '下一条消息', clientMsgId: 'client-memory-2',
  };
  fixture.controller.handleEvent({ ...base, state: 'waiting' }, generation);
  fixture.controller.handleEvent({
    ...base, state: 'skipped', reason: 'memory_distill_failed', rootCause: 'HTTP 502 Bad Gateway',
  }, generation);
  assert.equal(
    fixture.liveUi.getThinkingElement().querySelector('.thinking-label').textContent,
    '记忆整理失败（根因：HTTP 502 Bad Gateway）· 已跳过并继续提交消息',
  );
  assert.ok(fixture.calls.some(call => Array.isArray(call)
    && call[0] === 'toast' && call[1].includes('HTTP 502 Bad Gateway')));
  assert.ok(fixture.calls.some(call => Array.isArray(call)
    && call[0] === 'system' && call[1].includes('HTTP 502 Bad Gateway')));

  fixture.controller.handleEvent({
    type: 'session_queue', event: 'queued', queued: true,
    message: base.message, clientMsgId: base.clientMsgId,
    queuePosition: 2, items: [{ text: base.message }],
  }, generation);
  assert.equal(fixture.liveUi.getThinkingElement(), null,
    'the queue strip becomes authoritative once admission enters FIFO');
});

test('terminal admission failure removes loading and presents a retryable error', () => {
  const fixture = controllerFixture();
  const generation = fixture.controller.beginGeneration();
  fixture.controller.handleEvent({
    type: 'message_admission_progress', state: 'waiting', stage: 'memory_distill',
    message: '会失败的消息', clientMsgId: 'client-memory-3',
  }, generation);
  fixture.controller.handleEvent({
    type: 'message_admission_progress', state: 'failed', reason: 'message_delivery_failed',
    message: '会失败的消息', clientMsgId: 'client-memory-3', rootCause: 'scheduler unavailable',
  }, generation);
  assert.equal(fixture.liveUi.getThinkingElement(), null);
  assert.ok(fixture.calls.some(call => Array.isArray(call)
    && call[0] === 'system' && call[1].includes('scheduler unavailable')));
  assert.ok(fixture.calls.some(call => Array.isArray(call)
    && call[0] === 'toast' && call[2] === 'error'));
});

test('task-aware completion voice keeps the localized outcome copy', () => {
  assert.equal(eventApi.taskAwareCompletionVoice({
    taskShortCode: '7K2M', taskGoal: 'Fix quota display',
    voiceMessage: '任务 7K2M，Fix quota display，本轮执行成功',
  }, 'Execution succeeded'), '7K2M，Fix quota display，Execution succeeded');
  assert.equal(
    eventApi.taskAwareCompletionVoice({ voiceMessage: '旧服务端专用文案' }, '本轮执行成功'),
    '旧服务端专用文案',
  );
  assert.equal(eventApi.taskAwareCompletionVoice({}, '本轮执行成功'), '本轮执行成功');
});

test('turn and monitor progress update stable rows and terminal events close the turn row', () => {
  const fixture = controllerFixture();
  const generation = fixture.controller.beginGeneration();
  fixture.controller.handleEvent({
    type: 'progress_heartbeat', turnId: 'turn-1', heartbeatPhase: 'tool', elapsedMs: 31_000, toolKind: 'process',
  }, generation);
  fixture.controller.handleEvent({
    type: 'progress_heartbeat', turnId: 'turn-1', heartbeatPhase: 'thinking', elapsedMs: 61_000,
  }, generation);
  fixture.controller.handleEvent({
    type: 'monitor_progress', task_id: 'task-1', description: '后台测试仍在执行', background: true,
  }, generation);
  fixture.controller.handleEvent({ type: 'result' }, generation);
  assert.deepEqual(fixture.progressCalls.map(call => call.slice(0, 3)), [
    ['progress', '正在调用工具 · 31s · 命令执行', 'turn:turn-1'],
    ['progress', '正在处理 · 1m 1s', 'turn:turn-1'],
    ['progress', '后台测试仍在执行', 'task-1'],
    ['done', '本轮已完成', 'turn:turn-1'],
  ]);
});

// 服务端在实时 result 帧里带同一个 modelAttribution（和落库那条逐字一致），
// 所以「正在流式的气泡」当场就有归属行，不必等刷新。
test('the result frame paints the model attribution onto the finished bubble', () => {
  const fixture = controllerFixture();
  const generation = fixture.controller.beginGeneration();
  fixture.state.currentMsgEl = fixture.bubble;
  fixture.state.isStreaming = true;
  fixture.controller.handleEvent({
    type: 'result',
    usage: { input_tokens: 10, output_tokens: 2 },
    durationMs: 1200,
    modelAttribution: { cli: 'claude', providerId: 'zhipu', providerName: 'Zhipu', model: 'glm-4.6' },
  }, generation);
  const lines = fixture.content.querySelectorAll('.msg-model-attribution');
  assert.equal(lines.length, 1);
  assert.equal(lines[0].textContent, '由 Claude · Zhipu · glm-4.6 产出');
  // 贴在时间行最右端（不额外占一行）：页脚里那一行本来就写着这轮跑了多久。
  const timing = fixture.content.querySelectorAll('.msg-timing')[0];
  assert.ok(timing, 'result 带来 durationMs 时会补上时间行');
  assert.equal(timing.children[timing.children.length - 1], lines[0], '归属挂在时间行末尾');
  assert.notEqual(fixture.content.children[fixture.content.children.length - 1], lines[0],
    '不该是 .msg-content 的又一行');

  // 老服务端 / 无可说的归属：同一个 result 帧不带这个字段，就什么都不画。
  const bare = controllerFixture();
  bare.state.currentMsgEl = bare.bubble;
  bare.controller.handleEvent({
    type: 'result', usage: { input_tokens: 1 },
  }, bare.controller.beginGeneration());
  assert.equal(bare.content.querySelectorAll('.msg-model-attribution').length, 0);
});

test('completion notification speaks the authoritative task short label', () => {
  const fixture = controllerFixture();
  const generation = fixture.controller.beginGeneration();
  fixture.controller.handleEvent({
    type: 'notify', state: 'succeeded', classifyState: 'D',
    message: '执行成功：修复配额显示',
    taskShortCode: '7K2M', taskGoal: '修复配额显示',
    voiceMessage: '任务 7K2M，修复配额显示，本轮执行成功',
  }, generation);
  assert.deepEqual(fixture.calls.at(-1), [
    'speak', '7K2M，修复配额显示，voiceExecutionSucceeded', 'succeeded',
  ]);

  fixture.controller.handleEvent({
    type: 'notify', state: 'succeeded', classifyState: 'D', message: '执行成功',
  }, generation);
  assert.deepEqual(fixture.calls.at(-1), ['speak', 'voiceExecutionSucceeded', 'succeeded']);
});

test('interrupted monitor_done (incl. post-restart journal replay) renders stale, not done', () => {
  const fixture = controllerFixture();
  const generation = fixture.controller.beginGeneration();
  fixture.controller.handleEvent({
    type: 'monitor_done', task_id: 'task-r', status: 'interrupted',
    summary: '重启前运行中 · 已随服务重启中断：子任务 B', background: true, replayed: true,
  }, generation);
  fixture.controller.handleEvent({
    type: 'monitor_done', task_id: 'task-f', status: 'failed', summary: 'x', background: true,
  }, generation);
  fixture.controller.handleEvent({
    type: 'monitor_done', task_id: 'task-ok', status: 'completed', summary: 'y', background: true,
  }, generation);
  assert.deepEqual(fixture.progressCalls.map(call => call.slice(0, 3)), [
    ['stale', '重启前运行中 · 已随服务重启中断：子任务 B', 'task-r'],
    ['fail', 'x', 'task-f'],
    ['done', 'y', 'task-ok'],
  ]);
});

test('后台任务生命周期完整传递父任务、运行和类型信息', () => {
  const fixture = controllerFixture();
  const generation = fixture.controller.beginGeneration();
  for (const type of ['monitor_started', 'monitor_progress', 'monitor_done']) {
    const event = { type, task_id: 'child', parent_task_id: 'parent', run_id: '002', subagent_type: 'Explore' };
    fixture.controller.handleEvent(event, generation);
    assert.deepEqual(fixture.progressCalls.at(-1)[3], event);
  }
});

test('connection generation rejects stale late events before any host mutation', () => {
  const fixture = controllerFixture();
  assert.equal(fixture.controller.handleEvent({ type: 'system', message: 'missing-generation' }), false);
  assert.equal(fixture.calls.length, 0);
  assert.equal(fixture.debugCalls.length, 0);
  const old = fixture.controller.beginGeneration();
  fixture.controller.invalidateGeneration();
  assert.equal(fixture.controller.handleEvent({ type: 'system', message: 'stale' }, old), false);
  assert.equal(fixture.calls.length, 0);
  const current = fixture.controller.beginGeneration();
  assert.equal(fixture.controller.handleEvent({ type: 'system', message: 'fresh' }, current), true);
  assert.deepEqual(fixture.calls, [['system', 'fresh']]);
});

test('legacy server keeps accepting unlabelled provider frames until route protocol v1 is advertised', () => {
  const fixture = controllerFixture();
  fixture.state.currentCli = 'codex';
  const generation = fixture.controller.beginGeneration();
  fixture.controller.handleEvent({
    type: 'system', subtype: 'init', session_id: 'legacy', is_streaming: false,
  }, generation);
  assert.equal(fixture.controller.handleEvent({
    type: 'part_delta', delta: { type: 'text', text: 'legacy' },
  }, generation), true);
  assert.equal(fixture.state.currentTextContent, 'legacy');
});

test('route protocol v1 drops unlabelled attempt frames before debug, DOM, or state mutation', () => {
  const fixture = controllerFixture();
  fixture.state.currentCli = 'codex';
  const generation = fixture.controller.beginGeneration();
  fixture.controller.handleEvent({
    type: 'system', subtype: 'init', session_id: 'strict', is_streaming: false,
    providerRouteProtocolVersion: 1,
  }, generation);
  const debugBefore = fixture.debugCalls.length;
  const callsBefore = fixture.calls.length;
  assert.equal(fixture.controller.handleEvent({
    type: 'part_delta', delta: { type: 'text', text: 'must-not-render' },
  }, generation), false);
  assert.equal(fixture.debugCalls.length, debugBefore);
  assert.equal(fixture.calls.length, callsBefore);
  assert.equal(fixture.state.currentTextContent, '');
  assert.equal(fixture.state.currentMsgEl, null);
});

test('route protocol v1 isolates scoped attempts while preserving host-owned terminal frames', () => {
  const fixture = controllerFixture();
  const generation = fixture.controller.beginGeneration();
  fixture.controller.handleEvent({
    type: 'system', subtype: 'init', session_id: 'strict', is_streaming: false,
    providerRouteProtocolVersion: 1,
  }, generation);
  const debugBefore = fixture.debugCalls.length;
  for (const type of ['part_delta', 'stream_event', 'provider_transport_metrics']) {
    assert.equal(fixture.controller.handleEvent({ type, providerRouteScope: 'host' }, generation), false,
      `${type} has no legitimate host-owned form`);
  }
  for (const type of [
    'assistant', 'user', 'result', 'api_error_policy', 'provider_token_stats', 'rate_limit_event',
  ]) {
    assert.equal(fixture.controller.handleEvent({
      type, providerRouteScope: 'host',
    }, generation), true,
      `${type} may be produced by the host outside a provider attempt`);
    assert.equal(fixture.controller.handleEvent({
      type, providerRouteScope: 'attempt',
    }, generation), false, `${type} with attempt scope requires an exact tuple`);
  }
  assert.equal(fixture.controller.handleEvent({
    type: 'error', providerRouteScope: 'attempt', error: 'must-not-render',
  }, generation), false, 'attempt error');
  assert.equal(fixture.debugCalls.length, debugBefore + 6);
  assert.equal(fixture.controller.handleEvent({
    type: 'error', providerRouteScope: 'host', error: 'host failure',
  }, generation), true, 'host-scoped errors are not provider attempt frames');
  assert.equal(fixture.debugCalls.length, debugBefore + 7);
});

test('upstream metrics reach the meter only for the current provider attempt', () => {
  const seen = [];
  const fixture = controllerFixture({ tokenRate: { noteTransportMetrics: metric => seen.push(metric) } });
  const generation = fixture.controller.beginGeneration();
  fixture.controller.handleEvent({ type: 'system', subtype: 'init', session_id: 'strict', is_streaming: false,
    providerRouteProtocolVersion: 1 }, generation);
  const identity = { providerRouteScope: 'attempt', runtimeEpoch: 'epoch-1', turnId: 'turn-1', decisionId: 'decision-1',
    routeAttemptId: 'attempt-1', routeGeneration: 1, attemptNo: 1, providerId: 'provider-a', providerRevision: 'revision-a' };
  fixture.controller.handleEvent({ type: 'provider_route_event', version: 1, routePhase: 'selected', ...identity }, generation);
  const metric = { type: 'provider_transport_metrics', ...identity, requestId: 'r', attempt: 1, bytes: 1024, elapsedMs: 2000, headersMs: 500 };
  assert.equal(fixture.controller.handleEvent(metric, generation), true);
  assert.equal(fixture.controller.handleEvent({ ...metric, routeAttemptId: 'old' }, generation), false);
  assert.deepEqual(seen, [metric]);
});

test('route protocol v1 enforces an epoch-scoped monotonic route-generation high-water mark', () => {
  const fixture = controllerFixture();
  fixture.state.currentCli = 'codex';
  const generation = fixture.controller.beginGeneration();
  fixture.controller.handleEvent({
    type: 'system', subtype: 'init', session_id: 'strict', is_streaming: false,
    providerRouteProtocolVersion: 1,
  }, generation);
  const route = (routeGeneration, routeAttemptId, providerId = 'provider-a') => ({
    type: 'provider_route_event', version: 1, routePhase: 'selected',
    providerRouteScope: 'attempt',
    runtimeEpoch: 'epoch-1', turnId: 'turn-1', decisionId: 'decision-1', routeAttemptId,
    routeGeneration, attemptNo: routeGeneration, providerId,
    providerRevision: `revision-${providerId}`,
  });
  const frame = (text, routeGeneration, routeAttemptId, providerId = 'provider-a') => ({
    type: 'part_delta', delta: { type: 'text', text },
    providerRouteScope: 'attempt',
    runtimeEpoch: 'epoch-1', turnId: 'turn-1', decisionId: 'decision-1', routeAttemptId,
    routeGeneration, attemptNo: routeGeneration, providerId,
    providerRevision: `revision-${providerId}`,
  });

  assert.equal(fixture.controller.handleEvent(route(2, 'attempt-2'), generation), true);
  assert.equal(fixture.controller.handleEvent(frame('accepted-2', 2, 'attempt-2'), generation), true);
  const debugBeforeRejected = fixture.debugCalls.length;
  assert.equal(fixture.controller.handleEvent(frame('stale-1', 1, 'attempt-1'), generation), false);
  assert.equal(fixture.controller.handleEvent(frame('wrong-tuple', 2, 'attempt-x'), generation), false);
  assert.equal(fixture.controller.handleEvent({
    ...frame('wrong-epoch', 2, 'attempt-2'), runtimeEpoch: 'epoch-old',
  }, generation), false);
  assert.equal(fixture.debugCalls.length, debugBeforeRejected,
    'all rejected attempt frames are invisible to diagnostics');

  assert.equal(fixture.controller.handleEvent(route(1, 'attempt-1'), generation), false,
    'a stale route announcement cannot lower the high-water mark');
  assert.equal(fixture.controller.handleEvent({ ...route(3, 'attempt-3'), version: undefined }, generation), false,
    'strict mode rejects route events from an unspecified protocol version');
  assert.equal(fixture.controller.handleEvent(route(2, 'attempt-x'), generation), false,
    'the same generation cannot be rebound to a different tuple');
  assert.equal(fixture.controller.handleEvent(route(3, 'attempt-3', 'provider-b'), generation), true);
  assert.equal(fixture.controller.handleEvent(frame('late-2', 2, 'attempt-2'), generation), false);
  assert.equal(fixture.controller.handleEvent(frame('accepted-3', 3, 'attempt-3', 'provider-b'), generation), true);
  assert.equal(fixture.state.currentTextContent, 'accepted-2accepted-3');
});

test('route protocol v1 reconnect init restores the active attempt and terminal closes it', () => {
  const fixture = controllerFixture();
  fixture.state.currentCli = 'codex';
  const generation = fixture.controller.beginGeneration();
  const identity = {
    providerRouteScope: 'attempt', runtimeEpoch: 'epoch-r', turnId: 'turn-r',
    decisionId: 'decision-r', routeAttemptId: 'attempt-r', routeGeneration: 4,
    attemptNo: 2, providerId: 'provider-r', providerRevision: 'revision-r',
  };
  assert.equal(fixture.controller.handleEvent({
    type: 'system', subtype: 'init', session_id: 'strict', is_streaming: true,
    providerRouteProtocolVersion: 1, providerRoute: identity,
  }, generation), true);
  assert.equal(fixture.controller.handleEvent({
    type: 'part_delta', delta: { type: 'text', text: 'after-reconnect' }, ...identity,
  }, generation), true);
  assert.equal(fixture.controller.handleEvent({
    type: 'provider_route_event', version: 1, routePhase: 'succeeded', ...identity,
  }, generation), true);
  assert.equal(fixture.state.activeProviderRoute, null);
  assert.equal(fixture.controller.handleEvent({
    type: 'part_delta', delta: { type: 'text', text: 'late' }, ...identity,
  }, generation), false);
  assert.equal(fixture.controller.handleEvent({
    type: 'provider_route_event', version: 1, routePhase: 'selected', ...identity,
  }, generation), false, 'a terminal generation cannot be re-opened');
  assert.equal(fixture.state.currentTextContent, 'after-reconnect');
});

test('route protocol v1 renders attributed frames that arrive before the first route event', () => {
  const fixture = controllerFixture();
  fixture.state.currentCli = 'opencode';
  const generation = fixture.controller.beginGeneration();
  const identity = {
    providerRouteScope: 'attempt', runtimeEpoch: 'epoch-u', turnId: 'turn-u',
    decisionId: 'decision-u', routeAttemptId: 'attempt-u', routeGeneration: 1,
    attemptNo: 1, providerId: 'provider-u', providerRevision: 'revision-u',
  };
  // Reconnect while the turn streams but the server has no running attempt to
  // echo back: init advertises v1 with providerRoute null.
  assert.equal(fixture.controller.handleEvent({
    type: 'system', subtype: 'init', session_id: 'strict', is_streaming: true,
    providerRouteProtocolVersion: 1, providerRoute: null,
  }, generation), true);
  assert.equal(fixture.controller.handleEvent({
    type: 'assistant',
    message: { textSnapshot: true, content: [{ type: 'text', text: 'live-without-route' }] },
    ...identity,
  }, generation), true, 'a fully attributed frame must not be blacked out');
  assert.equal(fixture.state.currentTextContent, 'live-without-route');
  // The first route event installs the high-water mark; stale attempts are
  // still rejected from then on.
  assert.equal(fixture.controller.handleEvent({
    type: 'provider_route_event', version: 1, routePhase: 'selected', ...identity,
  }, generation), true);
  assert.equal(fixture.controller.handleEvent({
    type: 'assistant',
    message: { textSnapshot: true, content: [{ type: 'text', text: 'stale' }] },
    ...identity, routeGeneration: 9, attemptNo: 9,
  }, generation), false);
  assert.equal(fixture.state.currentTextContent, 'live-without-route');
});

test('fixed-provider system init updates the quota selection as well as the model label', () => {
  const fixture = controllerFixture();
  const generation = fixture.controller.beginGeneration();
  for (const providerId of ['account-a', 'account-b']) {
    fixture.controller.handleEvent({
      type: 'system', subtype: 'init', is_streaming: false, providerId,
    }, generation);
  }
  assert.deepEqual(fixture.calls.filter(call => Array.isArray(call) && call[0] === 'provider')
    .map(call => call[1]), ['account-a', 'account-b']);
});

test('Auto Provider init and route events update actual route without replacing the configured pool', () => {
  const fixture = controllerFixture();
  const generation = fixture.controller.beginGeneration();
  const selection = {
    version: 1, mode: 'auto', protocol: 'anthropic', maxAttempts: 2, sticky: true,
    allowCrossTrust: false,
    candidates: [
      { providerId: 'empty', model: 'm1', priority: 1, enabled: true },
      { providerId: 'backup', model: 'm2', priority: 2, enabled: true },
    ],
  };
  fixture.controller.handleEvent({
    type: 'system', subtype: 'init', session_id: 'auto', is_streaming: false,
    providerSelection: selection, providerId: 'empty', providerName: 'Empty',
    autoProvider: { model: 'm1' },
  }, generation);
  assert.deepEqual(fixture.state.sessionProviderSelection, selection);
  assert.equal(fixture.state.sessionProvider, '');
  assert.equal(fixture.state.activeProviderId, '', 'idle init does not claim a physical route');
  assert.equal(fixture.state.activeProviderName, '');
  assert.equal(fixture.controller.handleEvent({
    type: 'provider_auto_route', version: 1, mode: 'auto', routePhase: 'switched',
    providerId: 'backup', providerName: 'Backup', model: 'm2',
  }, generation), true);
  assert.equal(fixture.state.activeProviderId, '',
    'a policy reservation cannot claim that its physical attempt began');
  assert.equal(fixture.controller.handleEvent({
    type: 'provider_route_event', version: 1, routePhase: 'selected',
    providerId: 'backup', providerName: 'Backup', model: 'm2',
  }, generation), true);
  assert.equal(fixture.state.activeProviderId, 'backup');
  assert.equal(fixture.state.activeProviderName, 'Backup');
  assert.equal(fixture.state.activeProviderModel, 'm2');
  assert.deepEqual(fixture.state.sessionProviderSelection, selection);
});

test('Auto Provider stamps the live bubble with the resolved route attribution', () => {
  const fixture = controllerFixture();
  const generation = fixture.controller.beginGeneration();
  const attached = [];
  const realAttach = fixture.liveUi.attachModelAttribution;
  fixture.liveUi.attachModelAttribution = (target, attribution) => {
    attached.push(attribution);
    return realAttach(target, attribution);
  };
  fixture.controller.handleEvent({
    type: 'system', subtype: 'init', session_id: 'auto-live', is_streaming: true,
    providerSelection: { version: 1, mode: 'auto', protocol: 'anthropic', candidates: [] },
  }, generation);
  fixture.controller.handleEvent({
    type: 'provider_route_event', version: 1, routePhase: 'selected',
    providerId: 'backup', providerName: 'Backup', model: 'm2',
  }, generation);
  assert.equal(attached.length, 0, 'no bubble exists before the first stream frame');
  // The real createAssistantBubble(true) marks the content as streaming.
  fixture.content.classList.add('streaming-dot');
  fixture.controller.handleEvent({ type: 'stream_event', event: { type: 'message_start' } }, generation);
  assert.deepEqual(attached, [{ cli: 'claude', providerId: 'backup', providerName: 'Backup', model: 'm2' }],
    'the route that began before message_start is stamped when the bubble appears');
  assert.equal(fixture.bubble.querySelectorAll('.msg-model-attribution').length, 1);
  // While streaming it rides the bottom "live dot" row instead of taking a line of its own.
  const tail = fixture.bubble.querySelectorAll('.msg-stream-tail')[0];
  assert.ok(tail, 'the early attribution rides a stream tail');
  assert.equal(tail.querySelectorAll('.msg-stream-tail-dot').length, 1, 'the tail carries the live dot');
  assert.equal(tail.querySelectorAll('.msg-model-attribution').length, 1,
    'the early attribution sits next to the streaming dot');
  assert.equal(fixture.content.classList.contains('has-stream-tail'), true);
  assert.equal(fixture.bubble.querySelectorAll('.msg-model-attribution-row').length, 0,
    'no standalone attribution row while streaming');
  // Failover mid-turn: the stamp is rewritten in place, never a second line.
  fixture.controller.handleEvent({
    type: 'provider_route_event', version: 1, routePhase: 'selected',
    providerId: 'rescue', providerName: 'Rescue', model: 'm3',
  }, generation);
  assert.deepEqual(attached[1], { cli: 'claude', providerId: 'rescue', providerName: 'Rescue', model: 'm3' });
  assert.equal(fixture.bubble.querySelectorAll('.msg-model-attribution').length, 1,
    'a route change updates the existing attribution line in place');
});

test('a reconnected streaming tail gets its live dot and route attribution back', () => {
  const fixture = controllerFixture();
  const generation = fixture.controller.beginGeneration();
  fixture.controller.handleEvent({
    type: 'system', subtype: 'init', session_id: 'auto-reconnect', is_streaming: true,
    providerSelection: { version: 1, mode: 'auto', protocol: 'anthropic', candidates: [] },
  }, generation);
  fixture.controller.handleEvent({
    type: 'provider_route_event', version: 1, routePhase: 'selected',
    providerId: 'backup', providerName: 'Backup', model: 'm2',
  }, generation);
  // History replay draws the in-progress answer in its final shape: no dot, no attribution.
  assert.equal(fixture.content.classList.contains('streaming-dot'), false);
  fixture.controller.adoptStreamingBubble(fixture.bubble);
  assert.equal(fixture.content.classList.contains('streaming-dot'), true, 'the live dot is back');
  const tail = fixture.bubble.querySelectorAll('.msg-stream-tail')[0];
  assert.ok(tail, 'attribution rides the dot row');
  assert.equal(tail.querySelectorAll('.msg-model-attribution').length, 1);
});

test('a result without its own attribution moves the live one onto the timing row', () => {
  const fixture = controllerFixture();
  const generation = fixture.controller.beginGeneration();
  fixture.controller.handleEvent({
    type: 'system', subtype: 'init', session_id: 'auto-noattr', is_streaming: true,
    providerSelection: { version: 1, mode: 'auto', protocol: 'anthropic', candidates: [] },
  }, generation);
  fixture.controller.handleEvent({
    type: 'provider_route_event', version: 1, routePhase: 'selected',
    providerId: 'backup', providerName: 'Backup', model: 'm2',
  }, generation);
  fixture.content.classList.add('streaming-dot');
  fixture.controller.handleEvent({ type: 'stream_event', event: { type: 'message_start' } }, generation);
  assert.equal(fixture.bubble.querySelectorAll('.msg-stream-tail').length, 1);
  fixture.controller.handleEvent({ type: 'result', durationMs: 1200 }, generation);
  assert.equal(fixture.bubble.querySelectorAll('.msg-stream-tail').length, 0, 'the dot row is gone');
  const timing = fixture.bubble.querySelectorAll('.msg-timing')[0];
  assert.ok(timing);
  assert.equal(timing.querySelectorAll('.msg-model-attribution').length, 1,
    'attribution lands on the right end of the timing row');
  assert.equal(fixture.bubble.querySelectorAll('.msg-model-attribution').length, 1);
});

test('the bottom status row shows the latest tool call, and background tasks take priority', () => {
  const fixture = controllerFixture();
  const generation = fixture.controller.beginGeneration();
  fixture.content.classList.add('streaming-dot');
  fixture.controller.handleEvent({ type: 'stream_event', event: { type: 'message_start' } }, generation);
  const tail = fixture.bubble.querySelectorAll('.msg-stream-tail')[0];
  assert.ok(tail, 'every streaming bubble gets the status row, attribution or not');
  const status = tail.querySelectorAll('.msg-stream-tail-status')[0];
  assert.equal(status.textContent, '');
  fixture.controller.handleEvent({ type: 'stream_event', event: {
    type: 'content_block_start', index: 1, content_block: { type: 'tool_use', name: 'Bash', id: 'tu1' },
  } }, generation);
  assert.equal(status.textContent, 'Bash', 'a tool shows up the moment it starts');
  fixture.controller.handleEvent({ type: 'stream_event', event: {
    type: 'content_block_delta', index: 1, delta: { type: 'input_json_delta', partial_json: '{"command":"npm  test"}' },
  } }, generation);
  assert.equal(status.textContent, 'Bash · npm test', 'then its summary, same fields as the tool card');
  assert.equal(fixture.liveUi.setStreamStatus(fixture.bubble, 'bg', '后台任务执行中 · 构建', '构建'), true);
  assert.equal(status.textContent, '后台任务执行中 · 构建', 'background tasks win over the tool line');
  assert.equal(status.dataset.source, 'bg');
  fixture.liveUi.setStreamStatus(fixture.bubble, 'bg', '');
  assert.equal(status.textContent, 'Bash · npm test', 'back to the latest tool once background work ends');
  fixture.controller.handleEvent({ type: 'result', durationMs: 900 }, generation);
  assert.equal(fixture.bubble.querySelectorAll('.msg-stream-tail').length, 0, 'the row belongs to streaming only');
  assert.equal(fixture.liveUi.setStreamStatus(fixture.bubble, 'bg', 'late'), false,
    'a finished bubble refuses status writes so the background strip falls back');
});

test('a finished bubble hosts the background status row while a task is still running', () => {
  const fixture = controllerFixture();
  const generation = fixture.controller.beginGeneration();
  fixture.content.classList.add('streaming-dot');
  fixture.controller.handleEvent({ type: 'stream_event', event: { type: 'message_start' } }, generation);
  fixture.controller.handleEvent({ type: 'result', durationMs: 900 }, generation);
  assert.equal(fixture.bubble.querySelectorAll('.msg-stream-tail').length, 0, 'turn over: row removed');
  // A task outlives its turn: the row comes back on the finished bubble, dot included.
  assert.equal(fixture.liveUi.setStreamStatus(fixture.bubble, 'bg', '后台任务执行中 · 构建', '构建', { allowFinished: true }), true);
  const tail = fixture.bubble.querySelectorAll('.msg-stream-tail')[0];
  assert.ok(tail, 'finished bubble keeps the row while the task runs');
  assert.equal(tail.querySelectorAll('.msg-stream-tail-dot').length, 1, 'the row still owns a live dot');
  assert.equal(tail.querySelectorAll('.msg-stream-tail-status')[0].textContent, '后台任务执行中 · 构建');
  assert.equal(fixture.content.classList.contains('has-bg-task'), true);
  // Task finished: the borrowed row goes away instead of lingering empty.
  fixture.liveUi.setStreamStatus(fixture.bubble, 'bg', '', '', { allowFinished: true });
  assert.equal(fixture.bubble.querySelectorAll('.msg-stream-tail').length, 0);
  assert.equal(fixture.content.classList.contains('has-bg-task'), false);
});

test('fixed-provider sessions do not stamp an early route attribution', () => {
  const fixture = controllerFixture();
  const generation = fixture.controller.beginGeneration();
  const attached = [];
  fixture.liveUi.attachModelAttribution = (target, attribution) => { attached.push(attribution); };
  fixture.controller.handleEvent({
    type: 'system', subtype: 'init', session_id: 'manual-live', is_streaming: true,
    providerId: 'account-a', providerName: 'Account A',
  }, generation);
  fixture.controller.handleEvent({ type: 'stream_event', event: { type: 'message_start' } }, generation);
  assert.deepEqual(attached, [], 'manual mode knows its lane from the header; only the result attribution applies');
});

test('Auto Provider keeps the internal default-model sentinel out of the visible route model', () => {
  const fixture = controllerFixture();
  const generation = fixture.controller.beginGeneration();
  const selection = {
    version: 1, mode: 'auto', protocol: 'anthropic', maxAttempts: 2, sticky: false,
    allowCrossTrust: true,
    candidates: [
      { providerId: 'quota-empty', model: 'claude-opus-4-8', priority: 1, enabled: true },
      { providerId: 'claude-official', model: null, priority: 2, enabled: true },
    ],
  };
  fixture.controller.handleEvent({
    type: 'system', subtype: 'init', session_id: 'auto-default', is_streaming: true,
    providerRouteProtocolVersion: 1, providerSelection: selection,
  }, generation);
  const official = {
    providerRouteScope: 'attempt', runtimeEpoch: 'epoch-default', turnId: 'turn-default',
    decisionId: 'decision-default', routeAttemptId: 'attempt-official', routeGeneration: 2,
    attemptNo: 2, providerId: 'claude-official', providerRevision: 'revision-official',
  };
  assert.equal(fixture.controller.handleEvent({
    type: 'provider_route_event', version: 1, routePhase: 'selected',
    providerName: 'Claude Official', model: '_default_', ...official,
  }, generation), true);
  assert.equal(fixture.state.activeProviderModel, '',
    'the physical audit sentinel must render as Provider default, never as a model name');
});

test('Auto Provider promotes only the current attempt assistant model over its route sentinel', () => {
  const fixture = controllerFixture();
  const generation = fixture.controller.beginGeneration();
  fixture.controller.handleEvent({
    type: 'system', subtype: 'init', session_id: 'auto-model', is_streaming: true,
    providerRouteProtocolVersion: 1,
    providerSelection: {
      version: 1, mode: 'auto', protocol: 'anthropic', maxAttempts: 2, sticky: false,
      allowCrossTrust: true, candidates: [],
    },
  }, generation);
  const route = (routeGeneration, routeAttemptId, attemptNo, providerId) => ({
    providerRouteScope: 'attempt', runtimeEpoch: 'epoch-model', turnId: 'turn-model',
    decisionId: 'decision-model', routeAttemptId, routeGeneration, attemptNo, providerId,
    providerRevision: `revision-${providerId}`,
  });
  const exhausted = route(1, 'attempt-exhausted', 1, 'quota-empty');
  const official = route(2, 'attempt-official', 2, 'claude-official');
  fixture.controller.handleEvent({
    type: 'provider_route_event', version: 1, routePhase: 'selected',
    providerName: 'Quota Empty', model: 'claude-opus-4-8', ...exhausted,
  }, generation);
  fixture.controller.handleEvent({
    type: 'provider_route_event', version: 1, routePhase: 'failed',
    providerName: 'Quota Empty', model: 'claude-opus-4-8', ...exhausted,
  }, generation);
  fixture.controller.handleEvent({
    type: 'provider_route_event', version: 1, routePhase: 'selected',
    providerName: 'Claude Official', model: '_default_', ...official,
  }, generation);

  assert.equal(fixture.controller.handleEvent({
    type: 'assistant', message: {
      model: 'stale-provider-model', content: [{ type: 'text', text: 'stale' }],
    }, ...exhausted,
  }, generation), false, 'the previous attempt assistant frame is rejected by the route gate');
  assert.equal(fixture.controller.handleEvent({
    type: 'assistant', message: {
      model: 'claude-opus-5', content: [{ type: 'text', text: 'current' }],
    }, ...official,
  }, generation), true);
  assert.equal(fixture.state.activeProviderModel, 'claude-opus-5');

  fixture.controller.handleEvent({
    type: 'provider_route_event', version: 1, routePhase: 'succeeded',
    providerName: 'Claude Official', model: '_default_', ...official,
  }, generation);
  assert.equal(fixture.state.activeProviderModel, 'claude-opus-5',
    'a later physical audit event cannot downgrade an attempt-resolved real model');
});

test('Auto init takes the model from the running route, never from the last turn', () => {
  // 切线后、本轮 result 落地前刷新：providerRoute 是本轮真跑的线路，autoProvider 还停在上一轮
  // 定稿的旧线路+旧模型。两者必须同源，`||` 短路会拼出混血归属（Claude 账号 + glm-5.4）；
  // 路由没带模型就少显示一段，不许借上一轮的来补。
  const scope = { providerRouteScope: 'attempt', runtimeEpoch: 'epoch-mix', turnId: 'turn-mix',
    decisionId: 'decision-mix', routeAttemptId: 'attempt-mix', routeGeneration: 2, attemptNo: 2,
    providerId: 'claude-relay', providerRevision: 'revision-relay' };
  for (const [providerRoute, expected] of [[{ ...scope, model: 'claude-opus-5[1m]' },
    'claude-opus-5[1m]'], [scope, ''], [null, 'glm-5.4']]) {
    const fixture = controllerFixture();
    fixture.controller.handleEvent({
      type: 'system', subtype: 'init', session_id: 'auto-mix', is_streaming: true,
      providerRouteProtocolVersion: 1, providerRoute, providerId: 'claude-relay',
      providerSelection: { version: 1, mode: 'auto', protocol: 'anthropic', candidates: [] },
      autoProvider: { providerId: 'zhipu', providerName: 'Zhipu GLM', model: 'glm-5.4' },
    }, fixture.controller.beginGeneration());
    assert.equal(fixture.state.activeProviderModel, expected);
  }
});

test('only server init synchronizes streaming state and pending cancel ownership', () => {
  const fixture = controllerFixture();
  const generation = fixture.controller.beginGeneration();
  fixture.controller.handleEvent({ type: 'system', subtype: 'init', session_id: 'cli-only' }, generation);
  assert.equal(fixture.state.sessionId, null);
  fixture.state.pendingCancel = true;
  fixture.controller.handleEvent({
    type: 'system', subtype: 'init', session_id: 'server', cli: 'claude', cwd: '/tmp/project',
    is_streaming: true, providerId: 'p1', providerName: 'Provider', providerTokenWindows: { today: 1 },
  }, generation);
  assert.equal(fixture.state.sessionId, 'server');
  assert.equal(fixture.state.pendingCancel, false);
  assert.deepEqual(fixture.calls.find(call => Array.isArray(call) && call[0] === 'send'), ['send', { type: 'cancel' }]);
  assert.equal(fixture.state.providerTokenWindows.today, 1);
});

test('user_input_resolved tears down the wait_user prompt in every window', () => {
  const fixture = controllerFixture();
  const generation = fixture.controller.beginGeneration();
  fixture.controller.handleEvent({
    type: 'user_input_required', requestId: 'usrq-1', question: '发布？', options: ['是', '否'],
  }, generation);
  assert.equal(fixture.state.pendingUserInputRequestId, 'usrq-1');

  // Another window consumed the prompt: the resolved broadcast must reach every
  // window and clear the card.
  fixture.controller.handleEvent({ type: 'user_input_resolved', requestId: 'usrq-1' }, generation);
  assert.deepEqual(fixture.calls.at(-1), ['consume-input', 'usrq-1']);
  // Idempotent: a late/duplicate resolved is still forwarded (the host's
  // consumeUserInputRequestId is itself idempotent, so this is a safe replay).
  fixture.controller.handleEvent({ type: 'user_input_resolved', requestId: 'usrq-1' }, generation);
  assert.equal(
    fixture.calls.filter(c => Array.isArray(c) && c[0] === 'consume-input').length,
    2,
  );
});

test('chat_msg_meta carrying answeredQuestionId tears down the wait_user card from the message itself', () => {
  const fixture = controllerFixture();
  const generation = fixture.controller.beginGeneration();
  fixture.controller.handleEvent({
    type: 'user_input_required', requestId: 'usrq-7', question: '部署？', options: ['是', '否'],
  }, generation);
  assert.equal(fixture.state.pendingUserInputRequestId, 'usrq-7');

  // The answering user message is broadcast with answeredQuestionId metadata.
  // A window that missed the fire-and-forget user_input_resolved event still
  // tears the card down when the committed answer message reaches it.
  fixture.controller.handleEvent({
    type: 'chat_msg_meta',
    id: 'msg-1', role: 'user', ts: 1234, clientMsgId: 'c1',
    message: {
      id: 'msg-1', role: 'user', content: '是', ts: 1234,
      clientMsgId: 'c1', answeredQuestionId: 'usrq-7',
    },
  }, generation);
  assert.deepEqual(
    fixture.calls.filter(call => Array.isArray(call) && call[0] === 'consume-input').at(-1),
    ['consume-input', 'usrq-7'],
  );
});

test('chat_msg_meta without answeredQuestionId leaves the wait_user card untouched', () => {
  const fixture = controllerFixture();
  const generation = fixture.controller.beginGeneration();
  fixture.controller.handleEvent({
    type: 'user_input_required', requestId: 'usrq-8', question: '继续？', options: ['ok'],
  }, generation);
  const before = fixture.calls
    .filter(call => Array.isArray(call) && call[0] === 'consume-input').length;
  fixture.controller.handleEvent({
    type: 'chat_msg_meta',
    id: 'msg-2', role: 'user', ts: 1234,
    message: { id: 'msg-2', role: 'user', content: '普通消息', ts: 1234 },
  }, generation);
  const after = fixture.calls
    .filter(call => Array.isArray(call) && call[0] === 'consume-input').length;
  assert.equal(after, before);
});

test('structured user-input and FIFO events expose correlation and honest frozen state', () => {
  const fixture = controllerFixture();
  const generation = fixture.controller.beginGeneration();
  fixture.controller.handleEvent({
    type: 'user_input_required',
    requestId: 'usrq-1',
    question: '<img src=x onerror=alert(1)> 是否继续？',
    options: ['继续', '取消'],
  }, generation);
  assert.equal(fixture.state.pendingUserInputRequestId, 'usrq-1');
  assert.deepEqual(fixture.calls.at(-1), [
    'pending-input',
    {
      type: 'user_input_required',
      requestId: 'usrq-1',
      question: '<img src=x onerror=alert(1)> 是否继续？',
      options: ['继续', '取消'],
    },
  ]);

  fixture.controller.handleEvent({
    type: 'session_queue',
    event: 'frozen',
    state: 'frozen',
    freezeReason: 'awaiting_user_input',
    items: [{ position: 1, text: '<img src=x onerror=alert(2)>' }],
  }, generation);
  fixture.controller.handleEvent({
    type: 'session_queue',
    event: 'queued',
    queuePosition: 2,
    state: 'running',
    items: [{ position: 1, text: '<b>literal staged body</b>' }],
  }, generation);
  fixture.controller.handleEvent({
    type: 'session_queue',
    event: 'queued',
    queued: false,
    entryId: 'immediate',
    queuePosition: 1,
    state: 'frozen',
    freezeReason: 'classify_error',
    items: [
      { entryId: 'older-staged', text: 'older staged' },
      { entryId: 'immediate', text: 'must never flash' },
    ],
  }, generation);
  fixture.controller.handleEvent({
    type: 'session_queue',
    event: 'snapshot',
    state: 'frozen',
    freezeReason: 'classify_error',
    items: [],
  }, generation);
  assert.deepEqual(
    fixture.calls.filter(call => Array.isArray(call) && call[0] === 'queue'),
    [
      ['queue', ['<img src=x onerror=alert(2)>'], {
        state: 'frozen', freezeReason: 'awaiting_user_input',
      }],
      ['queue', ['<b>literal staged body</b>'], {
        state: 'running', freezeReason: null,
      }],
      ['queue', ['older staged'], {
        state: 'frozen', freezeReason: 'classify_error',
      }],
      ['queue', [], {
        state: 'frozen', freezeReason: 'classify_error',
      }],
    ],
  );
  assert.ok(fixture.calls.some(call => Array.isArray(call)
    && call[0] === 'system' && call[1] === '队列已冻结：awaiting_user_input'));
  assert.ok(fixture.calls.some(call => Array.isArray(call)
    && call[0] === 'toast' && call[1] === '消息已排队（第 2 位）'));
  assert.equal(fixture.calls.filter(call => Array.isArray(call)
    && call[0] === 'toast' && call[1].startsWith('消息已')).length, 1);
  assert.equal(fixture.calls.some(call => Array.isArray(call)
    && call[0] === 'system' && call[1].startsWith('队列保持冻结')), false);
});

test('editing a staged message redraws the dock with the new body', () => {
  const fixture = controllerFixture();
  const generation = fixture.controller.beginGeneration();
  fixture.controller.handleEvent({
    type: 'session_queue',
    event: 'snapshot',
    state: 'running',
    items: [{ entryId: 'q-1', state: 'pending', position: 1, text: '旧正文' }],
  }, generation);
  fixture.controller.handleEvent({
    type: 'session_queue',
    event: 'queued_edited',
    state: 'running',
    entryId: 'q-1',
    items: [{ entryId: 'q-1', state: 'pending', position: 1, text: '新正文' }],
  }, generation);

  const renders = fixture.calls.filter(call => Array.isArray(call) && call[0] === 'queue');
  assert.deepEqual(renders.at(-1)[1], ['新正文'],
    'the broadcast carries the rewritten body and replaces the stale row');
});

test('structured answer card is above messages and never overlays the composer', () => {
  const html = fs.readFileSync(path.join(ROOT, 'public', 'chat.html'), 'utf8');
  const card = html.indexOf('id="pending-user-input-card"');
  const messages = html.indexOf('id="messages"');
  const composer = html.indexOf('id="input-bar"');
  assert.ok(card >= 0 && card < messages && messages < composer);
  assert.match(
    html,
    /#pending-user-input-card\s*\{[^}]*max-height:[^}]*overflow:\s*auto/s,
  );
  const styles = html.slice(
    html.indexOf('#pending-user-input-card'),
    html.indexOf('/* Fixed overlay'),
  );
  assert.doesNotMatch(styles, /position:\s*fixed/);
});

test('structured answer card submits selected and free-text values without HTML rendering', () => {
  const { document } = fakeDocument();
  const elements = {
    root: new FakeElement('section'),
    question: new FakeElement('div'),
    reason: new FakeElement('div'),
    options: new FakeElement('div'),
    textInput: new FakeElement('textarea'),
    submitButton: new FakeElement('button'),
  };
  const answers = [];
  const card = userInputCardApi.createController({
    document,
    elements,
    isConnected: () => true,
    submitAnswer: (answer, requestId) => {
      answers.push([answer, requestId]);
      return true;
    },
  });
  assert.equal(card.render({
    requestId: 'usrq-1',
    question: '<img src=x onerror=alert(1)>',
    reason: '<b>literal reason</b>',
    options: ['模型', '队列'],
    allowMultiple: true,
  }), true);
  assert.equal(elements.root.hidden, false);
  assert.equal(elements.question.textContent, '<img src=x onerror=alert(1)>');
  assert.equal(elements.reason.textContent, '<b>literal reason</b>');

  const checkboxes = elements.options.walk().filter(node => node.tagName === 'INPUT');
  checkboxes[1].checked = true;
  elements.textInput.value = '补充说明';
  elements.submitButton.click();
  assert.deepEqual(answers, [['队列, 补充说明', 'usrq-1']]);
  assert.equal(elements.root.hidden, true);
});

test('structured answer card option click submits the correlated request directly', () => {
  const { document } = fakeDocument();
  const elements = {
    root: new FakeElement('section'),
    question: new FakeElement('div'),
    reason: new FakeElement('div'),
    options: new FakeElement('div'),
    textInput: new FakeElement('textarea'),
    submitButton: new FakeElement('button'),
  };
  const answers = [];
  const card = userInputCardApi.createController({
    document,
    elements,
    isConnected: () => true,
    submitAnswer: (answer, requestId) => {
      answers.push([answer, requestId]);
      return true;
    },
  });
  card.render({
    requestId: 'usrq-option',
    question: '请选择环境',
    options: ['测试环境', '生产环境'],
  });
  elements.options.children[1].click();
  assert.deepEqual(answers, [['生产环境', 'usrq-option']]);
  assert.equal(elements.root.hidden, true);
});

test('Flutter keeps the pending answer card above the message lane, not in the bottom input bar', () => {
  const screen = fs.readFileSync(
    path.join(ROOT, 'app', 'lib', 'screens', 'chat_screen.dart'),
    'utf8',
  );
  const inputBar = fs.readFileSync(
    path.join(ROOT, 'app', 'lib', 'widgets', 'input_bar.dart'),
    'utf8',
  );
  // The expanded card guards on !collapsed (a collapsed turn renders the
  // floating-ball variant instead); either way it must precede the lane.
  const pending = screen.indexOf('if (provider.pendingUserInput != null &&');
  const messages = screen.indexOf('child: ChatMessageList(');
  assert.ok(pending >= 0 && pending < messages);
  assert.match(screen, /maxHeight:\s*(?:MediaQuery\.sizeOf\(context\)\.height|constraints\.maxHeight)\s*\*\s*0\.38/);
  assert.doesNotMatch(inputBar, /PendingUserInputPanel\s*\(/);
});

test('staged-message dock renders canonical text with textContent only', () => {
  const { document, ids } = fakeDocument();
  const dock = new FakeElement('details');
  const count = new FakeElement('strong');
  const hint = new FakeElement('span');
  const list = new FakeElement('div');
  ids.set('session-queue-dock', dock);
  ids.set('session-queue-count', count);
  ids.set('session-queue-hint', hint);
  ids.set('session-queue-list', list);
  global.MultiCCChatSessionQueue.render([
    { position: 1, text: '<img src=x onerror=alert(1)>\n真实正文' },
  ], { state: 'running' }, document);
  assert.equal(dock.hidden, false);
  assert.equal(count.textContent, '1');
  assert.equal(list.children[0].children[1].textContent,
    '<img src=x onerror=alert(1)>\n真实正文');
  assert.equal(list.children[0].children.length, 2);
});

test('staged-message dock exposes close icon and immediate insert only for pending entries', async () => {
  const { document, ids } = fakeDocument();
  const dock = new FakeElement('details');
  const count = new FakeElement('strong');
  const hint = new FakeElement('span');
  const list = new FakeElement('div');
  ids.set('session-queue-dock', dock);
  ids.set('session-queue-count', count);
  ids.set('session-queue-hint', hint);
  ids.set('session-queue-list', list);
  const cancelled = [];
  const inserted = [];
  global.MultiCCChatSessionQueue.render([
    { entryId: 'pending-1', position: 1, state: 'pending', text: '可以移除' },
    { entryId: 'leased-2', position: 2, state: 'leased', text: '已经领取' },
  ], {
    state: 'frozen',
    freezeReason: 'awaiting_user_input',
    async onCancel(entryId) { cancelled.push(entryId); },
    async onInsert(entryId) { inserted.push(entryId); },
  }, document);

  // ⏸ = canonical `waiting` glyph: awaiting_user_input is a pause, not a fault.
  assert.equal(hint.textContent, '⏸ 已暂停：awaiting_user_input');
  assert.equal(list.children[0].children.length, 3);
  assert.equal(list.children[1].children.length, 2);
  const actions = list.children[0].children[2];
  assert.equal(actions.children.length, 2);
  const insert = actions.children[0];
  const close = actions.children[1];
  assert.equal(insert.textContent, '立刻插入');
  assert.equal(close.textContent, '×');
  await insert._onClick[0]({ stopPropagation() {} });
  assert.deepEqual(inserted, ['pending-1']);
  assert.equal(insert.disabled, true);
  assert.equal(insert.textContent, '插入中…');
  await close._onClick[0]({ stopPropagation() {} });
  assert.deepEqual(cancelled, ['pending-1']);
  assert.equal(close.disabled, true);
  assert.equal(close.textContent, '…');
});

test('queue cancellation handler sends the confirmed entry-scoped action', async () => {
  const requests = [];
  const notices = [];
  const handler = global.MultiCCChatSessionQueue.createCancelHandler({
    fetch: async (url, options) => {
      requests.push({ url, options });
      return { ok: true, status: 200, json: async () => ({ ok: true }) };
    },
    withToken: url => `/tokenized${url}`,
    getSessionName: () => 'session/1',
    notify: (...args) => notices.push(args),
  });
  await handler('entry-1');
  assert.equal(requests[0].url, '/tokenized/api/sessions/session%2F1/queue/action');
  assert.deepEqual(JSON.parse(requests[0].options.body), {
    action: 'cancel_queued',
    entryId: 'entry-1',
    confirm: true,
    reason: 'removed from chat queue',
  });
  assert.deepEqual(notices, [['已移除暂存消息', 'completed']]);
});

test('queue immediate insert handler executes the selected entry now', async () => {
  const requests = [];
  const notices = [];
  const handler = global.MultiCCChatSessionQueue.createInsertHandler({
    fetch: async (url, options) => {
      requests.push({ url, options });
      return { ok: true, status: 200, json: async () => ({ ok: true, started: true }) };
    },
    withToken: url => `/tokenized${url}`,
    getSessionName: () => 'session/1',
    notify: (...args) => notices.push(args),
  });
  await handler('entry-2');
  assert.deepEqual(JSON.parse(requests[0].options.body), {
    action: 'insert_queued',
    entryId: 'entry-2',
    confirm: true,
  });
  assert.deepEqual(notices, [['已停止当前回复并直接执行所选消息', 'completed']]);
});

test('rate_limit_event forwards the server bar to the quota module and stores {provider, bar}', () => {
  const fixture = controllerFixture();
  const generation = fixture.controller.beginGeneration();
  // The bar is rendered server-side; the controller only forwards it together
  // with the raw rate_limit_info (used for gating/timing). Billing-sensitive
  // fields live only in rate_limit_info and are never retained on state — the
  // server's renderer is what strips them before they reach a `bar`.
  const bar = { kind: 'claude', text: '5h 28% 1h · 1wk - · ⟳ 刷新', color: '#d29922', title: '', action: null };
  fixture.controller.handleEvent({
    type: 'rate_limit_event',
    rate_limit_info: {
      status: 'allowed_warning', rateLimitType: 'five_hour',
      utilization: 0.72, resetsAt: Math.floor(Date.now() / 1000) + 60,
      overageDisabledReason: 'out_of_credits',
    },
    bar,
  }, generation);
  assert.deepEqual(fixture.state.claudeFiveHourRateLimit, { provider: 'claude', bar });
  // No billing fields leak onto the stored state object.
  assert.equal(JSON.stringify(fixture.state.claudeFiveHourRateLimit).includes('overageDisabledReason'), false);
});

test('api_error_policy renders into the api-error bar and clears on the next stream', () => {
  // The bar element lives in chat.html; inject it into a fake document so the
  // liveUi module can find it by id, then drive both render and clear paths.
  const { document: doc, ids } = fakeDocument();
  const bar = new FakeElement('div');
  ids.set('api-error-bar', bar);
  const liveUi = liveUiApi.createLiveUi({
    document: doc,
    messagesEl: new FakeElement('div'),
    translate: key => key,
    maybeScrollToBottom() {},
    debug() {},
  });
  liveUi.renderApiError({
    state: 'retry_wait',
    provider: 'claude',
    category: 'rate_limit',
    httpStatus: 429,
    message: '上游 429，已排队重试',
    action: 'retry',
  });
  assert.equal(bar.style.display, '');
  assert.equal(bar.children[0].textContent, 'API claude · rate_limit · HTTP 429 · 上游 429，已排队重试');
  assert.equal(bar.children[1].tagName, 'DETAILS');
  assert.ok(bar.title.length > 0);
  bar.appendChild(doc.createElement('button'));
  liveUi.clearApiError();
  assert.equal(bar.style.display, 'none');
  assert.equal(bar.title, '');
  assert.equal(bar.children.length, 0);
  liveUi.renderApiError({
    state: 'failed',
    provider: 'claude',
    category: 'network',
    httpStatus: 502,
    message: '未自动重试。根因：getaddrinfo ENOTFOUND open.bigmodel.cn',
    userAction: '稍后手动继续',
  });
  assert.match(bar.children[0].textContent, /ENOTFOUND open\.bigmodel\.cn/);
  assert.doesNotMatch(bar.children[0].textContent, /稍后手动继续/,
    'the detailed policy message must not be replaced by a generic action');
});

test('task_state replays the persisted apiError envelope so a reopened page re-shows the bar', () => {
  // api_error_policy events are live-only; the connect seed and every live
  // task_state broadcast carry the same persisted envelope, and this branch is
  // what keeps the bar alive across a page reopen.
  const rendered = [];
  let cleared = 0;
  const offered = [];
  const fixture = controllerFixture({ offerDoctor: el => { offered.push(el); } });
  const generation = fixture.controller.beginGeneration();
  fixture.liveUi.renderApiError = envelope => { rendered.push(envelope); };
  fixture.liveUi.clearApiError = () => { cleared += 1; };
  const envelope = { provider: 'claude', category: 'network', httpStatus: 502, action: 'fail', rootCause: 'ENOTFOUND x' };
  fixture.controller.handleEvent({ type: 'task_state', goal: 'g', phase: 'idle', classifyState: 'E', apiError: envelope }, generation);
  assert.deepEqual(rendered, [envelope]);
  assert.equal(cleared, 0);
  assert.equal(offered.length, 1, 'a terminal failure keeps the doctor offer, as on the live path');
  // Frames without the field (older producers) leave the bar alone.
  fixture.controller.handleEvent({ type: 'task_state', goal: 'g', classifyState: 'P' }, generation);
  assert.equal(rendered.length, 1);
  assert.equal(cleared, 0);
  // A cleared envelope clears the bar (e.g. the next turn superseded it).
  fixture.controller.handleEvent({ type: 'task_state', goal: 'g', classifyState: 'P', apiError: null }, generation);
  assert.equal(cleared, 1);
  assert.equal(rendered.length, 1);
  // A user-stopped turn is not an upstream failure: no bar, and any stale one hides.
  fixture.controller.handleEvent({ type: 'task_state', goal: 'g', classifyState: 'E', apiError: envelope, cancelledAt: 1 }, generation);
  assert.equal(rendered.length, 1);
  assert.equal(cleared, 2);
  assert.equal(offered.length, 1, 'a cancelled turn never re-offers the doctor');
});

test('task_state with apiError: null still clears even when liveUi only exposes clearApiError', () => {
  let cleared = 0;
  const fixture = controllerFixture();
  const generation = fixture.controller.beginGeneration();
  delete fixture.liveUi.renderApiError;
  fixture.liveUi.clearApiError = () => { cleared += 1; };
  // Older task_state frames without apiError still must not clear.
  fixture.controller.handleEvent({ type: 'task_state', goal: 'g', classifyState: 'P' }, generation);
  assert.equal(cleared, 0);
  // Explicit apiError: null clears even without renderApiError on liveUi.
  fixture.controller.handleEvent({ type: 'task_state', goal: 'g', classifyState: 'P', apiError: null }, generation);
  assert.equal(cleared, 1);
});

test('successful result clears stale #api-error-bar while failed results preserve it', () => {
  const { document: doc, ids } = fakeDocument();
  const bar = new FakeElement('div');
  ids.set('api-error-bar', bar);
  const realLiveUi = liveUiApi.createLiveUi({
    document: doc,
    messagesEl: new FakeElement('div'),
    translate: key => key,
    maybeScrollToBottom() {},
    debug() {},
  });
  const fixture = controllerFixture();
  fixture.liveUi.renderApiError = realLiveUi.renderApiError;
  fixture.liveUi.clearApiError = realLiveUi.clearApiError;
  const generation = fixture.controller.beginGeneration();

  fixture.controller.handleEvent({
    type: 'api_error_policy',
    state: 'failed',
    provider: 'claude',
    category: 'network',
    httpStatus: 502,
    message: 'upstream 502',
    action: 'fail',
  }, generation);
  assert.equal(bar.style.display, '');
  assert.ok(bar.children.length > 0);
  assert.ok(bar.title.length > 0);

  // Failed results must not clear the error bar.
  fixture.controller.handleEvent({ type: 'result', is_error: true }, generation);
  assert.equal(bar.style.display, '');
  assert.ok(bar.children.length > 0);

  fixture.controller.handleEvent({ type: 'result', errors: ['upstream failed'] }, generation);
  assert.equal(bar.style.display, '');
  assert.ok(bar.children.length > 0);

  fixture.controller.handleEvent({ type: 'result', subtype: 'error_during_execution' }, generation);
  assert.equal(bar.style.display, '');
  assert.ok(bar.children.length > 0);

  // A successful result clears and empties the stale bar as a fallback.
  fixture.controller.handleEvent({ type: 'result', subtype: 'success', is_error: false, errors: [] }, generation);
  assert.equal(bar.style.display, 'none');
  assert.equal(bar.title, '');
  assert.equal(bar.children.length, 0);
});

test('a cancelled E verdict presents 已取消 on the classify bar instead of API 异常', () => {
  const { document, ids } = fakeDocument();
  const bar = new FakeElement('div'); ids.set('aux-classify-bar', bar);
  ids.set('ac-goal', new FakeElement('span'));
  ids.set('ac-phase', new FakeElement('span'));
  const stateEl = new FakeElement('span'); ids.set('ac-state', stateEl);
  const liveUi = liveUiApi.createLiveUi({
    document,
    messagesEl: new FakeElement('div'),
    translate: key => key,
  });
  liveUi.renderAuxClassify('实现登录', 'implementing', 'E');
  assert.equal(stateEl.dataset.status, 'error');
  liveUi.renderAuxClassify('实现登录', 'implementing', 'E', '', { cancelledAt: 123 });
  assert.equal(stateEl.dataset.status, 'cancelled');
  // A freshness-only repaint keeps both the cancellation and the stale marker.
  liveUi.applyAuxVerdictStaleness({ auxUnhealthy: true, auxUnhealthySince: 1 });
  assert.equal(stateEl.dataset.status, 'cancelled');
  assert.equal(bar.classList.contains('aux-stale'), true,
    'the staleness event must survive the repaint it triggers');
  // Explicit user_cancelled also renders cancelled, while server_restart / provider_cancelled stay error.
  liveUi.renderAuxClassify('实现登录', 'implementing', 'E', '', { cancelledAt: 123, cancelReason: 'user_cancelled' });
  assert.equal(stateEl.dataset.status, 'cancelled');
  liveUi.renderAuxClassify('实现登录', 'implementing', 'E', '', { cancelledAt: 123, cancelReason: 'server_restart' });
  assert.equal(stateEl.dataset.status, 'error');
  liveUi.applyAuxVerdictStaleness({ auxUnhealthy: true, auxUnhealthySince: 2 });
  assert.equal(stateEl.dataset.status, 'error');
  liveUi.renderAuxClassify('实现登录', 'implementing', 'E', '', { cancelledAt: 123, cancelReason: 'provider_cancelled' });
  assert.equal(stateEl.dataset.status, 'error');
  liveUi.renderAuxClassify('实现登录', 'implementing', 'E', '', { cancelledAt: null });
  assert.equal(stateEl.dataset.status, 'error');
});

test('Claude stream reuses one bubble and binds tool input/result without HTML interpretation', () => {
  const fixture = controllerFixture();
  const generation = fixture.controller.beginGeneration();
  fixture.controller.handleEvent({ type: 'stream_event', event: {
    type: 'message_start', message: { usage: { input_tokens: 12, cache_read_input_tokens: 3 } },
  } }, generation);
  fixture.controller.handleEvent({ type: 'stream_event', event: {
    type: 'content_block_start', index: 0, content_block: { type: 'text' },
  } }, generation);
  fixture.controller.handleEvent({ type: 'stream_event', event: {
    type: 'content_block_delta', index: 0, delta: { type: 'text_delta', text: '<b>literal</b>' },
  } }, generation);
  fixture.controller.handleEvent({
    type: 'part_delta', delta: { type: 'text', text: '<b>literal</b>' },
  }, generation);
  fixture.controller.handleEvent({ type: 'stream_event', event: {
    type: 'content_block_start', index: 1, content_block: { type: 'tool_use', id: 'tool-1', name: 'Read' },
  } }, generation);
  fixture.controller.handleEvent({ type: 'stream_event', event: {
    type: 'content_block_delta', index: 1, delta: { type: 'input_json_delta', partial_json: '{"path":"x"}' },
  } }, generation);
  fixture.controller.handleEvent({
    type: 'user', message: { content: [{ type: 'tool_result', tool_use_id: 'tool-1', content: '<img onerror=boom>' }] },
  }, generation);
  assert.equal(fixture.calls.filter(call => call === 'create-bubble').length, 1);
  assert.equal(fixture.state.currentTextContent, '<b>literal</b>',
    'Claude must consume native stream-json once and ignore the duplicate proxy sidecar');
  assert.deepEqual(fixture.calls.find(call => Array.isArray(call) && call[0] === 'tool-result'),
    ['tool-result', 'tool-1', '<img onerror=boom>', false]);
  assert.equal(fixture.state.liveStreamUsage.inputTokens, 12);
  assert.equal(fixture.state.liveStreamUsage.cacheRead, 3);
});

test('stream events report output the bubble never shows to the speed meter', () => {
  const seen = [];
  const tokenRate = {
    noteRequest: () => seen.push(['request']),
    noteBlock: kind => seen.push(['block', kind]),
    noteChunk: text => seen.push(['chunk', text]),
    noteUsage: tokens => seen.push(['usage', tokens]),
    noteOutputBoundary: () => seen.push(['boundary']),
  };
  const fixture = controllerFixture({ tokenRate });
  const generation = fixture.controller.beginGeneration();
  const stream = event => fixture.controller.handleEvent({ type: 'stream_event', event }, generation);
  stream({ type: 'message_start', message: { usage: { input_tokens: 5 } } });
  stream({ type: 'content_block_start', index: 0, content_block: { type: 'thinking', thinking: '' } });
  stream({ type: 'content_block_delta', index: 0, delta: { type: 'thinking_delta', thinking: 'hmm' } });
  stream({ type: 'content_block_stop', index: 0 });
  stream({ type: 'content_block_start', index: 1, content_block: { type: 'tool_use', id: 't1', name: 'Bash' } });
  stream({ type: 'content_block_delta', index: 1, delta: { type: 'input_json_delta', partial_json: '{"c' } });
  stream({ type: 'message_delta', usage: { output_tokens: 42 } });
  stream({ type: 'message_stop' });
  assert.deepEqual(seen, [
    ['request'], ['block', 'thinking'], ['chunk', 'hmm'], ['block', null],
    ['block', 'output'], ['chunk', '{"c'], ['usage', 42], ['boundary'],
  ]);
  assert.equal(fixture.state.currentTextContent, '', 'thinking stays out of the reply text');

  // Adapter lanes: reasoning and tool arguments arrive as part_delta.
  seen.length = 0;
  fixture.state.currentCli = 'codex';
  fixture.controller.handleEvent({ type: 'part_delta', delta: { type: 'reasoning', text: 'why' } }, generation);
  fixture.controller.handleEvent({ type: 'part_delta', delta: {
    type: 'tool', toolId: 'c1', tool: { name: 'shell', arguments: '{"cmd"' },
  } }, generation);
  assert.deepEqual(seen, [['chunk', 'why'], ['chunk', '{"cmd"']]);
  seen.length = 0;
  fixture.controller.handleEvent({ type: 'user', message: { content: [
    { type: 'tool_result', tool_use_id: 'c1', content: 'ok' },
  ] } }, generation);
  assert.deepEqual(seen, [['boundary']], 'tool completion closes the previous output span');
});

test('Codex tool execution is excluded from the observed output average', () => {
  const meterApi = require('../public/chat-token-rate');
  let now = 1_000_000;
  const meter = meterApi.createTokenRateMeter({ now: () => now });
  const fixture = controllerFixture({ tokenRate: meter });
  fixture.state.currentCli = 'codex';
  const generation = fixture.controller.beginGeneration();
  const send = event => fixture.controller.handleEvent(event, generation);
  meter.begin(0);
  send({ type: 'part_delta', delta: { type: 'reasoning', text: 'abcd'.repeat(5) } });
  now += 1000;
  send({ type: 'part_delta', delta: { type: 'reasoning', text: 'abcd'.repeat(5) } });
  send({ type: 'assistant', message: { content: [{ type: 'tool_use', id: 't1', name: 'shell' }] } });
  now += 120_000;
  send({ type: 'user', message: { content: [{ type: 'tool_result', tool_use_id: 't1', content: 'done' }] } });
  send({ type: 'part_delta', delta: { type: 'reasoning', text: 'abcd'.repeat(5) } });
  now += 1000;
  send({ type: 'part_delta', delta: { type: 'reasoning', text: 'abcd'.repeat(5) } });
  assert.equal(meter.snapshot().outputMs, 2000);
  assert.equal(meter.snapshot().averageRate, 10);
});

test('Codex still consumes proxy text deltas for token-level rendering', () => {
  const fixture = controllerFixture();
  fixture.state.currentCli = 'codex';
  const generation = fixture.controller.beginGeneration();
  fixture.controller.handleEvent({
    type: 'part_delta', delta: { type: 'text', text: 'token' },
  }, generation);
  assert.equal(fixture.state.currentTextContent, 'token');
  assert.equal(fixture.calls.filter(call => call === 'create-bubble').length, 1);
});

test('Codex assistant path appends text and materializes tool cards without Claude stream events', () => {
  const fixture = controllerFixture();
  fixture.state.currentCli = 'codex';
  const generation = fixture.controller.beginGeneration();
  fixture.controller.handleEvent({ type: 'assistant', message: { content: [
    { type: 'text', text: 'done' },
    { type: 'tool_use', id: 'codex-tool', name: 'shell', input: { cmd: 'pwd' } },
  ] } }, generation);
  assert.equal(fixture.state.currentTextContent, 'done');
  assert.equal(fixture.tools.length, 1);
  assert.equal(fixture.state.currentToolCards.get('id:codex-tool').inputJson, '{"cmd":"pwd"}');
  // Timing parity with the claude path: codex tools skip content_block_start,
  // so their creation site must stamp startedAt and tool_result stamps endedAt
  // — otherwise live codex tool durations are unknown until history reload.
  const t0 = fixture.state.currentToolCards.get('id:codex-tool').startedAt;
  assert.ok(Number.isFinite(t0), 'codex tool creation stamps startedAt');
  fixture.controller.handleEvent({
    type: 'user', message: { content: [{ type: 'tool_result', tool_use_id: 'codex-tool', content: 'ok' }] },
  }, generation);
  const tool = fixture.state.currentToolCards.get('id:codex-tool');
  assert.ok(Number.isFinite(tool.endedAt) && tool.endedAt >= t0, 'tool_result stamps endedAt');
  assert.equal(tool.isError, false);
});

test('Codex Exp uses the Codex assistant and tool-card rendering path', () => {
  const fixture = controllerFixture();
  fixture.state.currentCli = 'codex-exp';
  const generation = fixture.controller.beginGeneration();
  fixture.controller.handleEvent({ type: 'assistant', message: { content: [
    { type: 'text', text: 'native delta' },
    { type: 'tool_use', id: 'codex-exp-tool', name: 'Bash', input: { command: 'pwd' } },
  ] } }, generation);
  assert.equal(fixture.state.currentTextContent, 'native delta');
  assert.equal(fixture.tools.length, 1);
  assert.equal(fixture.state.currentToolCards.get('id:codex-exp-tool').inputJson, '{"command":"pwd"}');
});

test('OpenCode cumulative assistant snapshots render every text part without a refresh', () => {
  const fixture = controllerFixture();
  fixture.state.currentCli = 'opencode';
  const generation = fixture.controller.beginGeneration();
  fixture.controller.handleEvent({
    type: 'assistant',
    message: { textSnapshot: true, content: [{ type: 'text', text: 'first' }] },
  }, generation);
  fixture.controller.handleEvent({
    type: 'assistant',
    message: { textSnapshot: true, content: [{ type: 'text', text: 'first\n\nsecond' }] },
  }, generation);
  assert.equal(fixture.state.currentTextContent, 'first\n\nsecond');
  assert.equal(fixture.calls.filter(call => call === 'create-bubble').length, 1);
});

test('authoritative assistant snapshot reconciles a partial proxy preview', () => {
  const fixture = controllerFixture();
  fixture.state.currentCli = 'opencode';
  const generation = fixture.controller.beginGeneration();
  fixture.controller.handleEvent({
    type: 'part_delta', delta: { type: 'text', text: 'partial' },
  }, generation);
  fixture.controller.handleEvent({
    type: 'assistant',
    message: { textSnapshot: true, content: [{ type: 'text', text: 'complete answer' }] },
  }, generation);
  assert.equal(fixture.state.currentTextContent, 'complete answer');
});

test('Flutter forwards and reconciles non-Claude assistant snapshots too', () => {
  const service = fs.readFileSync(
    path.join(ROOT, 'app', 'lib', 'services', 'chat_service.dart'), 'utf8');
  const provider = fs.readFileSync(
    path.join(ROOT, 'app', 'lib', 'providers', 'chat_provider.dart'), 'utf8');
  // A2-a: the folding invariants live in the SHARED TranscriptLiveFolder; the
  // provider's switch is a thin delegation and the parity contract pins both
  // halves — the delegation site and the folder's folding rules.
  const folder = fs.readFileSync(
    path.join(ROOT, 'app', 'lib', 'services', 'transcript_live_folder.dart'), 'utf8');
  assert.match(service, /case 'assistant':[\s\S]{0,240}_emit\('assistant'/);
  assert.match(service, /case 'part_delta':[\s\S]{0,100}_emit\('part_delta'/);
  assert.match(provider, /case 'assistant':[\s\S]{0,160}_folder\.assistantSnapshot/);
  assert.match(provider, /case 'part_delta':[\s\S]{0,160}_folder\.partDelta/);
  assert.match(folder, /message\['textSnapshot'\] == true[\s\S]{0,100}currentMsg!\.content = text/);
  assert.match(folder, /void partDelta[\s\S]{0,180}isClaudeFamily/);
});

test('recoverable reconnect errors stay quiet while real errors finish the owned turn', () => {
  const fixture = controllerFixture();
  const generation = fixture.controller.beginGeneration();
  fixture.state.isStreaming = true;
  fixture.controller.handleEvent({
    type: 'error', error: 'Codex 出错：Reconnecting... 1/5',
  }, generation);
  assert.equal(fixture.state.isStreaming, true);
  fixture.controller.handleEvent({
    type: 'error', error: 'Codex 出错：Reconnecting... 2/5 (response.completed not received)',
  }, generation);
  assert.equal(fixture.state.isStreaming, true);
  fixture.controller.handleEvent({ type: 'error', error: 'fatal' }, generation);
  assert.equal(fixture.state.isStreaming, false);
  assert.ok(fixture.calls.some(call => Array.isArray(call) && call[0] === 'system' && call[1] === 'Error: fatal'));
});

test('diagnostic sinks never receive raw provider errors or credentials', () => {
  const fixture = controllerFixture();
  const generation = fixture.controller.beginGeneration();
  const secret = 'Authorization: Bearer sk-secret?token=url-secret cwd=/private/project';
  fixture.controller.handleEvent({ type: 'error', error: secret }, generation);
  const diagnosticText = JSON.stringify({
    debug: fixture.debugCalls,
    warnings: fixture.calls.filter(call => Array.isArray(call) && call[0] === 'warn'),
  });
  assert.doesNotMatch(diagnosticText, /sk-secret|url-secret|\/private\/project/);
  assert.match(diagnosticText, /redacted/);
});

test('live UI renders token and timing nodes through textContent only', () => {
  const fixture = controllerFixture();
  const line = fixture.liveUi.buildUsageLine(null, {
    main: { inputTokens: 10, outputTokens: 2, cacheRead: 1, cacheWrite: 0 },
    sub: { inputTokens: 5, outputTokens: 1, cacheRead: 0, cacheWrite: 0 },
    subByProvider: [{ name: '<img onerror=boom>', model: 'm', inputTokens: 5, outputTokens: 1 }],
  });
  assert.equal(line.className, 'msg-usage');
  assert.deepEqual(line.children.map(row => row.children.map(cell => cell.textContent).join(' ')), [
    '主 ↑入 10 ↓出 2 ♻读 1 ♻写 0',
    '辅 ↑入 5 ↓出 1 ♻读 0 ♻写 0',
  ]);
  assert.doesNotMatch(line.title, /合计/);
  assert.match(line.title, /非会话累计/);
  assert.match(line.title, /<img onerror=boom>/, 'tooltip remains inert text');
  const timing = fixture.liveUi.buildTimingLine({ ts: 1_700_000_000_000, durationMs: 1234 });
  assert.match(timing.children[0].textContent, /🕰 2023-/, 'a prior-year reply includes its date');
  assert.equal(timing.children.at(-1).textContent, '⏱ 1.2s');
});

test('live UI progress refreshes one stable row until the terminal update', () => {
  const { document, ids } = fakeDocument();
  for (const id of [
    'danmaku-panel', 'danmaku-head', 'danmaku-body', 'danmaku-title',
    'danmaku-count', 'danmaku-dot', 'danmaku-collapse-btn',
  ]) ids.set(id, new FakeElement('div'));
  let timerId = 0;
  const liveUi = liveUiApi.createLiveUi({
    document,
    messagesEl: new FakeElement('div'),
    setTimeout: () => ++timerId,
    clearTimeout() {},
  });
  liveUi.pushDanmaku('progress', '正在启动 · 30s', 'turn:1');
  liveUi.pushDanmaku('progress', '正在调用工具 · 1m 0s', 'turn:1');
  const body = ids.get('danmaku-body');
  assert.equal(body.children.length, 1);
  assert.equal(body.children[0].querySelector('.dm-txt').textContent, '正在调用工具 · 1m 0s');
  assert.equal(body.children[0].className, 'dm-row dm-start');
  liveUi.pushDanmaku('done', '本轮已完成', 'turn:1');
  assert.equal(body.children.length, 1);
  assert.equal(body.children[0].className, 'dm-row dm-done');
});

test('classify bar reveals turn-success for W and cancel-task for P', () => {
  const { document, ids } = fakeDocument();
  const bar = new FakeElement('div'); ids.set('aux-classify-bar', bar);
  ids.set('ac-goal', new FakeElement('span'));
  ids.set('ac-phase', new FakeElement('span'));
  ids.set('ac-state', new FakeElement('span'));
  const markBtn = new FakeElement('button'); ids.set('ac-mark-done', markBtn);
  const cancelBtn = new FakeElement('button'); ids.set('ac-cancel-task', cancelBtn);
  const marks = [];
  const cancels = [];
  let streaming = false;
  const liveUi = liveUiApi.createLiveUi({
    document,
    messagesEl: new FakeElement('div'),
    isStreaming: () => streaming,
    onMarkTurnSucceeded: () => marks.push(1),
    onCancelTask: () => cancels.push(1),
  });

  liveUi.renderAuxClassify('实现登录', 'implementing', 'W');
  assert.equal(bar.classList.contains('show'), true);
  assert.equal(bar.classList.contains('can-mark-done'), true);
  assert.equal(bar.classList.contains('can-cancel-task'), false);

  markBtn.click();
  assert.deepEqual(marks, [1]);
  assert.equal(markBtn.disabled, true);

  // P while NOT streaming (e.g. assessing / Aux outage / stranded schedule):
  // never expose a cancel button when no live turn is running.
  liveUi.renderAuxClassify('实现登录', 'verifying', 'P');
  assert.equal(bar.classList.contains('can-mark-done'), false);
  assert.equal(bar.classList.contains('can-cancel-task'), false);

  // Flipping into live streaming exposes the cancel pill without needing a new task_state.
  streaming = true;
  liveUi.syncClassifyCancelAffordance();
  assert.equal(bar.classList.contains('can-cancel-task'), true);
  cancelBtn.click();
  assert.deepEqual(cancels, [1]);
  assert.equal(cancelBtn.disabled, true);

  // Ending streaming hides the cancel pill and re-enables the button even if classifyState stays P.
  streaming = false;
  liveUi.syncClassifyCancelAffordance();
  assert.equal(bar.classList.contains('can-cancel-task'), false);
  assert.equal(cancelBtn.disabled, false);

  liveUi.renderAuxClassify('', 'idle', 'W');
  assert.equal(bar.classList.contains('show'), false);
  assert.equal(bar.classList.contains('can-mark-done'), false);
  assert.equal(bar.classList.contains('can-cancel-task'), false);
  assert.equal(bar.classList.contains('aux-stale'), false);
});

test('the classify bar keeps a judgement but stops presenting it as current once Aux is unhealthy', () => {
  const { document, ids } = fakeDocument();
  const bar = new FakeElement('div'); ids.set('aux-classify-bar', bar);
  ids.set('ac-goal', new FakeElement('span'));
  ids.set('ac-phase', new FakeElement('span'));
  ids.set('ac-state', new FakeElement('span'));
  const staleChip = new FakeElement('span'); ids.set('ac-stale', staleChip);
  const liveUi = liveUiApi.createLiveUi({
    document,
    messagesEl: new FakeElement('div'),
    translate: key => ({ auxVerdictPaused: '判定已暂停', auxVerdictPausedHint: 'AI 助手当前不可用' }[key] ?? key),
  });

  liveUi.renderAuxClassify('排查电量消耗增加原因', 'implementation', 'C', '6TFD',
    { auxUnhealthy: true, auxUnhealthySince: Date.UTC(2026, 8, 16, 3, 0, 0) });
  assert.equal(bar.classList.contains('show'), true, 'the judgement stays on screen');
  assert.equal(bar.classList.contains('aux-stale'), true);
  assert.equal(ids.get('ac-goal').textContent, '#6TFD · 排查电量消耗增加原因',
    'the judgement itself is not blanked');
  assert.equal(staleChip.textContent, '判定已暂停');
  assert.ok(staleChip.title.includes('AI 助手当前不可用'));
  assert.ok(staleChip.title.includes('2026'), 'the chip says since when');

  // A freshness-only transition repaints the bar without a new verdict: this is
  // the event that arrives when Aux goes down mid-session.
  liveUi.applyAuxVerdictStaleness({ auxUnhealthy: false });
  assert.equal(bar.classList.contains('aux-stale'), false);
  assert.equal(staleChip.textContent, '');
  assert.equal(staleChip.title, '');
  assert.equal(ids.get('ac-goal').textContent, '#6TFD · 排查电量消耗增加原因',
    'recovery does not need a fresh task_state to restore the bar');

  // ...and a stale task_state broadcast carries the same fact on its own.
  liveUi.renderAuxClassify('排查电量消耗增加原因', 'implementation', 'C', '6TFD');
  assert.equal(bar.classList.contains('aux-stale'), false, 'default is healthy');
  liveUi.renderAuxClassify('排查电量消耗增加原因', 'implementation', 'C', '6TFD',
    { auxUnhealthy: true, auxUnhealthySince: null });
  assert.equal(bar.classList.contains('aux-stale'), true);
  assert.equal(staleChip.textContent, '判定已暂停');
  assert.equal(staleChip.title, 'AI 助手当前不可用', 'no start time, no invented date');
  // The badge inside the bar carries the same marker; `st-stale` there is the
  // shared renderer's contract and is pinned in tests/test-status-presentation.js
  // (this fake element keeps className and classList apart, so it cannot see it).
  assert.equal(ids.get('ac-stale').textContent, '判定已暂停');
  assert.equal(bar.classList.contains('can-mark-done'), false,
    'staleness does not change what the verdict lets you do');
});

function makeDanmakuUi(extra = {}) {
  const { document, ids } = fakeDocument();
  for (const id of [
    'danmaku-panel', 'danmaku-head', 'danmaku-body', 'danmaku-title',
    'danmaku-count', 'danmaku-dot', 'danmaku-collapse-btn',
  ]) ids.set(id, new FakeElement('div'));
  let timerId = 0;
  const liveUi = liveUiApi.createLiveUi({
    document,
    messagesEl: new FakeElement('div'),
    setTimeout: () => ++timerId,
    clearTimeout() {},
    ...extra,
  });
  return { liveUi, body: ids.get('danmaku-body') };
}

test('重连快照重建遗漏的 Codex 子任务行，并保留最新描述和跨回合状态', () => {
  const { liveUi, body } = makeDanmakuUi();
  liveUi.reconcileDanmakuTasks([
    { task_id: 'codex-agent:a', description: '检查代码 · 正在运行测试' },
    { task_id: 'codex-agent:b', description: '检查接口 · 正在读取文件' },
  ]);
  assert.equal(body.children.length, 2);
  liveUi.settleTurnScopedDanmaku();
  assert.ok(body.children.every(row => row.className === 'dm-row dm-start'));
  liveUi.pushDanmaku('progress', '检查代码 · 正在汇总结果', 'codex-agent:a');
  assert.equal(body.children.length, 2);
  assert.ok(body.children.some(row => row.querySelector('.dm-txt').textContent.includes('正在汇总结果')));
});

test('danmaku keeps a confirmed background task across turn end, then settles it when it leaves the active set', () => {
  const { liveUi, body } = makeDanmakuUi();
  liveUi.pushDanmaku('start', '子任务 A', 'task-1');
  assert.equal(body.children[0].className, 'dm-row dm-start');
  // A background_tasks snapshot lists it: confirm it is a real background task.
  liveUi.reconcileDanmakuTasks(['task-1']);
  // The turn ends but a confirmed background task legitimately keeps spinning.
  liveUi.settleTurnScopedDanmaku();
  assert.equal(body.children[0].className, 'dm-row dm-start');
  // A later snapshot no longer lists it (finished): settle even if monitor_done was lost.
  liveUi.reconcileDanmakuTasks([]);
  assert.equal(body.children[0].className, 'dm-row dm-stale');
});

test('the danmaku ✕ button removes the row and asks the host to cancel the task', () => {
  const dismissed = [];
  const { liveUi, body } = makeDanmakuUi({ onDanmakuDismiss: id => dismissed.push(id) });
  liveUi.pushDanmaku('start', '卡住的后台任务', 'task-9');
  assert.equal(body.children.length, 1);
  const row = body.children[0];
  const closeBtn = row.querySelector('.dm-close');
  assert.ok(closeBtn, 'row carries a ✕ dismiss button');
  closeBtn.click();
  assert.equal(body.children.length, 0, 'clicking ✕ removes the row');
  assert.deepEqual(dismissed, ['task-9'], 'host is asked to cancel the underlying task id');
});

test('turn end settles a spinner never confirmed as a background task (misclassified sync tool)', () => {
  const { liveUi, body } = makeDanmakuUi();
  liveUi.pushDanmaku('start', 'Merge worktree branch back to main via API', 'task-sync');
  assert.equal(body.children[0].className, 'dm-row dm-start');
  liveUi.settleTurnScopedDanmaku();
  assert.equal(body.children[0].className, 'dm-row dm-stale');
});

test('dropStaleUserInput consumes the locally pending card id on socket close', () => {
  const f = controllerFixture();
  f.setPendingInputId('usrq-web-stale');
  f.controller.dropStaleUserInput();
  assert.deepEqual(f.calls.find(call => call[0] === 'consume-input'), ['consume-input', 'usrq-web-stale']);
  f.setPendingInputId(null);
  const before = f.calls.length;
  f.controller.dropStaleUserInput();
  assert.equal(f.calls.length, before, 'nothing to drop → no host calls');
});

test('chat host loads new controllers before chat and reaches the 3000-line budget', () => {
  const html = fs.readFileSync(path.join(ROOT, 'public/chat.html'), 'utf8');
  const chat = fs.readFileSync(path.join(ROOT, 'public/chat.js'), 'utf8');
  const live = fs.readFileSync(path.join(ROOT, 'public/chat-live-ui.js'), 'utf8');
  const events = fs.readFileSync(path.join(ROOT, 'public/chat-event-controller.js'), 'utf8');
  const inputCard = fs.readFileSync(path.join(ROOT, 'public', 'chat-user-input-card.js'), 'utf8');
  for (const script of [
    'chat-live-ui.js',
    'chat-session-queue.js',
    'chat-user-input-card.js',
    'chat-event-controller.js',
  ]) {
    assert.ok(html.indexOf(`<script src="${script}"></script>`) < html.indexOf('<script src="chat.js"></script>'));
  }
  assert.ok(chat.split(/\r?\n/).length <= 3000, 'chat host must stay within the hard migration target');
  assert.match(chat, /MultiCCChatEventController\.createEventController/);
  assert.match(chat, /MultiCCChatLiveUi\.createLiveUi/);
  for (const source of [live, events, inputCard]) {
    assert.doesNotMatch(source, /\.innerHTML\s*=/);
    assert.doesNotMatch(source, /\bfetch\s*\(/);
    assert.doesNotMatch(source, /new\s+WebSocket\s*\(/);
    assert.doesNotMatch(source, /[?&](?:token|access_token)=/i);
  }
});

test('Flutter attachments offer the iOS photo library, not just the Files picker', () => {
  const pubspec = fs.readFileSync(path.join(ROOT, 'app', 'pubspec.yaml'), 'utf8');
  assert.match(pubspec, /image_picker:\s*\^/, 'image_picker is declared');

  const picker = fs.readFileSync(
    path.join(ROOT, 'app', 'lib', 'services', 'attachment_picker.dart'),
    'utf8',
  );
  // iOS first asks which source, then routes: photos -> PHPicker, files -> FilePicker.
  assert.match(picker, /Platform\.isIOS/);
  assert.match(picker, /showModalBottomSheet/);
  // 2026-11-15 起相册分支用 pickMedia() 而不是 pickImage(source: gallery)：前者
  // 同一个 PHPicker 里既给照片也给视频，而视频是这条路的主要用途（超限再压缩，见
  // prepareChatAttachment）。守卫的意图不变 —— iOS 必须能走到系统相册，而不是只有
  // Files 选择器。
  assert.match(picker, /ImagePicker\(\)\.pickMedia\(/);
  // 两条路径现在都按**文件路径**上传（MultipartFile.fromPath），不再把整个附件读成
  // bytes：25MB 的视频读进内存会把手机端打爆。所以 withData 必须是 false。
  assert.match(picker, /FilePicker\.platform\.pickFiles\(withData:\s*false\)/);
  assert.match(picker, /MultipartFile\.fromPath\(/);

  // The attachment call site delegates to the shared picker and never drives
  // FilePicker directly (the direct path is what hid the photo album on iOS).
  const inputBar = fs.readFileSync(
    path.join(ROOT, 'app', 'lib', 'widgets', 'input_bar.dart'),
    'utf8',
  );
  assert.match(inputBar, /pickChatAttachment\(context\)/, 'input_bar.dart routes through the shared picker');
  assert.doesNotMatch(inputBar, /FilePicker\.platform/, 'input_bar.dart must not pick files inline');
  // input_bar 把整个 PickedAttachment 交给共享上传助手（multipart 流程归它），
  // 不再自己摊开 bytes/filename 字段。
  assert.match(inputBar, /uploadChatAttachment\(\s*settings:\s*settings,\s*picked:\s*picked,/,
    'input_bar.dart uploads the picked attachment through the shared helper');

  // Sheet labels are localized in both catalogs (zh is authoritative).
  for (const locale of ['zh', 'en']) {
    const catalog = JSON.parse(fs.readFileSync(
      path.join(ROOT, 'app', 'assets', 'i18n', `${locale}.json`),
      'utf8',
    ));
    for (const key of ['attachSourceTitle', 'attachFromFile', 'attachFromPhotos']) {
      assert.ok(catalog[key], `${locale}.${key} exists`);
    }
  }

  // PHPicker needs no permission prompt, but the Info.plist photo-library
  // description must stay for older iOS fallbacks.
  const plist = fs.readFileSync(path.join(ROOT, 'app', 'ios', 'Runner', 'Info.plist'), 'utf8');
  assert.match(plist, /NSPhotoLibraryUsageDescription/);
});


test('production chat host wires question settlement and reconnect cleanup, not just the composer', () => {
  const source = fs.readFileSync(path.join(ROOT, 'public/chat.js'), 'utf8');
  const binding = source.slice(source.indexOf('chatEventController = window.MultiCCChatEventController'), source.indexOf('// Session-identity chrome'));
  assert.match(binding, /getUserInputRequestId:\s*\(\) => chatEventState.pendingUserInputRequestId/);
  assert.match(binding, /\n\s+consumeUserInputRequestId,/);
  const helper = source.slice(source.indexOf('function consumeUserInputRequestId('), source.indexOf('chatEventController = window.MultiCCChatEventController'));
  const state = { pendingUserInputRequestId: 'new' }, cleared = [];
  const vm = require('node:vm');
  const ctx = { chatEventState: state, pendingUserInputController: { clear: id => cleared.push(id) } };
  vm.runInNewContext(helper + ';consumeUserInputRequestId("old");', ctx);
  assert.equal(state.pendingUserInputRequestId, 'new');
  vm.runInNewContext('consumeUserInputRequestId("new");', ctx);
  assert.equal(state.pendingUserInputRequestId, null);
  assert.deepEqual(cleared, ['new']);
});

test('a refusal with its own reason is shown as prose instead of a bare code', () => {
  const fixture = controllerFixture();
  const generation = fixture.controller.beginGeneration();
  fixture.state.isStreaming = true;
  fixture.controller.handleEvent({ type: 'error', code: 'task_switching', error: 'task_switching',
    message: '这个任务正在切换执行环境，请等切换结束后再发送这条消息。' }, generation);
  const shown = fixture.calls.filter(call => Array.isArray(call) && call[0] === 'system').map(call => call[1]);
  assert.ok(shown.some(value => value.startsWith(`Error: ${zhT('taskSwitchingRefused')}`)),
    `the reader gets the reason, not the code: ${shown.join(' | ')}`);
  assert.equal(fixture.state.isStreaming, false);
});

test('system warning with authAction routes to the auth-action renderer, with plain-text fallback', () => {
  const authAction = { kind: 'vendor_login_terminal', cli: 'codebuddy', label: 'WorkBuddy', loginCommand: '/login' };

  // Host without the hook: falls back to the plain system message.
  const plain = controllerFixture();
  assert.equal(plain.controller.handleEvent({
    type: 'system', subtype: 'warning', message: 'no hook', authAction,
  }, plain.controller.beginGeneration()), true);
  assert.deepEqual(plain.calls, [['system', 'no hook']]);

  // Host with the hook: rendered as an action card, not a plain system line.
  const authCalls = [];
  const hooked = controllerFixture({
    addAuthActionMsg(text, action) {
      authCalls.push([text, action]);
      return action && action.kind === 'vendor_login_terminal';
    },
  });
  assert.equal(hooked.controller.handleEvent({
    type: 'system', subtype: 'warning', message: 'auth required', authAction,
  }, hooked.controller.beginGeneration()), true);
  assert.deepEqual(authCalls, [['auth required', authAction]]);
  assert.deepEqual(hooked.calls.filter(c => c[0] === 'system'), [], 'handled action must not double-render as plain text');

  // A hook that declines (returns not-true) still falls back to plain text.
  assert.equal(hooked.controller.handleEvent({
    type: 'system', subtype: 'warning', message: 'other action', authAction: { kind: 'unknown' },
  }, hooked.controller.beginGeneration()), true);
  assert.deepEqual(hooked.calls.filter(c => c[0] === 'system'), [['system', 'other action']]);
});

function autoRoute(routing, extra = {}) {
  return {
    type: 'provider_auto_route', version: 1, mode: 'auto', routePhase: 'selected',
    providerId: 'deepseek', providerName: 'DeepSeek 官方', model: 'deepseek-v4-flash',
    tier: 't1', preferredTier: 't1', routing, ...extra,
  };
}

test('the Jev note says which tier was judged and which line/model answers', () => {
  assert.equal(
    eventApi.formatAutoRouteNote(autoRoute({
      source: 'jev', code: 'jev_choice', tier: 't1', tierIndex: 0, tierCount: 2, latencyMs: 412,
    }), zhT),
    '🧭 Jev 判定为简单任务 · 选用 DeepSeek 官方（deepseek-v4-flash） · 用时 0.4 秒',
  );
  assert.equal(
    eventApi.formatAutoRouteNote(autoRoute({
      source: 'jev', code: 'jev_low_confidence', tier: 't2', tierIndex: 1, tierCount: 2,
    }, { providerName: 'OpenRouter', model: 'gpt-5.5', tier: 't2', preferredTier: 't2' }), zhT),
    '🧭 Jev 判定为复杂任务（不太有把握，已往强的提一档） · 选用 OpenRouter（gpt-5.5）',
  );
  assert.equal(
    eventApi.formatAutoRouteNote(autoRoute({
      source: 'jev', code: 'jev_choice', tier: 't2', tierIndex: 1, tierCount: 3,
    }, { model: null }), zhT),
    '🧭 Jev 判定为中等任务 · 选用 DeepSeek 官方',
  );
  assert.equal(
    eventApi.formatAutoRouteNote(autoRoute({
      source: 'jev', code: 'jev_choice', tier: 't1', tierIndex: 0, tierCount: 2,
    }), dictT(EN)),
    '🧭 Jev rated this a simple task · using DeepSeek 官方 (deepseek-v4-flash)',
  );
});

test('the Jev note explains a fallback and a tier whose lines were all unavailable', () => {
  assert.equal(
    eventApi.formatAutoRouteNote(autoRoute({
      source: 'fallback', code: 'jev_key_missing', tier: 't2', tierIndex: 1, tierCount: 2, onUnknown: 'strong',
    }, { providerName: 'OpenRouter', model: 'gpt-5.5', tier: 't2', preferredTier: 't2' }), zhT),
    '🧭 Jev 没判断出来（还没配置 Jev key）· 按设置交给强模型 · 选用 OpenRouter（gpt-5.5）',
  );
  assert.equal(
    eventApi.formatAutoRouteNote(autoRoute({
      source: 'fallback', code: 'jev_http_502', tier: null, tierIndex: null, tierCount: 2, onUnknown: 'priority',
    }), zhT),
    '🧭 Jev 没判断出来（网关返回 502）· 按线路顺序来 · 选用 DeepSeek 官方（deepseek-v4-flash）',
  );
  assert.equal(
    eventApi.formatAutoRouteNote(autoRoute({
      source: 'jev', code: 'jev_choice', tier: 't1', tierIndex: 0, tierCount: 2,
    }, { providerName: 'OpenRouter', model: 'gpt-5.5', tier: 't2' }), zhT),
    '🧭 Jev 判定为简单任务 · 选用 OpenRouter（gpt-5.5）（简单任务的线路暂不可用，改用这条）',
  );
  assert.equal(eventApi.formatAutoRouteNote(autoRoute(null), zhT), '');
  assert.equal(eventApi.formatAutoRouteNote(autoRoute({ source: 'jev', tierIndex: 0, tierCount: 2 },
    { routePhase: 'switched' }), zhT), '', 'only the initial selection is narrated');
});

function noteFixture() {
  const list = new FakeElement('div');
  Object.defineProperty(FakeElement.prototype, 'isConnected', {
    configurable: true, get() { return !!this.parentNode; },
  });
  const fixture = controllerFixture({
    translate: zhT,
    addSystemMsg(text) {
      const node = new FakeElement('div');
      node.className = 'msg system-msg';
      node.textContent = text;
      return list.appendChild(node);
    },
  });
  return { ...fixture, notes: () => list.children.map(node => node.textContent), nodes: () => list.children };
}

test('the "judging" line is rewritten in place into the verdict', () => {
  const fixture = noteFixture();
  const generation = fixture.controller.beginGeneration();
  fixture.controller.handleEvent({
    type: 'message_admission_progress', stage: 'auto_provider_routing', state: 'waiting',
    reason: 'auto_provider_routing_pending', message: '改个错别字', clientMsgId: 'c-jev-1',
  }, generation);
  assert.deepEqual(fixture.notes(), ['🧭 Jev 正在判断这条消息的难度…']);
  assert.equal(fixture.liveUi.getThinkingElement().querySelector('.thinking-label').textContent,
    '🧭 Jev 正在判断这条消息的难度…', 'the loader no longer claims a memory distill is running');
  fixture.controller.handleEvent(autoRoute({
    source: 'jev', code: 'jev_choice', tier: 't1', tierIndex: 0, tierCount: 2, latencyMs: 1250,
  }), generation);
  assert.deepEqual(fixture.notes(),
    ['🧭 Jev 判定为简单任务 · 选用 DeepSeek 官方（deepseek-v4-flash） · 用时 1.3 秒']);
  // A later turn that nobody asked Jev about stays silent.
  fixture.controller.handleEvent(autoRoute({
    source: 'fallback', code: 'jev_not_prepared', tier: 't2', tierIndex: 1, tierCount: 2, onUnknown: 'strong',
  }), generation);
  assert.equal(fixture.notes().length, 1);
});

test('a failed admission takes its "judging" line with it', () => {
  const fixture = noteFixture();
  const generation = fixture.controller.beginGeneration();
  const base = { type: 'message_admission_progress', message: '做个大重构', clientMsgId: 'c-jev-2' };
  fixture.controller.handleEvent({ ...base, stage: 'auto_provider_routing', state: 'waiting' }, generation);
  fixture.controller.handleEvent({ ...base, state: 'failed', reason: 'message_delivery_failed' }, generation);
  assert.deepEqual(fixture.notes(), ['消息提交失败（内部提交阶段），请重试。']);
});

test('a message queued behind a live turn gets its verdict line when its turn starts', () => {
  const fixture = noteFixture();
  const generation = fixture.controller.beginGeneration();
  fixture.state.isStreaming = true;
  fixture.controller.handleEvent({
    type: 'message_admission_progress', stage: 'auto_provider_routing', state: 'waiting',
    message: '排队的消息', clientMsgId: 'c-jev-3',
  }, generation);
  assert.deepEqual(fixture.notes(), [], 'nothing is drawn inside the running answer');
  fixture.state.isStreaming = false;
  fixture.controller.handleEvent(autoRoute({
    source: 'jev', code: 'jev_choice', tier: 't1', tierIndex: 0, tierCount: 2,
  }), generation);
  assert.deepEqual(fixture.notes(), ['🧭 Jev 判定为简单任务 · 选用 DeepSeek 官方（deepseek-v4-flash）']);
});

test('the live verdict line carries the persisted note key so a replay adopts it', () => {
  const fixture = noteFixture();
  const generation = fixture.controller.beginGeneration();
  fixture.controller.handleEvent(autoRoute({
    source: 'jev', code: 'jev_choice', tier: 't1', tierIndex: 0, tierCount: 2,
  }, { noteClientMsgId: 'auto-route-turn-9-1' }), generation);
  fixture.controller.handleEvent({
    type: 'message_admission_progress', stage: 'auto_provider_routing', state: 'waiting',
    message: '下一条', clientMsgId: 'c-jev-9',
  }, generation);
  fixture.controller.handleEvent(autoRoute({
    source: 'jev', code: 'jev_choice', tier: 't1', tierIndex: 0, tierCount: 2,
  }, { noteClientMsgId: 'auto-route-turn-10-1' }), generation);
  const keys = fixture.nodes().map(node => node.dataset.clientMsgId);
  assert.deepEqual(keys, ['auto-route-turn-9-1', 'auto-route-turn-10-1']);
});

test('smart auto-route formats Aux reason, judge model, local fallbacks, cache, and switches', () => {
  // 1) Aux 判定：含原因 + 判定模型（中英双语）
  const auxComplex = autoRoute({
    source: 'smart',
    evaluatorSource: 'aux',
    evaluatorModel: 'glm-5.3-flash',
    tier: 'complex',
    tierLabel: '复杂任务',
    evalReason: '排查多文件状态并修改 Rust',
    latencyMs: 320,
    cacheLocked: false,
  }, {
    providerName: 'Zhipu GLM',
    model: 'glm-5.4',
    tier: 'complex',
    preferredTier: 'complex',
  });
  assert.equal(
    eventApi.formatAutoRouteNote(auxComplex, zhT),
    '🧭 智能判定：复杂任务（排查多文件状态并修改 Rust）· 判定模型 glm-5.3-flash → Zhipu GLM（glm-5.4）',
  );
  assert.equal(
    eventApi.formatAutoRouteNote(auxComplex, dictT(EN)),
    '🧭 Smart route: complex task (排查多文件状态并修改 Rust) · Judge glm-5.3-flash → Zhipu GLM (glm-5.4)',
  );

  // 2) 各 tier 映射（simple/standard/frontier/自定义 tierLabel 回退）与安全清洗（去控制字符 + ≤60 字 + judge 校验）
  assert.equal(
    eventApi.formatAutoRouteNote(autoRoute({
      source: 'smart',
      evaluatorSource: 'aux',
      evaluatorModel: 'bad\nmodel',
      tier: 'frontier',
      evalReason: '架构\n\t设计\x07' + '字'.repeat(80),
    }, { providerName: 'OpenRouter', model: 'gpt-5.5', tier: 'frontier' }), zhT),
    `🧭 智能判定：高难前沿任务（架构 设计 ${'字'.repeat(54)}）→ OpenRouter（gpt-5.5）`,
    '非法控制字符的判定模型被隐藏，原因清洗控制字符并截断到 60 字以内',
  );
  assert.equal(
    eventApi.formatAutoRouteNote(autoRoute({
      source: 'smart',
      evaluatorSource: 'aux',
      evaluatorModel: 'm'.repeat(129),
      tier: 'custom_tier',
      tierLabel: '专项任务',
      evalReason: '长度超限判定模型不显示',
    }, { providerName: 'Zhipu GLM', model: null, tier: 'custom_tier' }), zhT),
    '🧭 智能判定：专项任务（长度超限判定模型不显示）→ Zhipu GLM',
  );

  // 3) local 与 local_fallback（aux_timeout / aux_unconfigured / 其他错误）
  assert.equal(
    eventApi.formatAutoRouteNote(autoRoute({
      source: 'smart',
      evaluatorSource: 'local',
      tier: 'standard',
    }, { providerName: 'Zhipu GLM', model: 'glm-5.4', tier: 'standard' }), zhT),
    '🧭 智能判定：标准任务（本地规则）→ Zhipu GLM（glm-5.4）',
  );
  assert.equal(
    eventApi.formatAutoRouteNote(autoRoute({
      source: 'smart',
      evaluatorSource: 'local_fallback',
      tier: 'simple',
      fallbackReason: 'aux_timeout',
    }, { providerName: 'DeepSeek', model: 'deepseek-v4-flash', tier: 'simple' }), zhT),
    '🧭 智能判定：简单任务（本地规则 · Aux 超时）→ DeepSeek（deepseek-v4-flash）',
  );
  assert.equal(
    eventApi.formatAutoRouteNote(autoRoute({
      source: 'smart',
      evaluatorSource: 'local_fallback',
      tier: 'standard',
      fallbackReason: 'aux_unconfigured',
    }, { providerName: 'DeepSeek', model: 'deepseek-v4-flash', tier: 'standard' }), dictT(EN)),
    '🧭 Smart route: standard task (local rules · Aux not configured) → DeepSeek (deepseek-v4-flash)',
  );
  assert.equal(
    eventApi.formatAutoRouteNote(autoRoute({
      source: 'smart',
      evaluatorSource: 'local_fallback',
      tier: 'complex',
      fallbackReason: 'aux_http_502',
    }, { providerName: 'Zhipu GLM', model: 'glm-5.4', tier: 'complex' }), zhT),
    '🧭 智能判定：复杂任务（本地规则 · Aux 不可用）→ Zhipu GLM（glm-5.4）',
  );

  // 4) smart_cached（保护 Prompt Cache 沿用上次线路）
  assert.equal(
    eventApi.formatAutoRouteNote(autoRoute({
      source: 'smart_cached',
      evaluatorSource: 'cache',
      cacheLocked: true,
    }, { providerName: 'Zhipu GLM', model: 'glm-5.4' }), zhT),
    '🧭 智能判定：沿用上次线路（保护缓存）→ Zhipu GLM（glm-5.4）',
  );
  assert.equal(
    eventApi.formatAutoRouteNote(autoRoute({
      source: 'smart_cached',
      evaluatorSource: 'cache',
      cacheLocked: true,
    }, { providerName: 'Zhipu GLM', model: 'glm-5.4' }), dictT(EN)),
    '🧭 Smart route: reusing cached line (Prompt Cache) → Zhipu GLM (glm-5.4)',
  );

  // 5) smart_switch（routePhase: switched）
  assert.equal(
    eventApi.formatAutoRouteNote(autoRoute({
      source: 'smart_switch',
      evaluatorSource: 'failover',
      reasonCode: 'failover_http_4xx',
      prevProviderName: 'Bad Provider',
    }, { routePhase: 'switched', providerName: 'Zhipu GLM', model: 'glm-5.4' }), zhT),
    '🧭 智能切线：Bad Provider 不可用，自动切换 → Zhipu GLM（glm-5.4）',
  );
  assert.equal(
    eventApi.formatAutoRouteNote(autoRoute({
      source: 'smart_switch',
      evaluatorSource: 'failover',
      evalReason: '原线路触发 429 限流',
      prevProviderName: 'Bad Provider',
    }, { routePhase: 'switched', providerName: 'Zhipu GLM', model: 'glm-5.4' }), zhT),
    '🧭 智能切线：原线路触发 429 限流 → Zhipu GLM（glm-5.4）',
  );
  assert.equal(
    eventApi.formatAutoRouteNote(autoRoute({
      source: 'smart_switch',
      evaluatorSource: 'failover',
    }, { routePhase: 'switched', providerName: 'Zhipu GLM', model: 'glm-5.4' }), dictT(EN)),
    '🧭 Smart switch: previous line failed, auto-switched → Zhipu GLM (glm-5.4)',
  );
});

test('smart verdict rewrites the live judging line in place with noteClientMsgId and handles switched failover', () => {
  const fixture = noteFixture();
  const generation = fixture.controller.beginGeneration();
  fixture.controller.handleEvent({
    type: 'message_admission_progress', stage: 'auto_provider_routing', state: 'waiting',
    reason: 'auto_provider_routing_pending', message: '排查 Rust 状态机', clientMsgId: 'c-smart-1',
  }, generation);
  assert.deepEqual(fixture.notes(), ['🧭 Jev 正在判断这条消息的难度…']);

  fixture.controller.handleEvent(autoRoute({
    source: 'smart',
    evaluatorSource: 'aux',
    evaluatorModel: 'glm-5.3-flash',
    tier: 'complex',
    evalReason: '排查多文件状态并修改 Rust',
  }, {
    providerName: 'Zhipu GLM',
    model: 'glm-5.4',
    tier: 'complex',
    preferredTier: 'complex',
    noteClientMsgId: 'auto-route-turn-smart-1',
  }), generation);

  assert.deepEqual(fixture.notes(), [
    '🧭 智能判定：复杂任务（排查多文件状态并修改 Rust）· 判定模型 glm-5.3-flash → Zhipu GLM（glm-5.4）',
  ]);
  assert.equal(fixture.nodes()[0].dataset.clientMsgId, 'auto-route-turn-smart-1');

  // 随后发生故障切线（routePhase: 'switched'）：追加切线提示并携带自己的 noteClientMsgId
  fixture.controller.handleEvent(autoRoute({
    source: 'smart_switch',
    evaluatorSource: 'failover',
    reasonCode: 'failover_http_4xx',
    prevProviderName: 'Zhipu GLM',
  }, {
    routePhase: 'switched',
    providerName: 'Backup GLM',
    model: 'glm-5.4-air',
    noteClientMsgId: 'auto-route-turn-smart-2',
  }), generation);

  assert.deepEqual(fixture.notes(), [
    '🧭 智能判定：复杂任务（排查多文件状态并修改 Rust）· 判定模型 glm-5.3-flash → Zhipu GLM（glm-5.4）',
    '🧭 智能切线：Zhipu GLM 不可用，自动切换 → Backup GLM（glm-5.4-air）',
  ]);
  assert.deepEqual(
    fixture.nodes().map(node => node.dataset.clientMsgId),
    ['auto-route-turn-smart-1', 'auto-route-turn-smart-2'],
  );
});

test('Auto init frames name the line that last answered, not the first candidate', () => {
  const fixture = controllerFixture();
  const generation = fixture.controller.beginGeneration();
  fixture.controller.handleEvent({
    type: 'system', subtype: 'init', session_id: 'task-auto-1234', is_streaming: false, cli: 'codex',
    model: 'gpt-5.5', providerRouteProtocolVersion: 1, providerRoute: null,
    providerId: 'deepseek', providerName: 'DeepSeek',
    providerSelection: { mode: 'auto', protocol: 'openai_responses' },
    autoProvider: { providerId: 'deepseek', providerName: 'DeepSeek', model: 'deepseek-v4-flash' },
  }, generation);
  assert.equal(fixture.state.activeProviderId, 'deepseek');
  assert.equal(fixture.state.activeProviderName, 'DeepSeek');
  assert.equal(fixture.state.activeProviderModel, 'deepseek-v4-flash');
  assert.deepEqual(fixture.calls.find(call => call[0] === 'system'),
    ['system', 'Session: task-aut... | codex | deepseek-v4-flash']);
});

test('Command Code 原生工具事件实时显示日志并完成', () => {
  const fixture = controllerFixture();
  fixture.state.currentCli = 'commandcode';
  const generation = fixture.controller.beginGeneration();
  fixture.controller.handleEvent({type:'assistant',message:{content:[{type:'tool_use',id:'command-tool',name:'read_file',input:{file_path:'hosts.fixture'}}]}},generation);
  assert.equal(fixture.tools.length,1);
  fixture.controller.handleEvent({type:'user',message:{content:[{type:'tool_result',tool_use_id:'command-tool',content:'127.0.0.1 localhost'}]}},generation);
  assert.ok(Number.isFinite(fixture.state.currentToolCards.get('id:command-tool').endedAt));
});

test('cli_switched announces an inherited sub-agent route change in plain words', () => {
  const fixture = controllerFixture();
  const generation = fixture.controller.beginGeneration();
  const base = { type: 'cli_switched', cli: 'codex', fromCli: 'claude', handoffId: 'h1', reusedTarget: false };
  const systemTexts = () => fixture.calls
    .filter(call => Array.isArray(call) && call[0] === 'system').map(call => call[1]);

  // 继承路由被清（目标家族无默认）：必须明说计费线路变了，不再沉默。
  fixture.controller.handleEvent({ ...base, subagentChange: {
    family: 'codex', from: { providerId: 'p1', model: 'opus', name: 'DeepSeek Flash' }, to: null,
  } }, generation);
  assert.ok(systemTexts().some(text => /子 agent 线路已随之清除/.test(text) && /Codex 家族没有默认/.test(text)),
    `清除提示缺失：${JSON.stringify(systemTexts())}`);

  // 换成目标家族默认：带线路名与模型。
  fixture.calls.length = 0;
  fixture.controller.handleEvent({ ...base, subagentChange: {
    family: 'codex', from: { providerId: 'p1', model: 'opus' },
    to: { providerId: 'p2', model: 'deepseek-v4-flash', name: 'DeepSeek' },
  } }, generation);
  assert.ok(systemTexts().some(text => /子 agent 线路已改为 DeepSeek · deepseek-v4-flash（Codex 家族默认）/.test(text)),
    `换线提示缺失：${JSON.stringify(systemTexts())}`);

  // 从无到有：原随主，切过去后应用家族默认。
  fixture.calls.length = 0;
  fixture.controller.handleEvent({ ...base, subagentChange: {
    family: 'codex', from: null, to: { providerId: 'p2', model: 'm2', name: 'DeepSeek' },
  } }, generation);
  assert.ok(systemTexts().some(text => /子 agent 线路已应用 Codex 家族默认：DeepSeek · m2/.test(text)),
    `应用提示缺失：${JSON.stringify(systemTexts())}`);

  // 没有 subagentChange（路由没变或旧服务端）：只剩切换本身那一条，不多话。
  fixture.calls.length = 0;
  fixture.controller.handleEvent(base, generation);
  assert.equal(systemTexts().length, 1);
});

test('反重力工具摘要支持 PascalCase 字段，重连 adoptStreamingBubble 会恢复运行中工具与步骤进度', () => {
  const fixture = controllerFixture();
  const generation = fixture.controller.beginGeneration();
  fixture.content.classList.add('streaming-dot');
  fixture.controller.handleEvent({ type: 'stream_event', event: { type: 'message_start' } }, generation);

  // Live agy run_command with PascalCase CommandLine + toolSummary
  fixture.controller.handleEvent({
    type: 'assistant',
    message: {
      content: [{
        type: 'tool_use', id: 'agy_step_10', name: 'run_command',
        input: { CommandLine: 'cargo test -- agy', toolSummary: '编译并跑 agy 测试' },
      }],
    },
  }, generation);
  const status = fixture.bubble.querySelectorAll('.msg-stream-tail-status')[0];
  assert.equal(status.textContent, 'run_command · 编译并跑 agy 测试');

  // Reconnect adoption restores running tool status and update_steps progress
  const reconnect = controllerFixture();
  reconnect.state.currentToolCards = new Map([
    ['history:s1', {
      id: 's1', name: 'update_steps', endedAt: 1000,
      inputJson: JSON.stringify({ steps: [{ title: '步骤一', status: 'done' }, { title: '步骤二', status: 'in_progress' }] }),
      card: { classList: { contains: () => false } },
    }],
    ['history:s2', {
      id: 's2', name: 'run_command', endedAt: null,
      inputJson: JSON.stringify({ CommandLine: 'npm run build:rust', toolSummary: '构建 Rust' }),
      card: { classList: { contains: cls => cls === 'tool-running' } },
    }],
  ]);
  reconnect.controller.adoptStreamingBubble(reconnect.bubble);
  const adoptedStatus = reconnect.bubble.querySelectorAll('.msg-stream-tail-status')[0];
  assert.equal(adoptedStatus.textContent, 'run_command · 构建 Rust', '重连后蓝点旁应立即恢复正在运行的工具');
  const adoptedStepsCall = reconnect.calls.find(c => Array.isArray(c) && c[0] === 'steps-progress');
  assert.equal(adoptedStepsCall?.[1]?.length, 2, '重连后应恢复最新 update_steps 进度清单');

  // Finishing with text removes temporary live steps panel
  fixture.state.currentTextContent = '已完成';
  fixture.controller.finishStreaming();
  assert.ok(fixture.calls.some(c => Array.isArray(c) && c[0] === 'steps-remove'));
});

test('system init 先同步 cliAccounts.agy 再切 CLI，且 agyDefaultChanged 触发全局默认额度刷新', () => {
  const order = [];
  const prevRateLimit = global.MultiCCChatRateLimit;
  global.MultiCCChatRateLimit = {
    setAgyAccountId(id) { order.push(['agy-account', id]); },
    onAgyGlobalAccountChanged() { order.push(['agy-global-changed']); },
    refreshProviderLimit() {},
  };
  try {
    const fixture = controllerFixture({
      applyCliUi(cli) { order.push(['apply-cli', cli]); },
      loadSessionModel() { order.push(['load-session-model']); },
    });
    const generation = fixture.controller.beginGeneration();
    fixture.controller.handleEvent({
      type: 'system',
      subtype: 'init',
      session_id: 's-agy',
      cli: 'agy',
      is_streaming: false,
      cliAccounts: { agy: '008c8b7ced2cdeb9' },
    }, generation);
    assert.deepEqual(order.slice(0, 2), [
      ['agy-account', '008c8b7ced2cdeb9'],
      ['apply-cli', 'agy'],
    ]);

    order.length = 0;
    fixture.controller.handleEvent({
      type: 'session_configuration_applied',
      sessionId: 's-agy',
      agyDefaultChanged: true,
    }, generation);
    assert.deepEqual(order, [
      ['agy-global-changed'],
      ['load-session-model'],
    ]);
  } finally {
    if (prevRateLimit === undefined) delete global.MultiCCChatRateLimit;
    else global.MultiCCChatRateLimit = prevRateLimit;
  }
});

test('failover routePhase=switched 丢弃上一失败 attempt 的未落盘临时气泡，新 attempt 干净渲染', () => {
  const fixture = controllerFixture();
  const generation = fixture.controller.beginGeneration();
  const baseRoute = {
    version: 1,
    providerRouteScope: 'attempt',
    runtimeEpoch: 'epoch-1',
    turnId: 'turn-cb-1',
    decisionId: 'turn-cb-1',
  };

  fixture.controller.handleEvent({
    type: 'system',
    subtype: 'init',
    session_id: 's-cb',
    cli: 'codebuddy',
    is_streaming: true,
    providerRouteProtocolVersion: 1,
  }, generation);
  fixture.controller.handleEvent({
    ...baseRoute,
    type: 'provider_route_event',
    routePhase: 'selected',
    routeAttemptId: 'att-1',
    routeGeneration: 1,
    attemptNo: 1,
    providerId: 'codebuddy-native:codebuddy',
    providerName: 'WorkBuddy',
    providerRevision: 'rev-1',
    model: 'deepseek-v4.1-flash',
    replayFence: 'none',
  }, generation);
  fixture.controller.handleEvent({
    ...baseRoute,
    type: 'assistant',
    routeAttemptId: 'att-1',
    routeGeneration: 1,
    attemptNo: 1,
    providerId: 'codebuddy-native:codebuddy',
    providerRevision: 'rev-1',
    message: { content: [{ type: 'text', text: '429 额度已用尽，请购买加量包' }] },
  }, generation);

  const attempt1Bubble = fixture.state.currentMsgEl;
  assert.ok(attempt1Bubble, 'attempt 1 opened a live bubble');
  fixture.messages.appendChild(attempt1Bubble);
  assert.equal(fixture.state.currentTextContent, '429 额度已用尽，请购买加量包');

  // Failover switches to attempt 2: uncommitted attempt 1 bubble must be discarded.
  fixture.controller.handleEvent({
    ...baseRoute,
    type: 'provider_route_event',
    routePhase: 'switched',
    routeAttemptId: 'att-2',
    routeGeneration: 2,
    attemptNo: 2,
    providerId: 'good-prov',
    providerName: 'Claude Backup',
    providerRevision: 'rev-2',
    model: 'claude-sonnet',
    replayFence: 'none',
  }, generation);

  assert.equal(fixture.state.currentMsgEl, null);
  assert.equal(fixture.state.currentTextContent, '');
  assert.ok(!fixture.messages.children.includes(attempt1Bubble), 'attempt 1 error echo bubble must be removed from DOM');

  // Attempt 2 renders cleanly in a fresh bubble.
  fixture.controller.handleEvent({
    ...baseRoute,
    type: 'assistant',
    routeAttemptId: 'att-2',
    routeGeneration: 2,
    attemptNo: 2,
    providerId: 'good-prov',
    providerRevision: 'rev-2',
    message: { content: [{ type: 'text', text: '已改成每 3 小时清理一次。' }] },
  }, generation);
  assert.ok(fixture.state.currentMsgEl);
  assert.equal(fixture.state.currentTextContent, '已改成每 3 小时清理一次。');
});

test('终局错误 result 带 replayFence=none 时丢弃未落盘错误回显气泡，visible_output 时保留真实部分输出', () => {
  // 1) replayFence=none -> discard echoed error bubble
  const f1 = controllerFixture();
  const g1 = f1.controller.beginGeneration();
  f1.controller.handleEvent({
    type: 'assistant',
    message: { content: [{ type: 'text', text: '429 额度已用尽' }] },
  }, g1);
  const echoBubble = f1.state.currentMsgEl;
  assert.ok(echoBubble);
  f1.messages.appendChild(echoBubble);
  f1.controller.handleEvent({
    type: 'result',
    is_error: true,
    replayFence: 'none',
    errors: ['429 额度已用尽'],
  }, g1);
  assert.ok(!f1.messages.children.includes(echoBubble), 'echoed error bubble must be removed on replayFence=none');

  // 2) replayFence=visible_output -> keep real partial bubble
  const f2 = controllerFixture();
  const g2 = f2.controller.beginGeneration();
  f2.controller.handleEvent({
    type: 'assistant',
    message: { content: [{ type: 'text', text: '先检查一下定时任务配置。' }] },
  }, g2);
  const partialBubble = f2.state.currentMsgEl;
  assert.ok(partialBubble);
  f2.messages.appendChild(partialBubble);
  f2.controller.handleEvent({
    type: 'result',
    is_error: true,
    replayFence: 'visible_output',
    errors: ['429 额度已用尽'],
  }, g2);
  assert.ok(f2.messages.children.includes(partialBubble), 'real partial output bubble must be kept on replayFence=visible_output');
});

test('纯文本流式回合（如 Antigravity 无工具无 thinking）首帧 content_block_delta 自动建气泡并完成落库与统计渲染', () => {
  const rendered = [];
  const contextUpdates = [];
  const fixture = controllerFixture({
    renderCurrentText(final = false) {
      assert.ok(fixture.state.currentMsgEl, 'renderCurrentText must have a live assistant bubble');
      rendered.push({ text: fixture.state.currentTextContent, final });
    },
    updateContextBar(usage) {
      contextUpdates.push(usage);
    },
  });
  const generation = fixture.controller.beginGeneration();

  fixture.controller.handleEvent({
    type: 'system',
    subtype: 'init',
    session_id: 's-agy',
    cli: 'agy',
    is_streaming: false,
  }, generation);
  fixture.controller.handleEvent({ type: 'stream_start', turnId: 'turn-agy-1' }, generation);
  assert.equal(fixture.state.currentMsgEl, null);
  assert.ok(fixture.messages.querySelector('.thinking-bubble'), 'stream_start shows thinking placeholder');

  fixture.controller.handleEvent({
    type: 'stream_event',
    event: { type: 'content_block_delta', index: 0, delta: { type: 'text_delta', text: '第一段' } },
  }, generation);
  assert.equal(fixture.state.currentMsgEl, fixture.bubble, 'first text_delta must create live assistant bubble without message_start');
  assert.equal(fixture.calls.filter(call => call === 'create-bubble').length, 1);
  assert.equal(fixture.messages.querySelector('.thinking-bubble'), null, 'text_delta hides thinking placeholder');

  fixture.controller.handleEvent({
    type: 'stream_event',
    event: { type: 'content_block_delta', index: 0, delta: { type: 'text_delta', text: '，第二段。' } },
  }, generation);
  assert.equal(fixture.calls.filter(call => call === 'create-bubble').length, 1, 'subsequent deltas reuse the same bubble');
  assert.equal(fixture.state.currentTextContent, '第一段，第二段。');

  fixture.controller.handleEvent({
    type: 'chat_msg_meta',
    id: 'm_agy_1',
    role: 'assistant',
    ts: 1796701741375,
  }, generation);
  assert.deepEqual(fixture.calls.find(call => Array.isArray(call) && call[0] === 'tag'), ['tag', 'assistant', 'm_agy_1']);

  const usage = { input_tokens: 2552, output_tokens: 2940, cache_read_input_tokens: 134465, context_tokens: 137017 };
  fixture.controller.handleEvent({
    type: 'result',
    usage,
    durationMs: 44344,
    modelAttribution: { cli: 'agy', providerId: 'agy-native:agy', providerName: 'Antigravity', model: null },
  }, generation);
  fixture.controller.handleEvent({ type: 'stream_end' }, generation);

  assert.deepEqual(rendered.at(-1), { text: '第一段，第二段。', final: true });
  assert.ok(fixture.bubble.querySelector('.msg-usage'), 'result attaches usage line to the created bubble');
  assert.ok(fixture.bubble.querySelector('.msg-timing'), 'result attaches timing line to the created bubble');
  assert.ok(fixture.bubble.querySelector('.msg-model-attribution'), 'result attaches model attribution to the created bubble');
  assert.deepEqual(contextUpdates, [usage]);
  assert.equal(fixture.state.isStreaming, false);
});

test('reasoning 思考卡后接 content_block_delta 文本复用同一气泡并收起思考卡', () => {
  const rendered = [];
  const fixture = controllerFixture({
    renderCurrentText(final = false) {
      rendered.push({ text: fixture.state.currentTextContent, final });
    },
  });
  const generation = fixture.controller.beginGeneration();

  fixture.controller.handleEvent({ type: 'stream_start', turnId: 'turn-agy-2' }, generation);
  fixture.controller.handleEvent({
    type: 'reasoning',
    id: 'agy_think_1',
    text: '正在分析缓存命中率',
    snapshot: true,
  }, generation);
  const thinkingTool = fixture.state.currentToolCards.get('id:agy_think_1');
  assert.ok(thinkingTool, 'reasoning creates a Thinking tool card');
  assert.equal(thinkingTool.endedAt, undefined);

  fixture.controller.handleEvent({
    type: 'stream_event',
    event: { type: 'content_block_delta', index: 0, delta: { type: 'text_delta', text: '不会伤害缓存。' } },
  }, generation);

  assert.equal(fixture.calls.filter(call => call === 'create-bubble').length, 1, 'reuses the bubble opened by reasoning');
  assert.ok(Number.isFinite(thinkingTool.endedAt), 'text_delta settles open Thinking card');
  assert.deepEqual(rendered, [{ text: '不会伤害缓存。', final: false }]);
});

test('FIFO 自动接续广播 claimed/started 时补画用户气泡且不被队列面板误删', () => {
  const fixture = controllerFixture();
  const generation = fixture.controller.beginGeneration();

  // 1) Message enters FIFO while previous turn is running -> dock shows it.
  fixture.controller.handleEvent({
    type: 'session_queue',
    event: 'queued',
    queued: true,
    state: 'running',
    entryId: 'entry-fifo-2',
    clientMsgId: 'client-fifo-2',
    message: '多问一句。这是 agy 特有的 bug 吗',
    items: [{ entryId: 'entry-fifo-2', position: 1, clientMsgId: 'client-fifo-2', text: '多问一句。这是 agy 特有的 bug 吗' }],
  }, generation);
  assert.equal(fixture.calls.filter(c => Array.isArray(c) && c[0] === 'user').length, 0, 'queued:true does not draw a user bubble yet');

  // 2) Turn 1 ends and scheduler claims + starts the FIFO head -> user bubble is promoted once
  //    and the dock drops entry-fifo-2 even if a stale items copy still listed it.
  fixture.controller.handleEvent({
    type: 'session_queue',
    event: 'claimed',
    state: 'starting',
    entryId: 'entry-fifo-2',
    clientMsgId: 'client-fifo-2',
    message: '多问一句。这是 agy 特有的 bug 吗',
    active: { entryId: 'entry-fifo-2', clientMsgId: 'client-fifo-2', text: '多问一句。这是 agy 特有的 bug 吗', startedAt: null },
    items: [],
  }, generation);
  assert.deepEqual(
    fixture.calls.filter(c => Array.isArray(c) && c[0] === 'user'),
    [['user', '多问一句。这是 agy 特有的 bug 吗', 'client-fifo-2']],
  );

  fixture.controller.handleEvent({
    type: 'session_queue',
    event: 'started',
    state: 'running',
    entryId: 'entry-fifo-2',
    clientMsgId: 'client-fifo-2',
    message: '多问一句。这是 agy 特有的 bug 吗',
    active: { entryId: 'entry-fifo-2', startedAt: Date.now() },
    items: [{ entryId: 'entry-fifo-2', position: 1, clientMsgId: 'client-fifo-2', text: '多问一句。这是 agy 特有的 bug 吗' }],
  }, generation);
  assert.equal(
    fixture.calls.filter(c => Array.isArray(c) && c[0] === 'user').length,
    1,
    'started does not duplicate the user bubble',
  );
  assert.ok(
    !fixture.calls.some(call => Array.isArray(call) && call[0] === 'user-removed' && call[1] === 'client-fifo-2'),
    'started entry must never be removed as queued',
  );
  assert.ok(
    fixture.messages.children.some(child => child?.dataset?.clientMsgId === 'client-fifo-2')
      || fixture.calls.some(call => Array.isArray(call) && call[0] === 'user' && call[2] === 'client-fifo-2'),
    'promoted user bubble stays present',
  );
  const queueRenders = fixture.calls.filter(call => Array.isArray(call) && call[0] === 'queue');
  assert.deepEqual(queueRenders.at(-1)[1], [], 'dock excludes the started entry');
});

test('writer_stop_unverified 提示展示中文说明、去重，并在自愈/新轮开始后自动移除', () => {
  const doctorCalls = [];
  const fixture = controllerFixture({
    addSystemMsg(text) {
      const node = new FakeElement('div');
      node.textContent = text;
      fixture.messages.appendChild(node);
      return node;
    },
    offerDoctor(node) { doctorCalls.push(node); },
  });
  const gen = fixture.controller.beginGeneration();
  const fenceNodes = () => fixture.messages.children.filter(n => n.dataset?.writerFence === '1');
  const fenceEvt = { type: 'error', code: 'writer_stop_unverified', error: 'The prior turn still owns its writer' };

  fixture.controller.handleEvent(fenceEvt, gen);
  assert.equal(fenceNodes().length, 1);
  assert.ok(fenceNodes()[0].textContent.includes('上一轮写锁尚未释放') && fenceNodes()[0].textContent.includes('The prior turn still owns its writer'));
  assert.equal(doctorCalls.length, 1);

  fixture.controller.handleEvent(fenceEvt, gen);
  assert.equal(fenceNodes().length, 1, 'duplicate writer_stop_unverified notices are deduped');

  fixture.controller.handleEvent({ type: 'stream_end' }, gen);
  assert.equal(fenceNodes().length, 0, 'stream_end removes healed writer_stop_unverified notice');

  fixture.controller.handleEvent(fenceEvt, gen);
  assert.equal(fenceNodes().length, 1);
  fixture.controller.handleEvent({ type: 'stream_start' }, gen);
  assert.equal(fenceNodes().length, 0, 'stream_start removes stale writer_stop_unverified notice');

  fixture.controller.handleEvent({ type: 'error', code: 'chat_provider_error', error: 'upstream 500' }, gen);
  fixture.controller.handleEvent({ type: 'stream_end' }, gen);
  assert.equal(fixture.messages.children.filter(n => n.textContent === 'Error: upstream 500').length, 1);
});

test('新任务首轮刚启动就进入会话：无 streamingTail 的 chat_history 不得把 isStreaming 和中止按钮清掉', () => {
  const vm = require('vm');
  const { createTurnLifecycle } = require('../public/chat-turn-lifecycle');
  const historyStoreApi = require('../public/chat-history-store');
  const chatSource = fs.readFileSync(path.join(ROOT, 'public/chat.js'), 'utf8');
  const fnStart = chatSource.indexOf('function applyHistoryPlan(plan) {');
  const fnEnd = chatSource.indexOf('/* ── Thinking bubble ── */', fnStart);
  assert.ok(fnStart > 0 && fnEnd > fnStart, 'applyHistoryPlan function boundary must exist in public/chat.js');
  const applyHistoryPlanSrc = chatSource.slice(fnStart, fnEnd);

  const turnLifecycle = createTurnLifecycle();
  let cancelShown = false;
  let titleAnimating = false;
  let fixture = null;
  function syncTurnMirror() {
    fixture.state.isStreaming = turnLifecycle.isStreaming();
    fixture.state.pendingCancel = turnLifecycle.pendingCancel();
  }
  function applyTurnEffects(transition) {
    syncTurnMirror();
    if (!transition) return;
    const { effects } = transition;
    if (effects.thinking === 'show') fixture.liveUi.showThinking();
    else if (effects.thinking === 'hide') fixture.liveUi.hideThinking();
    if (effects.title === 'start') titleAnimating = true;
    else if (effects.title === 'stop') titleAnimating = false;
    if (effects.updateUI) cancelShown = turnLifecycle.isStreaming();
  }
  const sandbox = {
    Map,
    setTimeout: () => 0,
    autofillHistory() {},
    updateContextBar() {},
    forceScrollToBottom() {},
    scrollToBottom() {},
    chatMessageFocus: { shouldHoldBottom: () => false },
    chatScrollController: { isPinnedAway: () => false },
    chatHistoryView: {
      applyPlan(plan) {
        for (const op of plan.operations || []) {
          const node = new FakeElement('div');
          node.className = `msg ${op.message?.role || 'user'}`;
          node.dataset.msgId = op.id || '';
          node.textContent = op.message?.content || '';
          fixture.messages.appendChild(node);
        }
        return { currentElement: null, lastUserElement: null, streamingTail: null };
      },
    },
    turnLifecycle,
    applyTurnEffects,
    chatEventController: null,
    chatEventState: { lastFinishedText: '' },
    _lastUserBubble: null,
    _sessionTokens: { input: 0, output: 0 },
    _turnUsage: null,
    _contextTrace: null,
    _requestUsage: null,
  };
  Object.defineProperties(sandbox, {
    currentMsgEl: { get: () => fixture.state.currentMsgEl, set: v => { fixture.state.currentMsgEl = v; } },
    currentTextContent: { get: () => fixture.state.currentTextContent, set: v => { fixture.state.currentTextContent = v; } },
    currentToolCards: { get: () => fixture.state.currentToolCards, set: v => { fixture.state.currentToolCards = v; } },
  });
  vm.createContext(sandbox);
  vm.runInContext(applyHistoryPlanSrc, sandbox);

  fixture = controllerFixture({
    applyHistoryPlan: plan => sandbox.applyHistoryPlan(plan),
    onTurnStateChange: syncTurnMirror,
    startTitleAnimation: () => { titleAnimating = true; },
    stopTitleAnimation: () => { titleAnimating = false; },
    updateUI: () => { syncTurnMirror(); cancelShown = turnLifecycle.isStreaming(); },
  });
  // Share the exact same turnLifecycle instance with the controller, mirroring chat.js.
  const sharedController = eventApi.createEventController({
    state: fixture.state,
    turnLifecycle,
    liveUi: fixture.liveUi,
    historyStore: historyStoreApi.createHistoryStore({ pageSize: 5 }),
    historyView: {
      visibleIds: () => [],
      createAssistantBubble: () => fixture.bubble,
      createToolCard: (name, id) => ({ name, id }),
      appendToolCard() {},
      updateToolInput() {},
      addToolResult() {},
      renderTurnProgress() {},
      refreshToolSummary() {},
      settleTurnProgress() {},
    },
    host: {
      translate: key => (key === 'admissionProcessing' ? '正在处理…' : key),
      applyHistoryPlan: plan => sandbox.applyHistoryPlan(plan),
      onTurnStateChange: syncTurnMirror,
      startTitleAnimation: () => { titleAnimating = true; },
      stopTitleAnimation: () => { titleAnimating = false; },
      updateUI: () => { syncTurnMirror(); cancelShown = turnLifecycle.isStreaming(); },
      renderCurrentText() {},
      maybeScrollToBottom() {},
    },
  });
  sandbox.chatEventController = sharedController;
  const gen = sharedController.beginGeneration();

  // 1) 刚建好新任务并立刻切进去：首帧 system/init 报告 is_streaming=true（如 agy 车道），
  //    此时模型还没吐出正文/工具/进度，紧接着的 chat_history 只有首条用户消息、没有 streamingTail。
  sharedController.handleEvent({
    type: 'system',
    subtype: 'init',
    session_id: 'task-new-1',
    cli: 'agy',
    is_streaming: true,
    turnId: 'turn-1',
  }, gen);
  assert.equal(turnLifecycle.phase(), 'running_waiting');
  assert.equal(fixture.state.isStreaming, true);
  assert.equal(cancelShown, true);
  assert.equal(titleAnimating, true);

  sharedController.handleEvent({
    type: 'chat_history',
    messages: [{ id: 'm1', role: 'user', content: '分析个人知识库里的视频' }],
    hasMore: false,
  }, gen);

  assert.equal(turnLifecycle.phase(), 'running_waiting');
  assert.equal(fixture.state.isStreaming, true, 'chat_history without streamingTail must not clear isStreaming when system/init is streaming');
  assert.equal(cancelShown, true, '#cancel-btn must remain visible');
  assert.equal(titleAnimating, true, 'title animation must stay active');
  const thinking = fixture.liveUi.getThinkingElement();
  assert.ok(thinking, 'thinking placeholder stays visible while waiting for first output');
  assert.equal(thinking.querySelector('.thinking-label').textContent, '正在处理…', 'localized thinking label is preserved');
  assert.equal(fixture.messages.children[fixture.messages.children.length - 1], thinking, 'thinking placeholder stays at bottom after history append');

  // 2) 后续非 Claude 车道（如 agy）直接发 turn_progress + assistant（无 message_start），
  //    状态机从 running_waiting 转入 running_streaming，整个执行过程中止按钮持续可见。
  sharedController.handleEvent({
    type: 'turn_progress',
    turnId: 'turn-1',
    stageLabel: '正在整理输出',
    activeSummary: '第 4 步',
  }, gen);
  assert.equal(turnLifecycle.phase(), 'running_streaming');
  sharedController.handleEvent({
    type: 'assistant',
    turnId: 'turn-1',
    message: { content: [{ type: 'text', text: '我会先定位知识库里的视频条目。' }] },
  }, gen);
  assert.equal(fixture.state.isStreaming, true);
  assert.equal(cancelShown, true);

  sharedController.handleEvent({ type: 'result', turnId: 'turn-1', durationMs: 1200 }, gen);
  sharedController.handleEvent({ type: 'stream_end', turnId: 'turn-1' }, gen);
  assert.equal(turnLifecycle.phase(), 'idle');
  assert.equal(fixture.state.isStreaming, false);
  assert.equal(cancelShown, false);
  assert.equal(titleAnimating, false);

  // 3) 断线期间已结束的重连：system/init(is_streaming=false) 先于 chat_history 到来，
  //    会先把生命周期置 idle，随后 chat_history 走空闲收尾分支。
  turnLifecycle.beginTurn({ source: 'stream_start', turnId: 'turn-2' });
  syncTurnMirror();
  cancelShown = true;
  titleAnimating = true;
  sharedController.handleEvent({
    type: 'system',
    subtype: 'init',
    session_id: 'task-new-1',
    cli: 'agy',
    is_streaming: false,
  }, gen);
  sharedController.handleEvent({
    type: 'chat_history',
    messages: [
      { id: 'm1', role: 'user', content: '分析个人知识库里的视频' },
      { id: 'm2', role: 'assistant', content: '已完成分析报告。' },
    ],
    hasMore: false,
  }, gen);
  assert.equal(turnLifecycle.phase(), 'idle');
  assert.equal(fixture.state.isStreaming, false);
  assert.equal(cancelShown, false);
  assert.equal(titleAnimating, false);
  assert.equal(fixture.liveUi.getThinkingElement(), null);
});

test('showThinking 无参重调保留已有阶段文案，并在 clearMessages 断链后重新挂回列表底部', () => {
  const fixture = controllerFixture();
  fixture.liveUi.showThinking('正在处理…');
  const thinking = fixture.liveUi.getThinkingElement();
  assert.ok(thinking);

  // 模拟 refreshShellHistoryOnce 的 clearMessages + 追加新消息
  fixture.messages.replaceChildren();
  const userNode = new FakeElement('div');
  userNode.className = 'msg user';
  fixture.messages.appendChild(userNode);

  fixture.liveUi.showThinking();
  assert.equal(fixture.liveUi.getThinkingElement(), thinking);
  assert.equal(thinking.querySelector('.thinking-label').textContent, '正在处理…');
  assert.equal(thinking.parentNode, fixture.messages);
  assert.equal(fixture.messages.children[fixture.messages.children.length - 1], thinking);
});

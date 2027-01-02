'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const turnProgress = require('../public/chat-turn-progress.js');
const historyViewModule = require('../public/chat-history-view.js');
const eventControllerModule = require('../public/chat-event-controller.js');

function makeNode(tag, documentRef) {
  const classes = new Set();
  const children = [];
  const node = {
    tagName: tag.toUpperCase(),
    children,
    childNodes: children,
    parentNode: null,
    dataset: {},
    style: {},
    title: '',
    scrollTop: 0,
    scrollHeight: 120,
    _text: '',
    get textContent() {
      if (children.length) return children.map(c => c.textContent).join('');
      return this._text;
    },
    set textContent(v) {
      this._text = String(v == null ? '' : v);
      children.length = 0;
    },
    get className() {
      return Array.from(classes).join(' ');
    },
    set className(v) {
      classes.clear();
      for (const token of String(v || '').split(/\s+/).filter(Boolean)) classes.add(token);
    },
    classList: {
      add(...names) { for (const n of names) classes.add(n); },
      remove(...names) { for (const n of names) classes.delete(n); },
      contains(name) { return classes.has(name); },
      toggle(name, force) {
        if (force === true) classes.add(name);
        else if (force === false) classes.delete(name);
        else if (classes.has(name)) classes.delete(name);
        else classes.add(name);
      },
    },
    appendChild(child) {
      if (child.parentNode && child.parentNode !== node) child.remove();
      child.parentNode = node;
      children.push(child);
      return child;
    },
    insertBefore(child, ref) {
      if (child.parentNode && child.parentNode !== node) child.remove();
      child.parentNode = node;
      const idx = ref ? children.indexOf(ref) : -1;
      if (idx >= 0) children.splice(idx, 0, child);
      else children.push(child);
      return child;
    },
    replaceChildren(...items) {
      for (const c of children) c.parentNode = null;
      children.length = 0;
      for (const item of items) node.appendChild(item);
    },
    remove() {
      if (!node.parentNode) return;
      const list = node.parentNode.children;
      const idx = list.indexOf(node);
      if (idx >= 0) list.splice(idx, 1);
      node.parentNode = null;
    },
    replaceWith(next) {
      if (!node.parentNode) return;
      const list = node.parentNode.children;
      const idx = list.indexOf(node);
      if (idx >= 0) {
        next.parentNode = node.parentNode;
        list.splice(idx, 1, next);
      }
      node.parentNode = null;
    },
    querySelector(sel) {
      return node.querySelectorAll(sel)[0] || null;
    },
    querySelectorAll(sel) {
      const cls = sel.startsWith('.') ? sel.slice(1) : null;
      const out = [];
      const visit = cur => {
        for (const c of cur.children) {
          if (cls && c.classList.contains(cls)) out.push(c);
          visit(c);
        }
      };
      visit(node);
      return out;
    },
    ownerDocument: documentRef,
  };
  return node;
}

function makeDoc() {
  const doc = {
    createElement(tag) { return makeNode(tag, doc); },
  };
  return doc;
}

test('turnProgress renders phase, thought, entries and outcomes without HTML parsing', () => {
  const doc = makeDoc();
  const content = doc.createElement('div');
  content.className = 'msg-content streaming-dot';
  const stack = doc.createElement('details');
  stack.className = 'tool-stack';
  content.appendChild(stack);

  const panel = turnProgress.renderTurnProgress(doc, content, {
    phase: 'verify',
    stageLabel: '正在执行验证',
    totalTools: 6,
    completedTools: 5,
    runningTools: 1,
    failedTools: 0,
    thought: '正在跑核心测试确认没有回归',
    activeSummary: '运行 Rust 测试 (live_trace)',
    entries: [
      { id: 'g:1', kind: 'group', category: 'explore', title: '查阅与检索 (4 步)', detail: 'codex.rs、decode.rs', status: 'done', count: 4, durationMs: 320 },
      { id: 't5', kind: 'tool', category: 'verify', toolName: 'Bash', title: '运行 Rust 测试 (live_trace)', outcome: '14 passed', status: 'done', count: 1, durationMs: 1600 },
      { id: 't6', kind: 'tool', category: 'verify', toolName: 'run_command', title: '探测接口 /api/sessions', outcome: 'Connecting...', status: 'running', count: 1 },
    ],
  });

  assert.ok(panel);
  assert.equal(content.children[0], panel, 'inserted before collapsed tool-stack');
  assert.equal(panel.querySelector('.turn-progress-stage').textContent, '正在执行验证');
  assert.equal(panel.querySelector('.turn-progress-meta').textContent, '第 6 步');
  assert.equal(panel.querySelector('.turn-progress-thought').textContent, '正在跑核心测试确认没有回归');
  const rows = panel.querySelectorAll('.turn-progress-row');
  assert.equal(rows.length, 3);
  assert.equal(rows[1].querySelector('.turn-progress-outcome').textContent, '14 passed');
  assert.equal(turnProgress.formatTailFromProgress({
    stageLabel: '正在执行验证',
    activeSummary: '运行 Rust 测试 (live_trace)',
    totalTools: 6,
    entries: [],
  }), '正在执行验证 · 运行 Rust 测试 (live_trace)');

  // Settling with final text keeps the panel as a compact collapsed summary that expands on click.
  turnProgress.settleTurnProgress(doc, content, true);
  const settledPanel = content.querySelector('.turn-progress-live');
  assert.ok(settledPanel?.classList.contains('is-settled'));
  assert.ok(settledPanel?.classList.contains('is-collapsed'));
  assert.equal(settledPanel.querySelector('.turn-progress-toggle')?.textContent, '▸');
  settledPanel.querySelector('.turn-progress-head').onclick({});
  assert.equal(settledPanel.classList.contains('is-collapsed'), false);
  assert.equal(settledPanel.querySelector('.turn-progress-toggle')?.textContent, '▾');
  settledPanel.querySelector('.turn-progress-head').onclick({});
  assert.equal(settledPanel.classList.contains('is-collapsed'), true);
});

test('tool-stack summary stays running during streaming-dot even between tool calls, then settles on finishStreaming', () => {
  const doc = makeDoc();
  const messagesEl = doc.createElement('div');
  const view = historyViewModule.createHistoryView({ document: doc, messagesEl });

  const state = {
    isStreaming: true,
    currentCli: 'agy',
    currentMsgEl: null,
    currentTextContent: '',
    currentToolCards: new Map(),
    roleTokens: { main: null, sub: null, subByProvider: [], mainByProvider: [] },
    liveStreamUsage: null,
  };
  const tailCalls = [];
  const liveUi = {
    hideThinking() {},
    showThinking() {},
    ensureStreamTail() {},
    removeStreamTail() {},
    setStreamStatus(_bubble, source, text) { tailCalls.push({ source, text }); },
    attachUsageLine() {},
    accumulateLiveUsage(u) { return u; },
  };
  const controller = eventControllerModule.createEventController({
    state,
    historyView: view,
    liveUi,
    host: {
      renderCurrentText() {
        if (state.currentMsgEl) view.renderCurrentText(state.currentMsgEl, state.currentTextContent, { streaming: true });
      },
      maybeScrollToBottom() {},
    },
  });

  const gen = controller.beginGeneration();

  // 1. Reasoning frame arrives (previously dropped on agy/acp/zcode).
  controller.handleEvent({ type: 'reasoning', id: 'agy_think_1', text: '先检查发布状态', snapshot: true }, gen);
  assert.ok(state.currentMsgEl);
  assert.ok(state.currentToolCards.has('id:agy_think_1'));

  // 2. Tool runs and settles while turn is still streaming.
  controller.handleEvent({
    type: 'assistant',
    message: { content: [{ type: 'tool_use', id: 't1', name: 'run_command', input: { CommandLine: 'git status' } }] },
  }, gen);
  controller.handleEvent({
    type: 'user',
    message: { content: [{ type: 'tool_result', tool_use_id: 't1', content: 'nothing to commit', is_error: false }] },
  }, gen);

  const stack = state.currentMsgEl.querySelector('.tool-stack');
  assert.match(
    stack.querySelector('.tool-stack-summary').textContent,
    /^AI 正在处理 · 技术详情/,
    'must not claim 处理步骤已完成 while the turn is still streaming between steps',
  );

  // 3. turn_progress updates the live card and replaces raw command text in stream tail.
  controller.handleEvent({
    type: 'turn_progress',
    phase: 'waiting',
    stageLabel: '正在分析结果，准备下一步',
    totalTools: 1,
    completedTools: 1,
    runningTools: 0,
    failedTools: 0,
    thought: '工作区干净，准备执行紧急发版',
    activeSummary: '检查 Git 工作区状态 → 工作区干净',
    entries: [
      { id: 't1', kind: 'tool', category: 'explore', toolName: 'run_command', title: '检查 Git 工作区状态', outcome: '工作区干净', status: 'done', count: 1, durationMs: 120 },
    ],
  }, gen);
  const liveCard = state.currentMsgEl.querySelector('.turn-progress-live');
  assert.ok(liveCard);
  assert.equal(liveCard.querySelector('.turn-progress-stage').textContent, '正在分析结果，准备下一步');
  assert.equal(tailCalls[tailCalls.length - 1].text, '正在分析结果，准备下一步 · 检查 Git 工作区状态 → 工作区干净');

  // 4. Final answer arrives and finishStreaming settles both tool-stack summary and live progress card.
  state.currentTextContent = '已完成紧急发版。';
  const bubble = state.currentMsgEl;
  controller.finishStreaming();
  assert.ok(
    bubble.querySelector('.turn-progress-live')?.classList.contains('is-settled'),
    'progress card remains as a settled summary once final answer renders',
  );
  assert.match(
    bubble.querySelector('.tool-stack-summary').textContent,
    /^处理步骤已完成 · 技术详情/,
    'tool-stack transitions to done once turn finishes',
  );
});

test('turn-explain floating popup supports Aux fetch, collapse, drag and close', async () => {
  const turnExplain = require('../public/chat-turn-explain.js');
  const listeners = new Map();
  const doc = makeDoc();
  doc.body = doc.createElement('body');
  const origCreate = doc.createElement.bind(doc);
  doc.createElement = (tag) => {
    const el = origCreate(tag);
    el.addEventListener = (type, fn) => {
      if (!listeners.has(el)) listeners.set(el, {});
      listeners.get(el)[type] = fn;
    };
    el.getBoundingClientRect = () => ({
      left: parseFloat(el.style.left) || 100,
      top: parseFloat(el.style.top) || 80,
      right: (parseFloat(el.style.left) || 100) + 390,
      bottom: (parseFloat(el.style.top) || 80) + 220,
    });
    el.offsetWidth = 390;
    el.offsetHeight = 200;
    return el;
  };

  const requests = [];
  const fakeStorage = new Map();
  const ctrl = turnExplain.createTurnExplainController({
    window: { innerWidth: 1200, innerHeight: 800, location: { search: '?session=demo-s1' } },
    document: doc,
    storage: {
      getItem: k => fakeStorage.get(k) || null,
      setItem: (k, v) => fakeStorage.set(k, v),
    },
    fetch: async (url, init) => {
      requests.push({ url, body: JSON.parse(init.body) });
      return {
        ok: true,
        status: 200,
        async json() {
          return {
            ok: true,
            source: 'aux',
            model: 'gpt-4o-mini',
            generatedAt: 1796612855000,
            isStreaming: true,
            totalTools: 8,
            headline: '正在验证接口并准备发版',
            doing: '刚才跑完了核心单测，正在查询发版会话状态。',
            verified: ['Rust 单测 14 项通过', '工作区干净无冲突'],
            next: '向自动发版会话派发紧急发版命令',
          };
        },
      };
    },
  });

  await ctrl.open({ messageId: 'm-1' });
  assert.equal(requests.length, 1);
  assert.equal(requests[0].url, '/api/sessions/demo-s1/explain-progress');
  assert.equal(requests[0].body.messageId, 'm-1');

  const pop = ctrl.getElement();
  assert.ok(pop);
  assert.equal(pop.querySelector('.turn-explain-headline').textContent, '正在验证接口并准备发版');
  assert.equal(pop.querySelectorAll('.turn-explain-verified-dot').length, 2);

  // Collapse & expand
  ctrl.setCollapsed(true);
  assert.equal(ctrl.isCollapsed(), true);
  assert.ok(pop.classList.contains('is-collapsed'));
  ctrl.setCollapsed(false);
  assert.equal(ctrl.isCollapsed(), false);

  // Drag header moves popup and saves position
  const header = pop.querySelector('.turn-explain-header');
  const hEvents = listeners.get(header);
  assert.ok(hEvents?.pointerdown);
  const startLeft = parseFloat(pop.style.left);
  const startTop = parseFloat(pop.style.top);
  hEvents.pointerdown({ pointerId: 1, button: 0, clientX: 200, clientY: 100, target: header });
  hEvents.pointermove({ pointerId: 1, clientX: 150, clientY: 140 });
  hEvents.pointerup({ pointerId: 1 });
  assert.equal(parseFloat(pop.style.left), startLeft - 50);
  assert.equal(parseFloat(pop.style.top), startTop + 40);
  assert.ok(fakeStorage.has('multicc:turn-explain-pos'));

  // Close removes element
  ctrl.close();
  assert.equal(ctrl.isOpen(), false);
});

test('history replay preserves settled summary card from turnProgress or tools, and pure-text replies keep explain button', async () => {
  const turnExplain = require('../public/chat-turn-explain.js');
  const prevExplain = globalThis.MultiCCChatTurnExplain;
  const requests = [];
  const doc = makeDoc();
  doc.body = doc.createElement('body');
  const messagesEl = doc.createElement('div');
  const fakeCtrl = turnExplain.createTurnExplainController({
    window: { innerWidth: 1200, innerHeight: 800, location: { search: '?session=fallback-s' } },
    document: doc,
    withToken: url => `${url}?token=tok123`,
    fetch: async (url, init) => {
      requests.push({ url, body: JSON.parse(init.body) });
      return {
        ok: true,
        status: 200,
        async json() {
          return {
            ok: true,
            source: 'local',
            fallback: false,
            generatedAt: 1796612855000,
            isStreaming: false,
            totalTools: 0,
            headline: '本轮答复摘要',
            doing: '用大白话概括结论',
            verified: [],
            next: '可直接继续提问',
          };
        },
      };
    },
  });
  globalThis.MultiCCChatTurnExplain = fakeCtrl;
  try {
    const view = historyViewModule.createHistoryView({ document: doc, messagesEl });

    // 1. Historical assistant message with persisted turnProgress -> settled card + 说人话 button.
    const withProgress = view.renderMessage({
      id: 'm-hist-1',
      role: 'assistant',
      content: '已修复接口。',
      streaming: false,
      turnProgress: {
        phase: 'output',
        stageLabel: '执行过程摘要',
        totalTools: 2,
        completedTools: 2,
        runningTools: 0,
        failedTools: 0,
        thought: '确认服务端历史消息也带摘要',
        entries: [
          { id: 'e1', kind: 'tool', category: 'verify', toolName: 'Bash', title: '运行单测', outcome: '通过', status: 'done', count: 1 },
        ],
      },
    });
    const histCard = withProgress.querySelector('.turn-progress-live');
    assert.ok(histCard?.classList.contains('is-settled'));
    assert.ok(histCard?.classList.contains('is-collapsed'));
    assert.equal(histCard.querySelector('.turn-explain-btn')?.textContent, '说人话');
    assert.equal(withProgress.querySelector('.turn-explain-settled-row'), null, 'no duplicate button when progress card is shown');

    // 2. Historical assistant message with tools only (no turnProgress field) -> fallback settled card.
    const toolsOnly = view.renderMessage({
      id: 'm-hist-2',
      role: 'assistant',
      content: '已检查旧会话。',
      streaming: false,
      tools: [
        { id: 't1', name: 'Read', input: { file_path: 'public/chat.js' }, result: 'ok', startedAt: 100, endedAt: 250 },
      ],
    });
    const fallbackCard = toolsOnly.querySelector('.turn-progress-live');
    assert.ok(fallbackCard?.classList.contains('is-settled'));
    assert.ok(fallbackCard?.classList.contains('is-collapsed'));
    assert.equal(fallbackCard.querySelector('.turn-explain-btn')?.textContent, '说人话');

    // 3. Historical pure-text assistant message (no tools, no turnProgress) -> compact settled 说人话 row.
    const textOnly = view.renderMessage({
      id: 's_exec_9:m-pure-1',
      sourceSessionId: 's_exec_9',
      sourceMessageId: 'm-pure-1',
      role: 'assistant',
      content: '这是一段纯文字的技术分析结论。',
      streaming: false,
    });
    const settledBtn = textOnly.querySelector('.turn-explain-settled-row')?.querySelector('.turn-explain-btn');
    assert.ok(settledBtn, 'pure-text completed assistant message exposes 说人话 button');
    await settledBtn.onclick({ preventDefault() {}, stopPropagation() {} });
    assert.equal(requests.length, 1);
    assert.equal(requests[0].url, '/api/sessions/s_exec_9/explain-progress?token=tok123');
    assert.equal(requests[0].body.messageId, 'm-pure-1');
  } finally {
    globalThis.MultiCCChatTurnExplain = prevExplain;
  }
});

'use strict';

// Shared DOM fixture harness extracted from tests/test-chat-event-controller.js
// (migration-debt split, see MIGRATION_DEBT in scripts/check-source-line-budget.js):
// the turn-lifecycle regression tests keep sharing the exact same fixture without
// growing that file past its ratcheted ceiling.

const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const liveUiApi = require('../../public/chat-live-ui');
require('../../public/chat-session-queue');
const eventApi = require('../../public/chat-event-controller');

const ROOT = path.join(__dirname, '..', '..');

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

module.exports = {
  ROOT, ZH, EN, dictT, zhT,
  classList, FakeElement, fakeDocument, controllerFixture,
};

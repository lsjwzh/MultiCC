'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');
const vm = require('node:vm');

const ROOT = path.join(__dirname, '..');

function loadModule(overrides = {}) {
  const document = overrides.document || {
    activeElement: null,
    getElementById() { return null; },
    createElement() { throw new Error('unexpected DOM creation'); },
    createTextNode(text) { return { textContent: text }; },
  };
  const window = Object.assign({
    document,
    navigator: { userAgent: 'test', mediaDevices: null },
    location: { protocol: 'http:', host: 'localhost:3000' },
    setTimeout,
    clearTimeout,
  }, overrides.window || {});
  const context = vm.createContext({ window, console, setTimeout, clearTimeout });
  // The composer delegates all voice logic to the shared module, which the host
  // page loads first (public/voice-composer.js). Mount it in the same sandbox so
  // the delegated entry points are real here too.
  vm.runInContext(fs.readFileSync(path.join(ROOT, 'public/voice-composer.js'), 'utf8'), context, {
    filename: 'voice-composer.js',
  });
  vm.runInContext(fs.readFileSync(path.join(ROOT, 'public/chat-composer.js'), 'utf8'), context, {
    filename: 'chat-composer.js',
  });
  return { api: window.MultiCCChatComposer, window, document };
}

function deferred() {
  let resolve;
  let reject;
  const promise = new Promise((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}

function fakeClassList() {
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

function fakeElement() {
  return {
    classList: fakeClassList(),
    style: {},
    textContent: '',
    innerHTML: '',
    children: [],
    appendChild(child) { this.children.push(child); return child; },
    addEventListener() {},
    querySelector() { return null; },
  };
}

function voiceFixture(ticketPromises) {
  const ids = new Map();
  for (const id of ['voice-hud', 'vh-raw-text', 'vh-refined-text', 'vh-status-text', 'vh-cancel', 'vh-send']) {
    ids.set(id, fakeElement());
  }
  const document = {
    activeElement: null,
    getElementById(id) { return ids.get(id) || null; },
    createElement() { return fakeElement(); },
    createTextNode(text) { return { textContent: text }; },
  };
  const created = [];
  class FakeVoiceStream {
    constructor(options) {
      this.options = options;
      this.startCount = 0;
      this.closeCount = 0;
      this.resolvedUrl = null;
      this._abortResolve = null;
      created.push(this);
    }
    async start() {
      this.startCount++;
      if (typeof this.options.wsUrlFactory === 'function') {
        const url = await new Promise((resolve, reject) => {
          this._abortResolve = () => resolve(null);
          Promise.resolve(this.options.wsUrlFactory()).then(resolve, reject);
        });
        this.resolvedUrl = url;
      } else {
        this.resolvedUrl = this.options.wsUrl;
      }
    }
    abort() {
      this.closeCount++;
      if (this._abortResolve) {
        const fn = this._abortResolve;
        this._abortResolve = null;
        fn();
      }
    }
    stop() { this.abort(); }
  }
  let ticketCalls = 0;
  const { api, window } = loadModule({
    document,
    window: {
      document,
      navigator: { userAgent: 'test', mediaDevices: {} },
      location: { protocol: 'http:', host: 'localhost:3000' },
      VoiceStream: FakeVoiceStream,
      AbortController,
      multiccWsUrl() {
        const ticket = ticketPromises[ticketCalls++];
        if (!ticket) throw new Error('unexpected ticket request');
        return ticket.promise;
      },
      setTimeout,
      clearTimeout,
    },
  });
  const micButton = fakeElement();
  const composer = api.createComposer({
    window,
    document,
    navigator: window.navigator,
    location: window.location,
    autoBind: false,
    elements: { input: input(''), micButton },
  });
  return { composer, created, ids, micButton, ticketCalls: () => ticketCalls };
}

function input(value) {
  return { value, style: {}, scrollHeight: 32 };
}

function keyboardFixture(options = {}) {
  const documentListeners = new Map();
  const document = {
    activeElement: null,
    getElementById() { return null; },
    createElement() { throw new Error('unexpected DOM creation'); },
    createTextNode(text) { return { textContent: text }; },
    addEventListener(type, listener) {
      const list = documentListeners.get(type) || [];
      list.push(listener);
      documentListeners.set(type, list);
    },
    emit(type, event) {
      for (const listener of documentListeners.get(type) || []) listener(event);
    },
  };
  function eventTarget(extra = {}) {
    const listeners = new Map();
    return Object.assign({
      addEventListener(type, listener) {
        const list = listeners.get(type) || [];
        list.push(listener);
        listeners.set(type, list);
      },
      emit(type, event) {
        for (const listener of listeners.get(type) || []) listener(event);
      },
    }, extra);
  }
  const sendButton = eventTarget();
  const insideAction = {};
  const inputBar = {
    contains(target) {
      return target === inputEl || target === sendButton || target === insideAction;
    },
  };
  const inputEl = eventTarget({
    value: options.text || 'hello',
    style: {},
    scrollHeight: 32,
    blurCount: 0,
    focus() { document.activeElement = this; },
    blur() {
      this.blurCount++;
      if (document.activeElement === this) document.activeElement = null;
    },
    closest(selector) {
      assert.equal(selector, '#input-bar');
      return inputBar;
    },
  });
  const { api, window } = loadModule({
    document,
    window: {
      document,
      innerWidth: 390,
      navigator: {
        userAgent: 'Mozilla/5.0 (iPhone; CPU iPhone OS 18_5 like Mac OS X) AppleWebKit/605.1.15 Mobile/15E148 Safari/604.1',
        mediaDevices: null,
      },
    },
  });
  api.createComposer({
    window,
    document,
    navigator: window.navigator,
    fetch: () => Promise.resolve({ json: () => Promise.resolve({}) }),
    elements: { input: inputEl, inputBar, sendButton },
    isSocketOpen: () => true,
    transportSend: () => options.sendResult !== false,
    addSystemMessage() {},
    addUserMessage() {},
    updateUi() {},
  });
  return { document, inputEl, inputBar, sendButton, insideAction };
}

function attachmentArea(paths = []) {
  const chips = paths.map(value => ({ dataset: { path: value }, removed: false, remove() { this.removed = true; } }));
  return {
    children: chips,
    classList: { toggle() {} },
    querySelectorAll(selector) {
      assert.equal(selector, '.attach-chip[data-path]');
      return chips;
    },
  };
}

function composerFixture(overrides = {}) {
  const { api, window, document } = loadModule();
  const sent = [];
  const system = [];
  const users = [];
  const starts = [];
  const pending = [];
  const retries = [];
  const inputEl = input(overrides.text || 'hello');
  const area = attachmentArea(overrides.paths || []);
  const composer = api.createComposer({
    window,
    document,
    navigator: window.navigator,
    location: window.location,
    autoBind: false,
    elements: { input: inputEl, attachArea: area },
    isSocketOpen: () => overrides.open !== false,
    transportSend: payload => { sent.push(JSON.parse(JSON.stringify(payload))); return overrides.sendResult !== false; },
    retryTransport: () => retries.push(true),
    addSystemMessage: text => system.push(text),
    addUserMessage: text => users.push(text),
    updateUi() {},
    getIsStreaming: () => overrides.streaming === true,
    hasOpenTurn: () => overrides.openTurn === true,
    finishOpenTurn: () => starts.push('finish-open'),
    finishCancelledTurn: () => starts.push('cancelled'),
    setPendingCancel: value => pending.push(value),
    onTurnStarted: () => starts.push('started'),
    getUserInputRequestId: () => overrides.userInputRequestId || null,
    consumeUserInputRequestId: value => starts.push(['consumed-input', value]),
    resetHistory: () => starts.push('reset'),
    debug() {},
  });
  return { api, composer, inputEl, area, sent, system, users, starts, pending, retries };
}

test('classic module exports a frozen narrow API and stable helpers', () => {
  const { api } = loadModule();
  assert.equal(Object.isFrozen(api), true);
  assert.equal(api.pastedFileName({ type: 'image/jpeg' }), 'pasted-file.jpg');
  assert.equal(api.pastedFileName({ type: 'application/pdf' }), 'pasted-file.pdf');
  assert.match(api.defaultClientMessageId(1234, 0.123456), /^c[0-9a-z]+-[0-9a-z]+$/);
});

test('send appends durable attachment paths and waits for server start ownership', () => {
  const fixture = composerFixture({ text: 'inspect', paths: ['/tmp/a.png', '/tmp/b.txt'] });
  assert.equal(fixture.composer.send(), true);
  assert.deepEqual(fixture.users, ['inspect /tmp/a.png /tmp/b.txt']);
  assert.equal(fixture.sent.length, 1);
  assert.equal(fixture.sent[0].type, 'user_message');
  assert.equal(fixture.sent[0].text, 'inspect /tmp/a.png /tmp/b.txt');
  assert.match(fixture.sent[0].clientMsgId, /^c/);
  assert.deepEqual(fixture.starts, []);
  assert.deepEqual(fixture.pending, [false]);
  assert.equal(fixture.inputEl.value, '');
  assert.equal(fixture.area.children.every(chip => chip.removed), true);
});

test('send never closes an active turn; the server queues the new message', () => {
  const fixture = composerFixture({ openTurn: true, streaming: true });
  fixture.composer.send();
  assert.deepEqual(fixture.starts, []);
  assert.deepEqual(fixture.users, ['hello']);
  assert.equal(fixture.sent.length, 1);
});

test('a pending structured question is correlated with the next successful send only', () => {
  const fixture = composerFixture({ userInputRequestId: 'usrq-1' });
  assert.equal(fixture.composer.send(), true);
  assert.equal(fixture.sent[0].userInputRequestId, 'usrq-1');
  assert.deepEqual(fixture.starts, [['consumed-input', 'usrq-1']]);

  const failed = composerFixture({
    userInputRequestId: 'usrq-2',
    sendResult: false,
  });
  assert.equal(failed.composer.send(), false);
  assert.equal(failed.sent[0].userInputRequestId, 'usrq-2');
  assert.deepEqual(failed.starts, []);
});

test('the retired /goal command is sent as plain text with no Goal metadata', () => {
  const fixture = composerFixture({ text: '/goal ship it' });
  fixture.composer.send();
  assert.equal(fixture.sent.length, 1);
  assert.equal(fixture.sent[0].text, '/goal ship it');
  assert.equal('goal' in fixture.sent[0], false, 'Goal mode send option is gone');
  assert.equal('goalLimits' in fixture.sent[0], false);
});

test('disconnected send is fail-closed and schedules reconnect', () => {
  const fixture = composerFixture({ open: false });
  assert.equal(fixture.composer.send(), false);
  assert.equal(fixture.sent.length, 0);
  assert.equal(fixture.users.length, 0);
  assert.equal(fixture.retries.length, 1);
  assert.match(fixture.system[0], /已断开/);
});

test('mobile send dismisses the iOS keyboard only after a successful send', () => {
  const success = keyboardFixture();
  success.inputEl.focus();
  success.sendButton.emit('touchend', { preventDefault() {} });
  assert.equal(success.document.activeElement, null);
  assert.equal(success.inputEl.blurCount, 1);
  assert.equal(success.inputEl.value, '');

  const failed = keyboardFixture({ text: 'keep me', sendResult: false });
  failed.inputEl.focus();
  failed.sendButton.emit('touchend', { preventDefault() {} });
  assert.strictEqual(failed.document.activeElement, failed.inputEl);
  assert.equal(failed.inputEl.blurCount, 0);
  assert.equal(failed.inputEl.value, 'keep me');
});

test('mobile outside tap dismisses the keyboard without discarding the draft', () => {
  const fixture = keyboardFixture({ text: 'draft stays' });
  fixture.inputEl.focus();
  fixture.document.emit('pointerdown', { target: {} });
  assert.equal(fixture.document.activeElement, null);
  assert.equal(fixture.inputEl.blurCount, 1);
  assert.equal(fixture.inputEl.value, 'draft stays');

  fixture.inputEl.focus();
  fixture.document.emit('pointerdown', { target: fixture.insideAction });
  assert.strictEqual(fixture.document.activeElement, fixture.inputEl);
  assert.equal(fixture.inputEl.blurCount, 1);
});

test('cancel remains idempotent and remembers an offline intent', () => {
  const offline = composerFixture({ open: false, streaming: true });
  assert.equal(offline.composer.cancelStreaming(), true);
  assert.deepEqual(offline.pending, [true]);
  assert.deepEqual(offline.starts, ['cancelled']);

  const idle = composerFixture({ open: true, streaming: false });
  assert.equal(idle.composer.cancelStreaming(), false);
  assert.deepEqual(idle.sent, [{ type: 'cancel' }]);
  assert.deepEqual(idle.pending, [false]);
  assert.deepEqual(idle.starts, []);
});

test('typing cancel is a control command that resets to E without entering FIFO', () => {
  const fixture = composerFixture({ text: '  CaNcEl  ', streaming: true });
  assert.equal(fixture.composer.send(), true);
  assert.deepEqual(fixture.sent, [{ type: 'cancel' }]);
  assert.deepEqual(fixture.users, []);
  assert.deepEqual(fixture.pending, [false]);
  assert.deepEqual(fixture.starts, ['cancelled']);
  assert.equal(fixture.inputEl.value, '');
});

test('double streaming-voice start shares one pending ticket and one microphone', async () => {
  const ticket = deferred();
  const fixture = voiceFixture([ticket]);
  const first = fixture.composer.startStreamingVoice();
  const second = fixture.composer.startStreamingVoice();
  assert.strictEqual(second, first);
  assert.equal(fixture.ticketCalls(), 1);
  assert.equal(fixture.created.length, 1);
  assert.equal(fixture.created[0].options.poolKey, 'ws://localhost:3000/ws/voice');
  assert.equal(fixture.ids.get('voice-hud').classList.contains('open'), true, 'HUD opens immediately without waiting for ticket');
  ticket.resolve('ws://localhost:3000/ws/voice?ticket=once');
  assert.equal(await first, true);
  assert.equal(fixture.created.length, 1);
  assert.equal(fixture.created[0].startCount, 1);
  assert.match(fixture.created[0].resolvedUrl, /ticket=once/);
});

test('cancel invalidates a streaming-voice start while its ticket is pending', async () => {
  const ticket = deferred();
  const fixture = voiceFixture([ticket]);
  const pending = fixture.composer.startStreamingVoice();
  fixture.composer.cancelStreamingVoice();
  ticket.resolve('ws://localhost:3000/ws/voice?ticket=stale');
  assert.equal(await pending, false);
  assert.equal(fixture.created.length, 1);
  assert.ok(fixture.created[0].closeCount >= 1);
  assert.equal(fixture.ids.get('voice-hud').classList.contains('open'), false);
  assert.equal(fixture.micButton.classList.contains('recording'), false);
});

test('an old late ticket cannot replace the newer streaming-voice generation', async () => {
  const oldTicket = deferred();
  const newTicket = deferred();
  const fixture = voiceFixture([oldTicket, newTicket]);
  const oldStart = fixture.composer.startStreamingVoice();
  fixture.composer.cancelStreamingVoice();
  const newStart = fixture.composer.startStreamingVoice();

  newTicket.resolve('ws://localhost:3000/ws/voice?ticket=new');
  assert.equal(await newStart, true);
  assert.equal(fixture.created.length, 2);
  assert.ok(fixture.created[0].closeCount >= 1);
  assert.match(fixture.created[1].resolvedUrl, /ticket=new/);

  oldTicket.resolve('ws://localhost:3000/ws/voice?ticket=old');
  assert.equal(await oldStart, false);
  assert.equal(fixture.created.length, 2);
  assert.equal(fixture.created[1].closeCount, 0);
  assert.equal(fixture.micButton.classList.contains('recording'), true);
});

test('chat host loads composer before chat and keeps compatibility/password gates', () => {
  const html = fs.readFileSync(path.join(ROOT, 'public/chat.html'), 'utf8');
  const host = fs.readFileSync(path.join(ROOT, 'public/chat.js'), 'utf8');
  const module = fs.readFileSync(path.join(ROOT, 'public/chat-composer.js'), 'utf8');
  // Voice dictation now lives in the shared module both pages load.
  const voice = fs.readFileSync(path.join(ROOT, 'public/voice-composer.js'), 'utf8');
  const scripts = [...html.matchAll(/<script\s+src="([^"]+)"/g)].map(match => match[1]);
  assert.ok(scripts.indexOf('chat-notifications.js') < scripts.indexOf('chat-composer.js'));
  assert.ok(scripts.indexOf('voice-composer.js') < scripts.indexOf('chat-composer.js'),
    'voice-composer.js must load before chat-composer.js delegates to it');
  assert.ok(scripts.indexOf('chat-composer.js') < scripts.indexOf('chat.js'));
  assert.match(host, /function send\(opts = \{\}\) \{ return chatComposer\?\.send\(opts\); \}/);
  assert.match(host, /function cancelStreaming\(\) \{ return chatComposer\?\.cancelStreaming\(\); \}/);
  assert.match(host, /enforceFirstRunPassword/);
  assert.match(host, /firstrun-pw-gate/);
  assert.doesNotMatch(host, /new MediaRecorder\(/);
  assert.doesNotMatch(host, /new VoiceStream\(/);
  assert.doesNotMatch(module, /new win\.VoiceStream\(/, 'the recorder moved out of chat-composer.js');
  assert.match(module, /MultiCCVoiceComposer/, 'chat-composer delegates to the shared voice module');
  assert.match(voice, /new win\.VoiceStream\(/);
  assert.ok(host.split('\n').length <= 4100, `chat.js has ${host.split('\n').length} lines`);
  assert.ok(module.split('\n').length < 2000);
});

test('manual retry cancels the open turn, waits, then resubmits the original payload', async () => {
  const fixture = composerFixture({ text: '/goal ship it', openTurn: true, streaming: true });
  fixture.composer.send();
  const first = fixture.sent[0];
  const ticks = [];
  const result = await fixture.composer.manualRetry({ delayMs: 20, onTick: s => ticks.push(s) });
  assert.equal(result.ok, true);
  assert.deepEqual(fixture.sent.map(p => p.type), ['user_message', 'cancel', 'user_message']);
  const again = fixture.sent[2];
  assert.equal(again.text, first.text, '原数据原样重发（装饰后的文本，不是输入框当前内容）');
  assert.equal('goal' in again, false, 'Goal metadata is not resurrected on retry');
  assert.notEqual(again.clientMsgId, first.clientMsgId, '重发是一条新消息');
  assert.deepEqual(ticks, [1]);
});

test('manual retry falls back to the last user bubble text and refuses when there is nothing', async () => {
  const empty = composerFixture();
  assert.equal((await empty.composer.manualRetry({ delayMs: 0 })).reason, 'nothing_to_retry');
  assert.deepEqual(empty.sent, []);
  const reloaded = composerFixture();
  assert.equal((await reloaded.composer.manualRetry({ delayMs: 0, fallbackText: 'hi again' })).ok, true);
  assert.deepEqual(reloaded.sent.map(p => [p.type, p.text]), [['user_message', 'hi again']]);
  const offline = composerFixture({ open: false });
  offline.composer.send();
  assert.equal((await offline.composer.manualRetry({ delayMs: 0, fallbackText: 'x' })).reason, 'disconnected');
  assert.ok(offline.retries.length >= 1, '断线时先触发重连');
});

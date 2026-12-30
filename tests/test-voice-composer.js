'use strict';

// The shared voice composer (public/voice-composer.js): the Chat page and the
// Air directory's quick-task composer must run the same dictation. Chat is the
// reference — the module is chat-composer.js's voice half, extracted — and Air
// only supplies its own input/mic and an onCommit that submits the quick form.
//
// Two of these tests drive the module directly, one drives it through the Chat
// composer (proving onCommit really is send()), and the last one is the static
// wiring contract for air.html / air.js.

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');
const vm = require('node:vm');

const ROOT = path.join(__dirname, '..');
const VOICE_SRC = fs.readFileSync(path.join(ROOT, 'public', 'voice-composer.js'), 'utf8');
const VOICE_STREAM_SRC = fs.readFileSync(path.join(ROOT, 'public', 'voice-stream.js'), 'utf8');
const VOICE_WORKLET_SRC = fs.readFileSync(path.join(ROOT, 'public', 'voice-worklet.js'), 'utf8');
const COMPOSER_SRC = fs.readFileSync(path.join(ROOT, 'public', 'chat-composer.js'), 'utf8');

function fakeClassList() {
  const values = new Set();
  return {
    add(...names) { names.forEach(name => values.add(name)); },
    remove(...names) { names.forEach(name => values.delete(name)); },
    contains(name) { return values.has(name); },
  };
}

function fakeElement(extra = {}) {
  return Object.assign({
    classList: fakeClassList(),
    style: {},
    textContent: '',
    innerHTML: '',
    value: '',
    placeholder: '',
    children: [],
    appendChild(child) { this.children.push(child); return child; },
    addEventListener() {},
    focus() {},
    scrollHeight: 32,
    dataset: {},
  }, extra);
}

function input(value = '') {
  return { value, style: {}, scrollHeight: 32, focus() {} };
}

// A document whose getElementById answers the ids the voice module looks up.
function voiceDocument(ids) {
  return {
    activeElement: null,
    getElementById(id) { return ids.get(id) || null; },
    createElement() { return fakeElement(); },
    createTextNode(text) { return { textContent: text }; },
  };
}

function hudIds() {
  const ids = new Map();
  for (const id of ['voice-hud', 'vh-raw-text', 'vh-refined-text', 'vh-status-text', 'vh-cancel', 'vh-send']) {
    ids.set(id, fakeElement());
  }
  return ids;
}

function loadVoice(options) {
  const doc = options.document;
  const win = Object.assign({
    document: doc,
    navigator: { userAgent: 'test', mediaDevices: null },
    location: { protocol: 'http:', host: 'localhost:3000' },
    setTimeout,
    clearTimeout,
    AbortController,
  }, options.window || {});
  const context = vm.createContext({ window: win, console, setTimeout, clearTimeout });
  vm.runInContext(VOICE_SRC, context, { filename: 'voice-composer.js' });
  return { api: win.MultiCCVoiceComposer, window: win };
}

test('the shared module exports a frozen createVoiceComposer factory', () => {
  const ids = hudIds();
  const { api } = loadVoice({ document: voiceDocument(ids) });
  assert.equal(Object.isFrozen(api), true);
  assert.equal(typeof api.createVoiceComposer, 'function');
  const composer = api.createVoiceComposer({
    document: voiceDocument(ids), navigator: {}, location: {}, autoBind: false,
    input: input(), micButton: fakeElement(), fetch: () => Promise.resolve({ json: () => Promise.resolve({}) }),
  });
  assert.equal(Object.isFrozen(composer), true);
  for (const name of ['startRecording', 'stopRecording', 'uploadAudioForSTT',
    'startStreamingVoice', 'commitStreamingVoice', 'cancelStreamingVoice',
    'showVoicePanel', 'closeVoicePanel', 'useVoiceText', 'fetchRefined']) {
    assert.equal(typeof composer[name], 'function', `${name} must be exposed`);
  }
});

test('a HUD commit replaces the input value and calls onCommit exactly once', async () => {
  const ids = hudIds();
  const document = voiceDocument(ids);
  const inputEl = input('原有草稿');
  const commits = [];
  const { api } = loadVoice({ document });
  const composer = api.createVoiceComposer({
    document, navigator: {}, location: {}, autoBind: false, input: inputEl,
    micButton: fakeElement(),
    fetch: () => Promise.resolve({ json: () => Promise.resolve({}) }),
    onCommit: text => commits.push(text),
  });
  ids.get('vh-raw-text').textContent = '原始识别';
  ids.get('vh-refined-text').textContent = '精修后的文本';

  await composer.commitStreamingVoice();
  assert.equal(inputEl.value, '精修后的文本', 'the HUD replaces the input, chat-style');
  assert.deepEqual(commits, ['精修后的文本'], 'onCommit fires once with the committed text');
  assert.equal(ids.get('voice-hud').classList.contains('open'), false, 'the HUD closes on commit');
});

test('a HUD commit falls back to the raw transcript when there is no refine', async () => {
  const ids = hudIds();
  const document = voiceDocument(ids);
  const inputEl = input('');
  const commits = [];
  const { api } = loadVoice({ document });
  const composer = api.createVoiceComposer({
    document, navigator: {}, location: {}, autoBind: false, input: inputEl,
    micButton: fakeElement(),
    fetch: () => Promise.resolve({ json: () => Promise.resolve({}) }),
    onCommit: text => commits.push(text),
  });
  ids.get('vh-raw-text').textContent = '只有原话';
  await composer.commitStreamingVoice();
  assert.equal(inputEl.value, '只有原话');
  assert.deepEqual(commits, ['只有原话']);
});

test('cancelling the voice HUD leaves the input and onCommit untouched', () => {
  const ids = hudIds();
  const document = voiceDocument(ids);
  const inputEl = input('别动我');
  const commits = [];
  const { api } = loadVoice({ document });
  const composer = api.createVoiceComposer({
    document, navigator: {}, location: {}, autoBind: false, input: inputEl,
    micButton: fakeElement(), onCommit: text => commits.push(text),
  });
  ids.get('voice-hud').classList.add('open');
  composer.cancelStreamingVoice();
  assert.equal(inputEl.value, '别动我', 'cancel never rewrites the input');
  assert.deepEqual(commits, [], 'cancel never commits');
  assert.equal(ids.get('voice-hud').classList.contains('open'), false);
});

test('chat-composer delegates its voice API and commit runs send()', async () => {
  const ids = hudIds();
  const document = voiceDocument(ids);
  const win = {
    document,
    navigator: { userAgent: 'test', mediaDevices: {} },
    location: { protocol: 'http:', host: 'localhost:3000' },
    setTimeout,
    clearTimeout,
    AbortController,
  };
  const context = vm.createContext({ window: win, console, setTimeout, clearTimeout });
  vm.runInContext(VOICE_SRC, context, { filename: 'voice-composer.js' });
  vm.runInContext(COMPOSER_SRC, context, { filename: 'chat-composer.js' });

  const sent = [];
  const inputEl = input('');
  const composer = win.MultiCCChatComposer.createComposer({
    window: win, document, navigator: win.navigator, location: win.location,
    autoBind: false,
    elements: { input: inputEl, micButton: fakeElement() },
    fetch: () => Promise.resolve({ json: () => Promise.resolve({}) }),
    isSocketOpen: () => true,
    transportSend: payload => { sent.push(payload); return true; },
    updateUi() {}, addSystemMessage() {},
  });
  ids.get('vh-raw-text').textContent = '发出去的句子原文';
  ids.get('vh-refined-text').textContent = '发出去的句子';
  await composer.commitStreamingVoice();
  assert.equal(sent.length, 1, 'onCommit is the chat send() path');
  assert.equal(sent[0].text, '发出去的句子');
  assert.equal(sent[0].inputSource, 'voice', 'a dictated send is marked as voice input');
  assert.equal(sent[0].voiceRaw, '发出去的句子原文', 'the raw ASR transcript rides along for the model');
  assert.equal(inputEl.value, '', 'send() clears the input it just filled');
});

test('chat-composer still loads (voice inert) when the shared module is absent', () => {
  const document = voiceDocument(new Map());
  const win = {
    document,
    navigator: { userAgent: 'test', mediaDevices: null },
    location: { protocol: 'http:', host: 'localhost:3000' },
  };
  const context = vm.createContext({ window: win, console, setTimeout, clearTimeout });
  // No voice-composer.js in the sandbox at all.
  vm.runInContext(COMPOSER_SRC, context, { filename: 'chat-composer.js' });
  const composer = win.MultiCCChatComposer.createComposer({
    window: win, document, navigator: win.navigator, location: win.location,
    autoBind: false, elements: { input: input('x') },
  });
  assert.equal(typeof composer.startStreamingVoice, 'function');
  assert.equal(typeof composer.cancelStreamingVoice, 'function');
  assert.equal(composer.uploadAudioForSTT({}), false, 'degraded voice stays callable and inert');
});

test('Air wires the same voice composer on its quick-task box', () => {
  const html = fs.readFileSync(path.join(ROOT, 'public', 'air.html'), 'utf8');
  const air = fs.readFileSync(path.join(ROOT, 'public', 'air.js'), 'utf8');
  const scripts = [...html.matchAll(/<script\s+src="([^"]+)"/g)].map(match => match[1]);

  const voice = scripts.indexOf('voice-composer.js');
  const stream = scripts.indexOf('voice-stream.js');
  const airIndex = scripts.indexOf('air.js');
  assert.ok(voice !== -1, 'air.html must load voice-composer.js');
  assert.ok(stream !== -1, 'air.html must load voice-stream.js for the streaming path');
  assert.ok(voice < airIndex, 'voice-composer.js must load before air.js');
  assert.ok(stream < voice, 'the VoiceStream class must exist before the composer uses it');

  // Same HUD and refine panel markup as chat.html.
  assert.match(html, /id="voice-hud"/);
  assert.match(html, /id="vh-raw-text"/);
  assert.match(html, /id="vh-refined-text"/);
  assert.match(html, /id="voice-panel"/);
  assert.match(html, /id="mic-toast"/);
  assert.ok(html.includes('voice-composer.css'), 'the shared styles must be linked');

  // The one-shot inline dictation is gone; the composer is the only path.
  assert.equal(/toggleQuickDictation/.test(air), false, 'the old inline dictation must be removed');
  assert.match(air, /MultiCCVoiceComposer/, 'air.js must build the shared composer');
  assert.match(air, /onCommit: \(\) => \$\('quick-task-form'\)\.requestSubmit\(\)/,
    'committing voice on Air submits the quick-task form');
});

function deferred() {
  let resolve;
  let reject;
  const promise = new Promise((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}

function flushMicrotasks() {
  return new Promise(resolve => setImmediate(resolve));
}

function loadWorklet(sampleRate = 48000) {
  const registered = new Map();
  class AudioWorkletProcessor {
    constructor() {
      this.posted = [];
      this.port = {
        onmessage: null,
        postMessage: (data, transfer) => {
          this.posted.push({ data, transfer });
        },
      };
    }
  }
  const ctx = vm.createContext({
    AudioWorkletProcessor,
    sampleRate,
    registerProcessor(name, ctor) {
      registered.set(name, ctor);
    },
    Int16Array,
    Float32Array,
    Math,
  });
  vm.runInContext(VOICE_WORKLET_SRC, ctx, { filename: 'voice-worklet.js' });
  return registered.get('pcm16-downsampler');
}

function createVoiceStreamHarness(options = {}) {
  const sockets = [];
  const workletNodes = [];
  const micCalls = [];
  const addModuleCalls = [];
  const ProcessorCtor = options.realWorklet ? loadWorklet(options.inputRate || 48000) : null;

  class FakeWebSocket {
    constructor(url) {
      this.url = url;
      this.readyState = FakeWebSocket.CONNECTING;
      this.binaryType = 'blob';
      this.sent = [];
      this.closedCount = 0;
      this.onopen = null;
      this.onmessage = null;
      this.onerror = null;
      this.onclose = null;
      sockets.push(this);
    }
    send(payload) {
      this.sent.push(payload);
    }
    close() {
      this.closedCount++;
      this.readyState = FakeWebSocket.CLOSED;
    }
    emitOpen() {
      this.readyState = FakeWebSocket.OPEN;
      if (this.onopen) this.onopen();
    }
    emitJson(obj) {
      if (this.onmessage) this.onmessage({ data: JSON.stringify(obj) });
    }
    emitError() {
      if (this.onerror) this.onerror(new Error('socket error'));
    }
    emitClose() {
      this.readyState = FakeWebSocket.CLOSED;
      if (this.onclose) this.onclose();
    }
  }
  FakeWebSocket.CONNECTING = 0;
  FakeWebSocket.OPEN = 1;
  FakeWebSocket.CLOSING = 2;
  FakeWebSocket.CLOSED = 3;

  class FakeAudioWorkletNode {
    constructor(ac, name, nodeOpts) {
      this.ac = ac;
      this.name = name;
      this.options = nodeOpts;
      this.receivedFromMain = [];
      this.disconnected = false;
      this.processor = ProcessorCtor ? new ProcessorCtor(nodeOpts) : null;
      const self = this;
      this.port = {
        onmessage: null,
        postMessage(msg) {
          self.receivedFromMain.push(msg);
          if (self.processor && self.processor.port.onmessage) {
            self.processor.port.onmessage({ data: msg });
          }
        },
      };
      if (this.processor) {
        this.processor.port.postMessage = (data) => {
          if (self.port.onmessage) self.port.onmessage({ data });
        };
      }
      workletNodes.push(this);
    }
    connect() {}
    disconnect() { this.disconnected = true; }
    emitChunk(data) {
      if (this.port.onmessage) this.port.onmessage({ data });
    }
  }

  class FakeAudioContext {
    constructor() {
      this.state = 'running';
      this.destination = {};
      this.audioWorklet = {
        addModule: (url) => {
          addModuleCalls.push(url);
          return Promise.resolve();
        },
      };
    }
    resume() { this.state = 'running'; return Promise.resolve(); }
    suspend() { this.state = 'suspended'; return Promise.resolve(); }
    createMediaStreamSource(stream) {
      return { stream, disconnected: false, connect() {}, disconnect() { this.disconnected = true; } };
    }
    createGain() {
      return { gain: { value: 1 }, connect() {}, disconnect() {} };
    }
  }

  const getUserMediaImpl = options.getUserMedia || (() => {
    const track = { stopped: false, stop() { this.stopped = true; } };
    const stream = { tracks: [track], getTracks() { return this.tracks; } };
    return Promise.resolve(stream);
  });

  const ids = hudIds();
  const document = voiceDocument(ids);
  const location = { protocol: 'http:', host: 'localhost:3000', href: 'http://localhost:3000/chat' };
  const navigator = {
    userAgent: 'test',
    mediaDevices: {
      getUserMedia(constraints) {
        micCalls.push(constraints);
        return getUserMediaImpl(constraints);
      },
    },
  };

  const unrefSetTimeout = (...args) => {
    const t = setTimeout(...args);
    if (t && typeof t.unref === 'function') t.unref();
    return t;
  };

  const win = {
    document,
    navigator,
    location,
    AudioContext: FakeAudioContext,
    AudioWorkletNode: FakeAudioWorkletNode,
    WebSocket: FakeWebSocket,
    AbortController,
    setTimeout: unrefSetTimeout,
    clearTimeout,
    URL,
  };
  if (options.multiccWsUrl) win.multiccWsUrl = options.multiccWsUrl;

  const ctx = vm.createContext({
    window: win,
    document,
    navigator,
    location,
    AudioContext: FakeAudioContext,
    AudioWorkletNode: FakeAudioWorkletNode,
    WebSocket: FakeWebSocket,
    AbortController,
    URL,
    Int16Array,
    Uint8Array,
    Float32Array,
    ArrayBuffer,
    console,
    setTimeout: unrefSetTimeout,
    clearTimeout,
  });
  vm.runInContext(VOICE_STREAM_SRC, ctx, { filename: 'voice-stream.js' });
  vm.runInContext(VOICE_SRC, ctx, { filename: 'voice-composer.js' });

  return {
    window: win,
    document,
    ids,
    VoiceStream: win.VoiceStream,
    VoiceComposer: win.MultiCCVoiceComposer,
    sockets,
    workletNodes,
    micCalls,
    addModuleCalls,
  };
}

test('voice-worklet batches 48kHz->16kHz PCM into 80ms (1280-sample / 2560B) frames and flushes tail without loss', () => {
  const Processor = loadWorklet(48000);
  assert.equal(typeof Processor, 'function', 'pcm16-downsampler processor must register');
  const proc = new Processor({ processorOptions: { targetRate: 16000 } });

  // 128 input samples @ 48kHz = 2.67ms; 30 blocks = 3840 input samples = 80ms = 1280 output samples @ 16kHz.
  const block = new Float32Array(128).fill(0.5);
  for (let i = 0; i < 29; i++) {
    proc.process([[block]]);
  }
  assert.equal(proc.posted.length, 0, 'no partial frame should be posted before 80ms accumulates');

  proc.process([[block]]);
  assert.equal(proc.posted.length, 1, 'exactly one 80ms frame is posted at 30 blocks (12.5 fps)');
  const firstFrame = proc.posted[0];
  assert.ok(firstFrame.data instanceof Int16Array);
  assert.equal(firstFrame.data.length, 1280, '16kHz * 0.08s = 1280 samples');
  assert.equal(firstFrame.data.byteLength, 2560, '1280 * 2B = 2560 bytes');
  assert.equal(firstFrame.transfer.length, 1, 'frame buffer must be transferred zero-copy');
  assert.strictEqual(firstFrame.transfer[0], firstFrame.data.buffer, 'transferred buffer must match frame buffer');
  assert.equal(firstFrame.data[0], Math.trunc(0.5 * 0x7fff));

  // Feed 15 more blocks (40ms = 640 output samples), still below 80ms threshold.
  for (let i = 0; i < 15; i++) {
    proc.process([[new Float32Array(128).fill(-0.25)]]);
  }
  assert.equal(proc.posted.length, 1, 'tail below 80ms stays buffered until flush');

  // Flush drains the exact 640-sample tail and emits a { type: "flushed" } marker.
  proc.port.onmessage({ data: { type: 'flush' } });
  assert.equal(proc.posted.length, 3);
  const tail = proc.posted[1];
  assert.ok(tail.data instanceof Int16Array);
  assert.equal(tail.data.length, 640);
  assert.equal(tail.data.byteLength, 1280);
  assert.equal(tail.transfer.length, 1);
  assert.strictEqual(tail.transfer[0], tail.data.buffer);
  assert.equal(tail.data[0], Math.trunc(-0.25 * 0x8000));
  assert.equal(proc.posted[2].data.type, 'flushed');

  // Flushing an empty buffer emits only { type: 'flushed' } and no empty PCM chunk.
  proc.port.onmessage({ data: { type: 'flush' } });
  assert.equal(proc.posted.length, 4);
  assert.equal(proc.posted[3].data.type, 'flushed');
});

test('voice-worklet scales 80ms batch size for non-16kHz target rates (24kHz -> 1920 samples)', () => {
  const Processor = loadWorklet(48000);
  const proc = new Processor({ processorOptions: { targetRate: 24000 } });
  const block = new Float32Array(128).fill(0.25);
  // 48kHz -> 24kHz (ratio 2): 30 blocks * 64 samples = 1920 samples = 80ms @ 24kHz.
  for (let i = 0; i < 29; i++) proc.process([[block]]);
  assert.equal(proc.posted.length, 0);
  proc.process([[block]]);
  assert.equal(proc.posted.length, 1);
  assert.equal(proc.posted[0].data.length, 1920);
  assert.equal(proc.posted[0].data.byteLength, 3840);
});

test('VoiceStream.stop() flushes buffered <80ms worklet tail before sending WS stop frame', async () => {
  const h = createVoiceStreamHarness({ realWorklet: true, inputRate: 48000 });
  const vs = new h.VoiceStream({
    wsUrl: 'ws://localhost:3000/ws/voice?ticket=flush1',
    provider: 'auto',
    lang: 'zh',
  });

  const startP = vs.start();
  assert.equal(h.sockets.length, 1);
  h.sockets[0].emitOpen();
  h.sockets[0].emitJson({ type: 'ready', sampleRate: 16000, provider: 'local' });
  await startP;

  const node = h.workletNodes[0];
  assert.ok(node && node.processor, 'real worklet processor must be mounted');
  const micTrack = vs.stream.tracks[0];

  // Feed 30 blocks (80ms full frame) + 12 blocks (32ms = 512 samples residual tail).
  const block = new Float32Array(128).fill(0.5);
  for (let i = 0; i < 42; i++) {
    node.processor.process([[block]]);
  }
  const sentBeforeStop = h.sockets[0].sent.slice();
  assert.equal(sentBeforeStop.length, 2, 'start JSON + one 80ms binary frame');
  assert.equal(sentBeforeStop[1].byteLength, 2560);

  vs.stop();
  assert.equal(micTrack.stopped, true, 'mic stops immediately on stop()');
  assert.deepEqual(node.receivedFromMain.map(m => m.type), ['flush']);

  const sentAfterStop = h.sockets[0].sent;
  assert.equal(sentAfterStop.length, 4, 'start + 80ms frame + flushed tail + stop JSON');
  assert.equal(sentAfterStop[2].byteLength, 1024, '512 tail samples * 2B = 1024B flushed before stop');
  assert.deepEqual(JSON.parse(sentAfterStop[3]), { type: 'stop' });

  h.sockets[0].emitJson({ type: 'done', text: 'ok' });
});

test('VoiceStream.stop() falls back cleanly via timeout if worklet never replies flushed', async () => {
  const h = createVoiceStreamHarness({ realWorklet: false });
  const vs = new h.VoiceStream({ wsUrl: 'ws://localhost:3000/ws/voice?ticket=noack' });
  const startP = vs.start();
  h.sockets[0].emitOpen();
  h.sockets[0].emitJson({ type: 'ready', sampleRate: 16000, provider: 'local' });
  await startP;

  vs.stop();
  assert.deepEqual(h.workletNodes[0].receivedFromMain.map(m => m.type), ['flush']);
  assert.equal(h.sockets[0].sent.length, 1, 'stop frame waits briefly for flush ack');

  await new Promise(resolve => setTimeout(resolve, 90));
  assert.equal(h.sockets[0].sent.length, 2, 'fallback timer guarantees stop frame is still sent');
  assert.deepEqual(JSON.parse(h.sockets[0].sent[1]), { type: 'stop' });
  h.sockets[0].emitJson({ type: 'done', text: '' });
});

test('VoiceStream cold start runs wsUrlFactory and getUserMedia in parallel; warm reuse skips wsUrlFactory completely', async () => {
  const mic1 = deferred();
  const ticket1 = deferred();
  let micAttempt = 0;
  let ticketCalls = 0;

  const h = createVoiceStreamHarness({
    getUserMedia() {
      micAttempt++;
      if (micAttempt === 1) return mic1.promise;
      const track = { stopped: false, stop() { this.stopped = true; } };
      return Promise.resolve({ tracks: [track], getTracks() { return this.tracks; } });
    },
  });

  const wsUrlFactory = () => {
    ticketCalls++;
    if (ticketCalls === 1) return ticket1.promise;
    return Promise.resolve(`ws://localhost:3000/ws/voice?ticket=t${ticketCalls}`);
  };
  const poolKey = 'ws://localhost:3000/ws/voice';

  // Turn 1 (cold): wsUrlFactory AND getUserMedia start in parallel.
  const vs1 = new h.VoiceStream({ wsUrlFactory, poolKey, provider: 'auto', lang: 'zh' });
  const start1 = vs1.start();
  assert.equal(ticketCalls, 1, 'cold start requests ticket immediately');
  assert.equal(h.micCalls.length, 1, 'cold start opens microphone in parallel without waiting for ticket');
  assert.equal(h.sockets.length, 0, 'WebSocket waits for wsUrlFactory to resolve');

  // Resolve mic BEFORE ticket resolves, and emit an early 80ms frame into preBuffer.
  const track1 = { stopped: false, stop() { this.stopped = true; } };
  mic1.resolve({ tracks: [track1], getTracks() { return this.tracks; } });
  await flushMicrotasks();
  assert.equal(h.workletNodes.length, 1, 'worklet starts capturing while ticket HTTP POST is still in flight');
  const earlyFrame = new Int16Array(1280).fill(1234);
  h.workletNodes[0].emitChunk(earlyFrame);

  // Now resolve ticket -> opens WS, sends start, receives ready -> flushes preBuffered audio.
  ticket1.resolve('ws://localhost:3000/ws/voice?ticket=t1');
  await flushMicrotasks();
  assert.equal(h.sockets.length, 1);
  assert.equal(h.sockets[0].url, 'ws://localhost:3000/ws/voice?ticket=t1');
  h.sockets[0].emitOpen();
  h.sockets[0].emitJson({ type: 'ready', sampleRate: 16000, provider: 'local' });
  await start1;

  assert.equal(h.sockets[0].sent.length, 2, 'start JSON + pre-buffered 80ms PCM frame');
  assert.equal(h.sockets[0].sent[1].byteLength, 2560);

  // Finish turn 1 cleanly -> returns open socket to _wsPool under poolKey.
  h.sockets[0].emitJson({ type: 'done', text: 'turn 1' });
  assert.equal(h.sockets[0].closedCount, 0, 'warm socket stays open in idle pool');

  // Turn 2 (warm hit): reuses pooled socket at 0ms and NEVER calls wsUrlFactory!
  const vs2 = new h.VoiceStream({ wsUrlFactory, poolKey, provider: 'auto', lang: 'zh' });
  const start2 = vs2.start();
  assert.equal(ticketCalls, 1, 'warm pool reuse must NOT call wsUrlFactory / ws-ticket');
  assert.equal(h.sockets.length, 1, 'warm pool reuse must NOT open a new WebSocket');
  assert.equal(h.sockets[0].sent.length, 3, 'reused socket sends { type: "start" } immediately');
  assert.deepEqual(JSON.parse(h.sockets[0].sent[2]), { type: 'start', provider: 'auto', lang: 'zh' });

  h.sockets[0].emitJson({ type: 'ready', sampleRate: 16000, provider: 'local' });
  await start2;
  h.sockets[0].emitJson({ type: 'done', text: 'turn 2' });

  // Turn 3 (stale warm socket fallback): if reused socket closes before ready, falls back to wsUrlFactory on demand.
  const vs3 = new h.VoiceStream({ wsUrlFactory, poolKey, provider: 'auto', lang: 'zh' });
  const start3 = vs3.start();
  assert.equal(ticketCalls, 1, 'initially tries pooled socket without ticket');
  h.sockets[0].emitClose(); // simulate stale server-side idle close before ready
  await flushMicrotasks();
  assert.equal(ticketCalls, 2, 'fallback to fresh socket invokes wsUrlFactory on demand');
  assert.equal(h.sockets.length, 2);
  assert.equal(h.sockets[1].url, 'ws://localhost:3000/ws/voice?ticket=t2');
  h.sockets[1].emitOpen();
  h.sockets[1].emitJson({ type: 'ready', sampleRate: 16000, provider: 'local' });
  await start3;
  h.sockets[1].emitJson({ type: 'done', text: 'turn 3' });

  // Turn 4 (legacy wsUrl-only caller): 100% backward compatible and shares the same _wsPool entry.
  const vs4 = new h.VoiceStream({ wsUrl: 'ws://localhost:3000/ws/voice?ticket=legacy', provider: 'auto', lang: 'zh' });
  const start4 = vs4.start();
  assert.equal(h.sockets.length, 2, 'legacy wsUrl caller reuses the pooled socket normalized without ticket');
  h.sockets[1].emitJson({ type: 'ready', sampleRate: 16000, provider: 'local' });
  await start4;
  vs4.abort();
});

test('voice-composer opens HUD immediately, parallels ticket with mic on cold start, and skips multiccWsUrl on warm reuse', async () => {
  const firstTicket = deferred();
  let ticketCalls = 0;
  const h = createVoiceStreamHarness({
    multiccWsUrl(rawUrl) {
      ticketCalls++;
      assert.equal(rawUrl, 'ws://localhost:3000/ws/voice');
      if (ticketCalls === 1) return firstTicket.promise;
      return Promise.resolve(`${rawUrl}?ticket=t${ticketCalls}`);
    },
  });

  const micButton = fakeElement();
  const composer = h.VoiceComposer.createVoiceComposer({
    window: h.window,
    document: h.document,
    navigator: h.window.navigator,
    location: h.window.location,
    autoBind: false,
    input: input(''),
    micButton,
    fetch: () => Promise.resolve({ json: () => Promise.resolve({}) }),
  });

  // Cold start: HUD opens and getUserMedia kicks off BEFORE multiccWsUrl resolves.
  const p1 = composer.startStreamingVoice();
  assert.equal(h.ids.get('voice-hud').classList.contains('open'), true, 'HUD opens synchronously before ticket returns');
  assert.equal(micButton.classList.contains('recording'), true);
  assert.equal(ticketCalls, 1);
  assert.equal(h.micCalls.length, 1, 'getUserMedia starts in parallel with multiccWsUrl');

  firstTicket.resolve('ws://localhost:3000/ws/voice?ticket=cold1');
  await flushMicrotasks();
  assert.equal(h.sockets.length, 1);
  h.sockets[0].emitOpen();
  h.sockets[0].emitJson({ type: 'ready', sampleRate: 16000, provider: 'local' });
  assert.equal(await p1, true);

  // Server finishes turn 1 -> socket returns to idle pool and composer returns to idle.
  h.sockets[0].emitJson({ type: 'done', text: '第一句' });

  // Warm start: skips multiccWsUrl completely!
  const p2 = composer.startStreamingVoice();
  assert.equal(ticketCalls, 1, 'warm reuse in voice-composer must not call multiccWsUrl');
  assert.equal(h.sockets.length, 1, 'reuses the existing warm WebSocket');
  h.sockets[0].emitJson({ type: 'ready', sampleRate: 16000, provider: 'local' });
  assert.equal(await p2, true);

  composer.cancelStreamingVoice();
});

test('Codex-only readiness streams even on an early click and waits for the stop transcript', async () => {
  const ids = hudIds();
  const micButton = fakeElement();
  const commits = [];
  let callbacks;
  let stops = 0;
  const { api } = loadVoice({
    document: voiceDocument(ids),
    window: {
      navigator: { mediaDevices: {} }, AudioWorkletNode: class {},
      VoiceStream: class {
        constructor(opts) { callbacks = opts; }
        async start() {}
        stop() { stops++; }
        abort() { assert.fail('commit must flush, not abort'); }
      },
    },
  });
  const composer = api.createVoiceComposer({
    micButton, input: input(), onCommit: text => commits.push(text),
    fetch: async url => ({ json: async () => url === '/api/settings/voice'
      ? { asr: { provider: 'codex', status: { codex: { ready: true } } } }
      : { ok: true, text: '完整句子。' } }),
  });
  await micButton.onclick();
  callbacks.onText('完整', false);
  const commit = composer.commitStreamingVoice();
  await composer.commitStreamingVoice();
  assert.equal(stops, 1);
  assert.deepEqual(commits, []);
  callbacks.onText('完整句子', true);
  callbacks.onDone('完整句子');
  await commit;
  assert.deepEqual(commits, ['完整句子。']);
});

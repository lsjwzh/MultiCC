'use strict';

const assert = require('node:assert/strict');
const test = require('node:test');
const { createGatewayHost: native } = require('../src/native/binding').gatewayHost;
const { createGatewayHost: legacy } = require('./helpers/legacy-gateway-host');
const bus = require('../src/native/binding').eventBus;

function fixture(factory, mode = '') {
  const calls = [], frames = [], writes = [], warnings = [], operations = new Map();
  const marker = new Error('injected');
  const records = new Map([
    ['master', { id: 'master', kind: 'chat', type: 'commander', dirId: 'dir', cli: 'claude', effort: 'ultracode' }],
    ['chat-real', { id: 'chat-real', kind: 'chat', dirId: 'dir', label: '工人', taskState: { goal: '修复', classifyState: 'P' } }],
    ['terminal-real', { id: 'terminal-real', kind: 'terminal', dirId: 'dir' }],
    ['internal', { id: 'internal', type: 'aux' }],
  ]);
  const chatSessions = new Map([
    ['master', { currentTask: { phase: 'implementing' } }],
    ['__voice_router__', { _activeTurn: { turnId: 'live', requestId: 'request' } }],
  ]);
  const runtime = {
    admitDispatch(input) {
      calls.push(['admit', input]);
      if (mode === 'admit-throw') throw marker;
      if (mode === 'admit-reject') return Promise.reject(marker);
      return Promise.resolve({ id: 'op', status: mode === 'terminal' ? 'completed' : 'admitted', createdAt: 12, idempotent: mode === 'duplicate', wakeupError: mode === 'upstream' ? 'notice failed' : undefined });
    },
    tick() {
      calls.push(['tick']);
      if (mode === 'tick-throw') throw marker;
      if (mode === 'tick-reject') return Promise.reject(marker);
    },
    sessionScheduler: { status(id) {
      calls.push(['queue', id]);
      if (mode === 'queue-throw') throw marker;
      if (mode === 'queue-reject') return Promise.reject(marker);
      return mode === 'started' ? { active: { deliveryId: 'operation:op:request' } }
        : { queued: [{ entryId: 'operation:op:request', position: 2 }] };
    } },
    operations: { get(id) {
      calls.push(['get', id]);
      if (mode === 'status-throw') throw marker;
      if (mode === 'status-reject') return Promise.reject(marker);
      return operations.get(id) || (mode === 'terminal' ? { status: 'completed' } : null);
    } },
    completeDispatch(id, result) { calls.push(['complete', id, result]); return { ok: mode !== 'not-found', code: mode === 'not-found' ? 'not_found' : undefined }; },
  };
  const deps = {
    persistedSessions: records, chatSessions, directories: new Map([['dir', { id: 'dir', label: 'Fleet' }]]),
    logger: { warn: (...args) => warnings.push(args) }, appendEvent() {},
    getSessionDelivery: () => ({ deliverContinuation: (...args) => calls.push(['continuation', ...args]) }),
    normalizeEffort: x => x, dispatchTargetHintFor: () => 'targets', cwdForSession: () => '/private/project',
    getSetSessionStatus: () => (...args) => calls.push(['status', ...args]),
    isTargetBusy: id => { calls.push(['busy', id]); return mode === 'busy'; },
    getOrchestrationRuntime: () => runtime,
    getTaskContextHost: () => ({
      requiresTaskShell: () => mode.startsWith('shell'),
      dispatchTaskShell: (id, message, opts) => { calls.push(['shell', id, message, opts]); return { ok: true, shell: true }; },
      guardAdmission: () => mode === 'shell-reject' ? { ok: false, code: 'guard' } : null,
      dispatchSpec: opts => ({ resultMode: opts.resultMode || null }),
    }),
    getCreateSessionRecord: () => async config => {
      calls.push(['create', config]);
      if (mode === 'create-throw') throw marker;
      if (mode === 'create-fail') return { ok: false, error: 'creation failed' };
      records.set(config.id, { ...config, dirId: 'dir' });
      return { ok: true, id: config.id };
    },
    appendChatMessage: (...args) => {
      writes.push(args);
      if (mode === 'persist-throw') throw marker;
      if (mode === 'persist-reject') return Promise.reject(marker);
      return mode === 'persist-false' ? Promise.resolve(false) : false;
    },
    chatBroadcast: (...args) => frames.push(args),
  };
  const events = ['chat:gateway-turn-complete', 'chat:dispatch-complete'];
  const before = events.map(event => new Set(bus.listeners(event)));
  const host = factory(deps);
  // Keep each test's subscriptions isolated; retain the actual registered
  // handlers so the event contract is checked below as well as direct calls.
  const subscriptions = events.map((event, i) => {
    const added = bus.listeners(event).filter(fn => !before[i].has(fn));
    for (const fn of added) bus.removeListener(event, fn);
    return added;
  });
  return { host, subscriptions, deps, calls, frames, writes, warnings, records, chatSessions, operations, marker };
}

async function dispatchTrace(factory, mode, target = 'chat-real', options = {}) {
  const f = fixture(factory, mode);
  let result;
  const pending = f.host.dispatchToSession(target, 'work', { replyTo: 'master', resultMode: 'sync', ...options });
  assert.ok(pending instanceof Promise, 'dispatch remains asynchronous even for a synchronous rejection');
  try { result = await pending; } catch (error) { result = { rejected: error === f.marker }; }
  const task = structuredClone(f.chatSessions.get('master').currentTask);
  const cancelled = [f.host.cancelDispatchRun('op'), f.host.cancelDispatchRun('op')];
  return { result, calls: f.calls, warnings: f.warnings, task, cancelled, after: f.chatSessions.get('master').currentTask };
}

test('gateway checks idle targets before durable admission and preserves dispatch options', async () => {
  for (const factory of [native, legacy]) {
    const busy = fixture(factory, 'busy');
    const rejected = await busy.host.dispatchToSession('chat-real', 'work', { requireIdle: true });
    assert.equal(rejected.code, 'target_busy');
    assert.deepEqual(busy.calls, [['busy', 'chat-real']]);

    const idle = fixture(factory);
    assert.equal(idle.host.validateDispatchTarget('master').ok, false);
    assert.equal(idle.host.validateDispatchTarget('master', null, true).rec, idle.records.get('master'));
    await idle.host.dispatchToSession('chat-real', 'work', { requireIdle: true, oneWay: true });
    const checks = idle.calls.filter(([name]) => name === 'busy' || name === 'admit');
    assert.deepEqual(checks.map(([name]) => name), ['busy', 'admit']);
    assert.equal(checks[1][1].spec.oneWay, true);
  }
});

test('frozen gateway differential: admission order, queue hints, failures and pending cleanup', async () => {
  const clock = Date.now;
  Date.now = () => 1234;
  try {
    for (const mode of ['', 'tick-throw', 'tick-reject', 'admit-throw', 'admit-reject', 'queue-throw', 'queue-reject', 'status-throw', 'status-reject', 'terminal', 'started', 'duplicate', 'upstream', 'shell', 'shell-reject']) {
      const options = mode === 'shell-reject' ? { taskShellReceiptId: 'receipt' } : {};
      assert.deepEqual(await dispatchTrace(native, mode, 'chat-real', options), await dispatchTrace(legacy, mode, 'chat-real', options), mode);
    }
    for (const target of ['terminal-real', 'master-ultra-03', 'missing', 'sid', 'internal', 'master']) {
      for (const mode of ['', 'busy', 'create-fail', 'create-throw']) {
        assert.deepEqual(await dispatchTrace(native, mode, target, { requireIdle: true }), await dispatchTrace(legacy, mode, target, { requireIdle: true }), `${target}/${mode}`);
      }
    }
    for (const options of [
      { resultMode: 'async' }, { oneWay: true, replyTo: null },
      { allowCommander: true, queueIfBusy: true, requireIdle: false },
      { remoteMaster: { machineId: 'machine', grantId: 'grant', ownerSessionId: 'remote' }, operationId: 'precomputed', ownerSessionId: 'owner' },
    ]) assert.deepEqual(await dispatchTrace(native, '', 'chat-real', options), await dispatchTrace(legacy, '', 'chat-real', options));
  } finally { Date.now = clock; }
});

test('frozen gateway differential: prompts, real record identity and synchronous API', () => {
  function trace(factory) {
    const f = fixture(factory);
    for (let i = 0; i < 40; i++) f.records.set(`chat-${i}`, { id: `chat-${i}`, label: `会话 ${i}`, dirId: 'dir', kind: 'chat' });
    f.records.set('slot', { id: 'slot', kind: 'chat', taskExecutionSlot: true });
    const result = [Object.keys(f.host), Object.isFrozen(f.host), f.host.handleGatewayControl()];
    for (const id of [undefined, '__voice_router__']) result.push(f.host.buildGatewayPrompt('会话 39', id));
    for (const id of ['chat-real', 'missing', 'sid', '...', '<target>', 'worker-12', 'internal', 'master']) {
      for (const allow of [false, true]) result.push(f.host.validateDispatchTarget(id, 'master', allow));
    }
    assert.equal(f.host.validateDispatchTarget('chat-real').rec, f.records.get('chat-real'));
    return result;
  }
  assert.deepEqual(trace(native), trace(legacy));
});

test('frozen gateway differential: voice correlation, sanitization and 256-entry FIFO dedupe', () => {
  function trace(factory) {
    const f = fixture(factory), id = '__voice_router__';
    const admission = { callerSessionId: id, targetSessionId: 'chat-real', operationId: 'op', status: 'queued', duplicate: true };
    f.host.recordRouterAdmission({ ...admission, callerTurnId: 'explicit', callerRequestId: '' });
    f.host.recordRouterAdmission({ ...admission, callerTurnId: 'original', callerRequestId: 'original-request' });
    f.host.recordRouterAdmission(admission);
    f.host.handleGatewayTurnComplete('ignored', id, 'live', 'request');
    f.host.recordRouterAdmission({ ...admission, callerTurnId: 'missing', callerRequestId: 'missing-request', operationId: '' });
    f.host.handleGatewayTurnComplete('可以。\n<<dispatch target="chat-real">private</dispatch>>\nchat-real /private/project', id, 'private', 'private-request');
    for (let i = 0; i < 260; i++) f.host.handleGatewayTurnComplete('回答', id, `turn-${i}`, `request-${i}`);
    f.host.handleGatewayTurnComplete('回答', id, 'turn-259', 'request-259');
    f.host.handleGatewayTurnComplete('再次回答', id, 'turn-0', 'request-0');
    return { frames: f.frames, warnings: f.warnings };
  }
  assert.deepEqual(trace(native), trace(legacy));
});

test('frozen gateway differential: live broadcast survives persistence failures', async () => {
  async function trace(factory, mode) {
    const f = fixture(factory, mode);
    assert.equal(f.host.pushToGateway('text', { sessionId: '__voice_router__' }), undefined);
    const immediate = structuredClone(f.frames);
    await new Promise(resolve => setImmediate(resolve));
    f.host.pushToGateway('nonpersisted', { persist: false });
    return { writes: f.writes, frames: f.frames, immediate, warnings: f.warnings };
  }
  const clock = Date.now; Date.now = () => 42;
  try {
    for (const mode of ['', 'persist-throw', 'persist-reject', 'persist-false']) assert.deepEqual(await trace(native, mode), await trace(legacy, mode), mode);
  } finally { Date.now = clock; }
});

test('frozen gateway differential: finalization authority and legacy not_found fallback', async () => {
  async function trace(factory, mode, spec, status, resultSessionId) {
    const f = fixture(factory, mode);
    if (spec) f.operations.set('op', { spec, status, resultSessionId });
    const result = f.host.finalizeDispatch('op', 'worker-name', ' final output ');
    assert.ok(result instanceof Promise);
    await result;
    return { calls: f.calls, frames: f.frames, writes: f.writes, warnings: f.warnings };
  }
  const clock = Date.now; Date.now = () => 42;
  try {
    for (const mode of ['', 'not-found']) for (const resultMode of ['sync', 'async', null]) for (const status of ['running', 'completed']) {
      const args = [mode, { resultMode, targetId: 'chat-real', replyTo: 'master' }, status];
      assert.deepEqual(await trace(native, ...args), await trace(legacy, ...args));
    }
    for (const spec of [null, { targetId: 'chat-real' }]) {
      const args = ['not-found', spec, 'running', '__voice_router__'];
      assert.deepEqual(await trace(native, ...args), await trace(legacy, ...args));
    }
  } finally { Date.now = clock; }
});

test('frozen gateway differential: dependency validation order and captured dependency values', () => {
  function failure(factory, key, value) {
    const f = fixture(factory); f.deps[key] = value;
    try { factory(f.deps); } catch (e) { return [e.name, e.message]; }
    assert.fail('expected synchronous validation failure');
  }
  for (const key of ['persistedSessions', 'chatSessions', 'directories', 'logger', 'appendEvent', 'getSessionDelivery', 'normalizeEffort', 'dispatchTargetHintFor', 'cwdForSession', 'getSetSessionStatus', 'isTargetBusy', 'getOrchestrationRuntime', 'getTaskContextHost', 'getCreateSessionRecord', 'appendChatMessage', 'chatBroadcast']) {
    assert.deepEqual(failure(native, key, null), failure(legacy, key, null));
  }
  for (const factory of [native, legacy]) {
    const f = fixture(factory);
    f.deps.chatBroadcast = () => { throw new Error('must use captured callback'); };
    f.host.pushToGateway('captured', { persist: false });
    assert.equal(f.frames.length, 2);
  }
});

test('frozen gateway differential: event subscriptions use the same turn and finalization owners', async () => {
  async function trace(factory) {
    const f = fixture(factory);
    assert.deepEqual(f.subscriptions.map(list => list.length), [1, 1]);
    assert.equal(f.subscriptions[0][0], f.host.handleGatewayTurnComplete);
    f.subscriptions[0][0]('回答', '__voice_router__', 'turn-event', 'request-event');
    assert.equal(f.subscriptions[1][0]('op', 'worker', 'completed output'), undefined);
    await new Promise(resolve => setImmediate(resolve));
    return { calls: f.calls, frames: f.frames };
  }
  assert.deepEqual(await trace(native), await trace(legacy));
});

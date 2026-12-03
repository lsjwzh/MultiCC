'use strict';

const assert = require('node:assert/strict');
const test = require('node:test');
const {
  createSafeProgressReducer,
  createDispatchProgressSubscription,
  reasoningDeltaFromPart,
  textDeltaFromPart,
} = require('../src/native/binding').dispatchProgress;

test('sync dispatch progress forwards text and safe tool names but never tool payloads', () => {
  const progress = [];
  const reducer = createSafeProgressReducer(update => progress.push(update));
  reducer.push({
    type: 'assistant',
    message: {
      content: [
        { type: 'text', text: 'checking' },
        { type: 'tool_use', name: 'Read', input: { secret: 'must-not-leak' } },
      ],
    },
  });
  reducer.push({
    type: 'assistant',
    message: { textSnapshot: true, content: [{ type: 'text', text: 'checking done' }] },
  });
  assert.deepEqual(progress, [
    { kind: 'text', message: 'checking' },
    { kind: 'tool', message: '正在执行：Read' },
    { kind: 'text', message: ' done' },
  ]);
  assert.doesNotMatch(JSON.stringify(progress), /must-not-leak/);
});

test('proxy text deltas use an allow-list instead of recursively exposing JSON', () => {
  assert.equal(textDeltaFromPart({ type: 'text', text: 'normalized' }), 'normalized');
  assert.equal(textDeltaFromPart({
    type: 'content_block_delta', delta: { type: 'text_delta', text: 'delta' },
  }), 'delta');
  assert.equal(textDeltaFromPart({
    type: 'tool_delta', input: { token: 'secret' },
  }), '');
});

test('sync dispatch streams normalized and Claude reasoning without private metadata', () => {
  const progress = [];
  const reducer = createSafeProgressReducer(update => progress.push(update));

  reducer.push({
    type: 'part_delta',
    delta: { type: 'reasoning', text: 'inspect ', raw: { apiKey: 'sidecar-secret' } },
  });
  reducer.push({
    type: 'stream_event',
    event: {
      type: 'content_block_delta',
      delta: { type: 'thinking_delta', thinking: 'the contract', signature: 'delta-signature' },
    },
  });
  reducer.push({
    type: 'assistant',
    message: {
      content: [{
        type: 'thinking',
        thinking: 'inspect the contract',
        signature: 'final-signature',
      }],
    },
  });

  assert.deepEqual(progress, [
    { kind: 'reasoning', message: 'inspect ' },
    { kind: 'reasoning', message: 'the contract' },
  ]);
  assert.doesNotMatch(JSON.stringify(progress), /sidecar-secret|signature/);
});

test('completed adapter reasoning is forwarded when no live delta was available', () => {
  const progress = [];
  const reducer = createSafeProgressReducer(update => progress.push(update));
  reducer.push({ type: 'reasoning', id: 'reason-1', text: 'verify the fallback', snapshot: true });
  reducer.push({
    type: 'assistant',
    message: {
      content: [{
        type: 'tool_use', name: 'Thinking', id: 'reason-1',
        input: { text: 'verify the fallback', secret: 'must-not-cross' },
      }],
    },
  });
  reducer.push({ type: 'reasoning', id: 'reason-1', text: 'verify the fallback', snapshot: true });
  assert.deepEqual(progress, [
    { kind: 'reasoning', message: 'verify the fallback' },
  ]);
  assert.doesNotMatch(JSON.stringify(progress), /must-not-cross/);
});

test('reasoning allow-list ignores redacted blocks, signatures, and arbitrary objects', () => {
  assert.equal(reasoningDeltaFromPart({
    type: 'content_block_delta',
    delta: { type: 'thinking_delta', thinking: 'visible', signature: 'secret' },
  }), 'visible');
  assert.equal(reasoningDeltaFromPart({
    type: 'content_block_delta',
    delta: { type: 'signature_delta', signature: 'secret' },
  }), '');
  assert.equal(reasoningDeltaFromPart({
    type: 'redacted_thinking', data: 'secret',
  }), '');
  assert.equal(reasoningDeltaFromPart({
    type: 'reasoning', text: { nested: 'secret' },
  }), '');
});

test('Claude sync progress uses native stream events and drops duplicate proxy sidecars', () => {
  const progress = [];
  const reducer = createSafeProgressReducer(update => progress.push(update), { cli: 'claude' });
  reducer.push({
    type: 'part_delta', delta: { type: 'reasoning', text: 'duplicate thought' },
  });
  reducer.push({
    type: 'stream_event',
    event: {
      type: 'content_block_delta',
      delta: { type: 'thinking_delta', thinking: 'native thought' },
    },
  });
  assert.deepEqual(progress, [
    { kind: 'reasoning', message: 'native thought' },
  ]);
});

test('dispatch progress subscription filters by session and operation lineage, then unsubscribes', () => {
  const handlers = new Set();
  const bus = {
    on: (topic, fn) => handlers.add(fn),
    off: (topic, fn) => handlers.delete(fn),
  };
  const turns = new Map([
    ['worker-1', { lineage: { kind: 'dispatch', operationId: 'op-9' } }],
    ['worker-2', { lineage: { kind: 'chat' } }],
  ]);
  const replays = new Map([
    ['worker-1', [{ type: 'assistant', message: { content: [{ type: 'text', text: 'early' }] } }]],
  ]);
  const { hostDispatchProgressPorts } = require('../src/native/binding').getNative();
  const scoped = hostDispatchProgressPorts({
    getRecord: id => id === 'worker-1' ? { cli: 'claude' } : undefined,
    getChatState: id => turns.has(id) ? { _activeTurn: turns.get(id) } : null,
  });
  assert.equal(scoped.cliOf('missing'), '');
  assert.equal(scoped.activeTurnOf('missing'), undefined);
  const subscribe = createDispatchProgressSubscription({
    bus,
    ...scoped,
    streamReplayOf: id => replays.get(id),
  });

  const progress = [];
  const unsubscribe = subscribe({ operationId: 'op-9', targetSessionId: 'worker-1', onProgress: u => progress.push(u) });
  // Replay: the turn already belonged to op-9 when the listener attached, so
  // the buffered early deltas are delivered before any live event.
  assert.deepEqual(progress.map(u => u.message), ['early']);

  const emit = payload => { for (const h of handlers) h('worker-1', payload); };
  emit({ type: 'assistant', message: { content: [{ type: 'text', text: 'live' }] } });
  assert.deepEqual(progress.map(u => u.message), ['early', 'live']);

  // Cross-session and cross-operation events never reach the reducer.
  turns.set('worker-1', { lineage: { kind: 'dispatch', operationId: 'op-other' } });
  emit({ type: 'assistant', message: { content: [{ type: 'text', text: 'not mine' }] } });
  assert.deepEqual(progress.map(u => u.message), ['early', 'live']);

  unsubscribe();
  turns.set('worker-1', { lineage: { kind: 'dispatch', operationId: 'op-9' } });
  emit({ type: 'assistant', message: { content: [{ type: 'text', text: 'after detach' }] } });
  assert.deepEqual(progress.map(u => u.message), ['early', 'live']);
});

test('live reducer failures stay isolated and replay failures propagate after attachment', () => {
  const { EventEmitter } = require('node:events');
  const bus = new EventEmitter();
  const error = new Error('reducer failed');
  let replay = [];
  const subscribe = createDispatchProgressSubscription({
    bus, cliOf: () => 'codex', activeTurnOf: () => ({ lineage: { kind: 'dispatch', operationId: 'op' } }),
    streamReplayOf: () => replay, createReducer: () => ({ push() { throw error; } }),
  });
  const detach = subscribe({ operationId: 'op', targetSessionId: 's' });
  assert.doesNotThrow(() => bus.emit('chat:stream-progress', 's', {}));
  detach();
  replay = [{}];
  assert.throws(() => subscribe({ operationId: 'op', targetSessionId: 's' }), caught => caught === error);
  assert.equal(bus.listenerCount('chat:stream-progress'), 1);
});

test('dispatch progress subscription requires a real bus', () => {
  assert.throws(() => createDispatchProgressSubscription({}), /requires a bus/);
});

require('node:test')('67f54869 differential: dispatch/progress', async () => {
  const { compare } = require('./helpers/compare-leaf-hosts');
  await compare('dispatch/progress.js', api => {
    const trace = [];
    const reducer = api.createSafeProgressReducer(update => { trace.push(update); if (trace.length === 1) throw Error('listener'); });
    for (const text of ['x','x','xy','']) {
      reducer.push({ type: 'assistant', message: { textSnapshot: true, content: [{ type: 'text', text }] } });
      reducer.push({ type: 'part_delta', delta: { type: 'thinking_delta', thinking: text } });
    }
    reducer.push({ type: 'assistant', message: {
      content: [{ type: 'text', text: 'ab' }],
      get textSnapshot() {
        reducer.push({ type: 'assistant', message: { content: [{ type: 'text', text: 'a' }] } });
        return true;
      },
    } });
    return trace;
  }, require('../src/native/binding').dispatchProgress);
});

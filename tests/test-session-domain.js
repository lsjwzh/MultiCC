'use strict';

const assert = require('node:assert/strict');
const fs = require('fs');
const os = require('os');
const path = require('path');
const test = require('node:test');

const { assertTestDir } = require('../src/native/binding').appPaths;
const { createChatHistoryService } = require('../src/native/binding').chatHistoryService;
const { createChatHistoryFileRepository } = require('./helpers/native-chat-history-repository');
const { createSessionQueryService } = require('../src/native/binding').sessionQueries.query;
const { createSessionStateService, transitionSessionState } = require('../src/native/binding').getNative().sessionStateApi();
const { createWorkspaceService } = require('../src/native/binding').sessionQueries.workspace;

function assertNoSensitiveKeys(value) {
  const forbidden = /(?:token|secret|password|stack|(?:^|_)path|cwd|nativeSessionId|cliSessionId|worktree)/i;
  if (Array.isArray(value)) return value.forEach(assertNoSensitiveKeys);
  if (!value || typeof value !== 'object') return;
  for (const [key, child] of Object.entries(value)) {
    assert.doesNotMatch(key, forbidden);
    assertNoSensitiveKeys(child);
  }
}

test('session query projects only the bounded public DTO', () => {
  const source = [{
    id: 's1', dirId: 'd1', cli: 'codex', kind: 'chat', label: 'safe',
    provider: 'p1', autoCommit: true, createdAt: 1000,
    token: 'do-not-leak', nativeSessionId: 'native', cliSessionId: 'native-2',
    cwd: '/private/project', worktreePath: '/private/worktree', stack: 'trace',
  }, { id: '__aux__', type: 'aux', dirId: 'd1' }, {
    id: 'task-slot', type: 'worker', kind: 'chat', dirId: 'd1',
    taskExecutionSlot: true,
  }];
  const service = createSessionQueryService({
    records: { list: () => source, get: id => source.find(item => item.id === id) },
    runtime: { read: () => ({
      effectiveModel: 'gpt-safe', effectiveEffort: 'high', active: true, clients: 2,
      lastActivity: 2000, mergeState: { ahead: 1, dirty: true },
      token: 'runtime-secret', cwd: '/runtime/path',
    }) },
  });
  const list = service.list({ dirId: 'd1' });
  assert.equal(list.length, 1);
  assert.equal(list[0].id, 's1');
  assert.equal(list[0].effectiveModel, 'gpt-safe');
  assert.equal(list[0].clients, 2);
  assert.equal(service.get('__aux__'), null);
  assert.equal(
    service.get('task-slot', { includeHidden: true }),
    null,
    'generic hidden-session access must not implicitly expose TaskRun slots',
  );
  assert.equal(
    service.get('task-slot', { includeTaskExecutionSlots: true }).id,
    'task-slot',
    'internal callers must opt into the execution-pool namespace explicitly',
  );
  assert.deepEqual(
    service.list({ dirId: 'd1', includeHidden: true }).map(session => session.id).sort(),
    ['__aux__', 's1'],
  );
  assertNoSensitiveKeys(list);
});

test('legacy and v1 presenters reuse one canonical session context', () => {
  const source = [{ id: 's1', dirId: 'd1', cli: 'codex', kind: 'chat', createdAt: 10 }];
  let runtimeReads = 0;
  const service = createSessionQueryService({
    records: { list: () => source, get: id => source.find(item => item.id === id) },
    runtime: { read: () => {
      runtimeReads += 1;
      return { active: true, clients: 3, lastActivity: new Date(20), effectiveModel: 'gpt-test' };
    } },
  });
  const contexts = service.listContexts({ dirId: 'd1' });
  const v1 = service.presentContext(contexts[0]);
  const legacy = service.presentContext(contexts[0], ({ record, runtime }) => ({
    id: record.id, cli: record.cli, active: runtime.active,
    clients: runtime.clients, lastActivity: runtime.lastActivity,
    legacyOnly: 'preserved',
  }));
  assert.equal(runtimeReads, 1, 'both presenters consume the same runtime snapshot');
  assert.deepEqual(
    JSON.parse(JSON.stringify({
      id: legacy.id, cli: legacy.cli, active: legacy.active,
      clients: legacy.clients, lastActivity: legacy.lastActivity,
    })),
    { id: v1.id, cli: v1.cli, active: v1.active, clients: v1.clients, lastActivity: v1.lastActivity },
  );
  assert.equal(legacy.legacyOnly, 'preserved');
  assert.equal(v1.legacyOnly, undefined);
});

test('workspace aggregation selects safe facts and never exposes directory/session internals', () => {
  const session = {
    id: 's1', dirId: 'd1', type: 'session', cli: 'claude', kind: 'chat', label: null,
    model: null, effectiveModel: null, effort: null, effectiveEffort: null, agent: null,
    provider: null, subagent: null, autoCommit: false,
    createdAt: null, lastActivity: null, clients: 0, active: false, mergeState: null,
  };
  const service = createWorkspaceService({
    sessionQuery: {
      listContexts: ({ dirId }) => dirId === 'd1'
        ? [{ record: { id: 's1', dirId: 'd1' }, runtime: {} }]
        : [],
      presentContext: () => session,
    },
    directories: {
      get: id => id === 'd1' ? { id: 'd1', name: 'Workspace', path: '/secret/root', token: 'x' } : null,
      list: () => [{ id: 'd1', name: 'Workspace', path: '/secret/root' }],
    },
    workspaceFacts: { read: () => ({
      status: 'running', lastActivity: 3000, runStartedAt: 2000,
      pendingNotes: 2,
      summary: 'token=summary-secret at /Users/private/project/server.js',
      goal: 'Bearer goal-secret from C:\\private\\project\\secret.txt',
      phase: 'implementation',
      currentFile: '/secret/file', stack: 'trace', token: 'x', invalid: { stack: 'trace' },
    }) },
  });
  const snapshot = service.snapshot('d1');
  assert.equal(snapshot.count, 1);
  assert.equal(snapshot.sessions[0].status, 'running');
  assert.equal(snapshot.sessions[0].pendingNotes, 2);
  assert.deepEqual(snapshot.directory, { id: 'd1', label: 'Workspace' });
  assertNoSensitiveKeys(snapshot);
  const wire = JSON.stringify(snapshot);
  for (const forbidden of ['summary-secret', 'goal-secret', '/Users/', 'C:\\\\private']) {
    assert.equal(wire.includes(forbidden), false, `workspace text redacts ${forbidden}`);
  }
  assert.equal(snapshot.sessions[0].summary.includes('[redacted]'), true);
  assert.equal(snapshot.sessions[0].goal.includes('[path]'), true);
  assert.equal(service.fleet().count, 1);
});

test('legacy and v1 workspace views consume the same canonical session and facts', () => {
  const record = { id: 's1', dirId: 'd1', cli: 'claude', kind: 'chat' };
  const runtime = { active: true, clients: 2 };
  const bounded = {
    id: 's1', dirId: 'd1', cli: 'claude', kind: 'chat', label: null,
    model: null, effectiveModel: null, effort: null, effectiveEffort: null,
    agent: null, provider: null, subagent: null, autoCommit: false,
    createdAt: null, lastActivity: null, clients: 2,
    active: true, mergeState: null,
  };
  const query = {
    listContexts: () => [{ record, runtime }],
    presentContext: () => bounded,
  };
  const facts = { status: 'succeeded', lastActivity: 99, pendingNotes: 4 };
  const service = createWorkspaceService({
    sessionQuery: query,
    directories: { get: () => ({ id: 'd1', label: 'D' }), list: () => [{ id: 'd1', label: 'D' }] },
    workspaceFacts: { read: () => facts },
  });
  const v1 = service.snapshot('d1').sessions[0];
  const legacy = service.snapshot('d1', { presenter: ({ session, facts: projectedFacts }) => ({
    id: session.record.id, active: session.runtime.active,
    clients: session.runtime.clients, status: projectedFacts.status,
    pendingNotes: projectedFacts.pendingNotes, legacyOnly: true,
  }) }).sessions[0];
  assert.deepEqual(
    { id: legacy.id, active: legacy.active, clients: legacy.clients, status: legacy.status, pendingNotes: legacy.pendingNotes },
    { id: v1.id, active: v1.active, clients: v1.clients, status: v1.status, pendingNotes: v1.pendingNotes },
  );
  assert.equal(v1.status, 'succeeded', 'turn success remains distinct from task lifecycle completion');
});

test('session state transitions preserve run segments and outstanding work reads background', () => {
  const started = transitionSessionState(null, { status: 'thinking' }, { now: 100 });
  assert.deepEqual(started.state, { status: 'thinking', lastActivity: 100, runStartedAt: 100, runEndedAt: null });
  const editing = transitionSessionState(started.state, { status: 'editing' }, { now: 120 });
  assert.equal(editing.state.runStartedAt, 100);
  // A finished run that still has a dispatch/callback outstanding is a BACKGROUND
  // wait: something outside this conversation owes us an answer, the user owes
  // nothing. Folding it into `waiting` is what put 「等待回答」 on those cards.
  const waiting = transitionSessionState(editing.state, { status: 'succeeded' }, { now: 150, pendingWork: true });
  assert.deepEqual(waiting.state, { status: 'background', lastActivity: 150, runStartedAt: 100, runEndedAt: 150 });
  assert.notEqual(waiting.state.status, 'waiting');
  // A request that is already a wait, a fault or a live run is never masked.
  assert.equal(
    transitionSessionState(editing.state, { status: 'waiting' }, { now: 150, pendingWork: true }).state.status,
    'waiting',
  );
  assert.equal(
    transitionSessionState(editing.state, { status: 'error' }, { now: 150, pendingWork: true }).state.status,
    'error',
  );
  assert.equal(
    transitionSessionState(editing.state, { status: 'editing' }, { now: 150, pendingWork: true }).state.status,
    'editing',
  );
  const service = createSessionStateService({ clock: () => 200, hasPendingWork: id => id === 's1' });
  assert.equal(service.transition('s1', waiting.state, { status: 'idle' }).state.status, 'background');
  assert.equal(service.transition('s2', waiting.state, { status: 'idle' }).state.status, 'idle');
  assert.throws(() => transitionSessionState(null, { status: 'unknown' }), /unsupported status/);
});

test('chat history normalizes, removes interim messages and deduplicates final assistant replies', () => {
  const store = new Map();
  let sequence = 0;
  const service = createChatHistoryService({
    history: {
      read: id => store.get(id) || [],
      write: (id, messages) => store.set(id, messages),
      deleteSession: id => store.delete(id),
      hasPersistedDelivery: (id, deliveryId) => (store.get(id) || []).some(message =>
        message.deliveryId === deliveryId || message.clientMsgId === deliveryId),
    },
    idFactory: () => `m${++sequence}`,
    clock: () => 1000 + sequence,
    maxMessages: 3,
  });
  service.append('s1', { role: 'user', content: 'hi' });
  service.append('s1', { role: 'assistant', content: 'partial', _interim: true });
  service.append('s1', { role: 'assistant', content: 'final', tools: [{ name: 'x' }] });
  const deduped = service.append('s1', {
    role: 'assistant', content: 'final', tools: [{ name: 'x' }], usage: { output: 3 }, durationMs: 20,
  });
  assert.equal(deduped.deduplicated, true);
  assert.equal(deduped.messages.length, 2);
  assert.deepEqual(deduped.message.usage, { output: 3 });
  service.append('s1', { role: 'user', content: [{ type: 'thinking', thinking: '   ' }, { type: 'text', text: 'ok' }] });
  service.append('s1', { role: 'assistant', content: 'next' });
  assert.equal(service.read('s1').length, 4);
  assert.equal(service.read('s1')[0].id, service.read('s1')[0].id);
  assert.equal(service.read('s1')[2].content.length, 1);
  assert.equal(service.paginate('s1', { limit: 2 }).messages.length, 2);
  assert.equal(service.remove('s1', service.read('s1')[0].id).removed, true);
  assert.equal(service.latestAssistantAt('s1').getTime() > 0, true);
});

test('chat history drops the legacy Thinking result copy but keeps real results', () => {
  const store = new Map([['s1', [
    { id: 'u1', role: 'user', content: 'hi' },
    { id: 'a1', role: 'assistant', content: 'ok', tools: [
      { name: 'Thinking', id: 't1', input: { text: 'reasoning' }, result: 'reasoning' },
      { name: 'Thinking', id: 't2', input: { text: 'a' }, result: 'different' },
      { name: 'read', id: 'r1', input: { text: 'same' }, result: 'same' },
    ] },
  ]]]);
  const service = createChatHistoryService({
    history: {
      read: id => store.get(id) || [],
      write: (id, messages) => store.set(id, messages),
      deleteSession: id => store.delete(id),
      hasPersistedDelivery: () => false,
    },
    idFactory: () => 'gen',
  });
  const [thinking, unequal, read] = service.read('s1')[1].tools;
  assert.equal('result' in thinking, false);
  assert.equal(thinking.input.text, 'reasoning');
  assert.equal(unequal.result, 'different');
  assert.equal(read.result, 'same');
});

test('chat history dedups a 🔇-nudge-separated retry and keeps only the latest reply', () => {
  const store = new Map();
  let sequence = 0;
  const service = createChatHistoryService({
    history: {
      read: id => store.get(id) || [],
      write: (id, messages) => store.set(id, messages),
      deleteSession: id => store.delete(id),
      hasPersistedDelivery: () => false,
    },
    idFactory: () => `m${++sequence}`,
    clock: () => 1000 + sequence,
    maxMessages: 100,
  });
  const LONG = '好，明确了：那个被撤销的任务不用管，现在继续 runState 同步（删 busy 短路）任务。';
  service.append('s1', { role: 'assistant', content: LONG, usage: { input: 100 } });
  service.append('s1', { role: 'user', content: '🔇【判定未知中断】请继续刚才未完成的任务' });
  service.append('s1', { role: 'assistant', content: LONG, usage: { input: 200 } });
  service.append('s1', { role: 'user', content: '🔇【判定未知中断】请继续刚才未完成的任务' });
  service.append('s1', { role: 'assistant', content: LONG, usage: { input: 300 } });
  const after = service.read('s1');
  // Only the latest assistant survives; the two older copies are folded.
  const assistants = after.filter(m => m.role === 'assistant');
  assert.equal(assistants.length, 1, 'three same replies separated by 🔇 nudge collapse to one');
  assert.equal(assistants[0].usage.input, 300, 'the kept copy is the latest');
});

test('chat history does NOT dedup two same replies separated by a real user message', () => {
  const store = new Map();
  let sequence = 0;
  const service = createChatHistoryService({
    history: { read: id => store.get(id) || [], write: (id, m) => store.set(id, m), deleteSession: id => store.delete(id), hasPersistedDelivery: () => false },
    idFactory: () => `m${++sequence}`,
    clock: () => 1000 + sequence,
    maxMessages: 100,
  });
  const LONG = '这是一个足够长的相同回复内容用于测试去重护栏逻辑abcdef';
  service.append('s1', { role: 'assistant', content: LONG });
  service.append('s1', { role: 'user', content: '再问一次相同的问题' }); // real user, NOT 🔇
  service.append('s1', { role: 'assistant', content: LONG });
  const after = service.read('s1');
  assert.equal(after.filter(m => m.role === 'assistant').length, 2, 'two independent answers to two real user turns stay');
});

test('chat history prefix-containment dedups a longer retry that starts with the older reply', () => {
  const store = new Map();
  let sequence = 0;
  const service = createChatHistoryService({
    history: { read: id => store.get(id) || [], write: (id, m) => store.set(id, m), deleteSession: id => store.delete(id), hasPersistedDelivery: () => false },
    idFactory: () => `m${++sequence}`,
    clock: () => 1000 + sequence,
    maxMessages: 100,
  });
  const SHORT_OK = '好的，明白了。'; // < 16 chars, below the length guard
  const PREV = '第一段足够长的回复内容用于前缀包含判定测试场景一二三四五六';
  service.append('s1', { role: 'assistant', content: PREV });
  service.append('s1', { role: 'user', content: '🔇请继续' });
  // latest starts with PREV and adds more — a longer retry version
  service.append('s1', { role: 'assistant', content: PREV + '，接着补充新内容。' });
  const after = service.read('s1');
  assert.equal(after.filter(m => m.role === 'assistant').length, 1, 'older reply folded into the longer latest');
  // Short content below 16-char guard must NOT match via startsWith:
  service.append('s1', { role: 'user', content: '🔇请继续' });
  service.append('s1', { role: 'assistant', content: SHORT_OK + '，更多' }); // prev SHORT_OK<16 -> no dedup
  assert.equal(after.filter(m => m.role === 'assistant').length, 1);
  const after2 = service.read('s1');
  assert.equal(after2.filter(m => m.role === 'assistant').length, 2, 'short-content startsWith below length guard does not dedup');
});

test('chat history upserts one interim message and preserves its id', () => {
  const store = new Map();
  let sequence = 0;
  const service = createChatHistoryService({
    history: {
      read: id => store.get(id) || [],
      write: (id, messages) => store.set(id, messages),
      deleteSession: id => store.delete(id),
      hasPersistedDelivery: () => false,
    },
    idFactory: () => `m${++sequence}`,
    clock: () => 1000 + sequence,
  });
  const first = service.upsertInterim('s1', { content: 'partial' });
  const second = service.upsertInterim('s1', { content: 'longer partial', id: 'must-not-replace-visible-id' });
  assert.equal(first.replaced, false);
  assert.equal(second.replaced, true);
  assert.equal(second.messages.length, 1);
  assert.equal(second.message.id, first.message.id);
  assert.equal(second.message.content, 'longer partial');
  assert.equal(second.message._interim, true);
  const final = service.append('s1', { role: 'assistant', content: 'final' });
  assert.equal(final.messages.length, 1);
  assert.equal(final.messages[0].content, 'final');
  assert.equal(final.messages[0]._interim, undefined);
  const stale = service.upsertInterim('s1', { content: 'final' });
  assert.equal(stale.ignored, true);
  assert.equal(service.read('s1').length, 1);

  const continuation = service.upsertInterim('s1', { content: 'system continuation without a visible user message' });
  assert.equal(continuation.ignored, undefined);
  assert.equal(continuation.messages.length, 2);
  assert.equal(continuation.messages[1]._interim, true);
});

test('chat history read migrates final-then-stale-interim duplicates', () => {
  const store = new Map([['s1', [
    { id: 'final-1', role: 'assistant', content: 'same cumulative reply', ts: 10 },
    { id: 'interim-2', role: 'assistant', content: 'same cumulative reply', ts: 15, _interim: true },
  ]]]);
  const service = createChatHistoryService({
    history: {
      read: id => store.get(id) || [],
      write: (id, messages) => store.set(id, messages),
      deleteSession: id => store.delete(id),
      hasPersistedDelivery: () => false,
    },
    idFactory: () => 'unused',
  });

  assert.deepEqual(service.read('s1').map(message => message.id), ['final-1']);
});

test('chat history preserves a different interim after a final for system continuation', () => {
  const store = new Map([['s1', [
    { id: 'final-1', role: 'assistant', content: 'finished visible turn', ts: 10 },
    { id: 'interim-2', role: 'assistant', content: 'injected continuation', ts: 20, _interim: true },
  ]]]);
  const service = createChatHistoryService({
    history: {
      read: id => store.get(id) || [],
      write: (id, messages) => store.set(id, messages),
      deleteSession: id => store.delete(id),
      hasPersistedDelivery: () => false,
    },
    idFactory: () => 'unused',
  });

  assert.deepEqual(service.read('s1').map(message => message.id), ['final-1', 'interim-2']);
});

test('chat history pagination fails closed for an unknown before cursor', () => {
  const messages = [
    { id: 'm1', role: 'user', content: 'one' },
    { id: 'm2', role: 'assistant', content: 'two' },
  ];
  const service = createChatHistoryService({
    history: {
      read: () => messages,
      write: () => {},
      deleteSession: () => false,
      hasPersistedDelivery: () => false,
    },
    idFactory: () => 'unused',
  });
  assert.deepEqual(service.paginate('s1', { before: 'missing', limit: 30 }), {
    messages: [], hasMore: false, before: null,
  });
});

test('chat history retention policy bounds display pages while preserving the complete source', () => {
  const store = new Map();
  let sequence = 0;
  const service = createChatHistoryService({
    history: {
      read: id => store.get(id) || [],
      write: (id, messages) => store.set(id, messages),
      deleteSession: id => store.delete(id),
      hasPersistedDelivery: () => false,
    },
    idFactory: () => `m${++sequence}`,
    retentionPolicy: sessionId => sessionId === '__aux__' ? 2 : { maxMessages: 4 },
  });
  service.append('__aux__', { role: 'user', content: 'one' });
  service.append('__aux__', { role: 'assistant', content: 'two' });
  const aux = service.append('__aux__', { role: 'user', content: 'three' });
  assert.deepEqual(aux.dropped, []);
  assert.deepEqual(aux.messages.map(message => message.content), ['one', 'two', 'three']);
  assert.deepEqual(service.paginate('__aux__', { limit: 100 }).messages.map(m => m.content), ['two', 'three']);

  const normal = service.replace('s1', [1, 2, 3, 4, 5].map(number => ({
    role: number % 2 ? 'user' : 'assistant', content: String(number), id: `n${number}`,
  })));
  assert.deepEqual(normal.dropped, []);
  assert.deepEqual(normal.messages.map(message => message.content), ['1', '2', '3', '4', '5']);
  assert.deepEqual(service.paginate('s1', { limit: 100 }).messages.map(m => m.content), ['2', '3', '4', '5']);
});

test('chat history write failure leaves the committed cache unchanged', () => {
  const store = new Map([['s1', [{ id: 'm1', role: 'user', content: 'committed' }]]]);
  let failWrites = false;
  const service = createChatHistoryService({
    history: {
      read: id => store.get(id) || [],
      write: (id, messages) => {
        if (failWrites) throw new Error('disk full');
        store.set(id, messages);
      },
      deleteSession: id => store.delete(id),
      hasPersistedDelivery: () => false,
    },
    idFactory: () => 'm2',
  });
  assert.equal(service.read('s1')[0].content, 'committed');
  failWrites = true;
  assert.throws(() => service.append('s1', { role: 'assistant', content: 'not committed' }), /disk full/);
  assert.deepEqual(service.read('s1').map(message => message.content), ['committed']);
});

test('chat history post-persist ports run only after durable write and cannot roll back it', () => {
  const store = new Map();
  const order = [];
  const callbackErrors = [];
  let failWrites = false;
  const service = createChatHistoryService({
    history: {
      read: id => store.get(id) || [],
      write: (id, messages) => {
        order.push('write');
        if (failWrites) throw new Error('injected write failure');
        store.set(id, messages);
      },
      deleteSession: id => store.delete(id),
      hasPersistedDelivery: (id, deliveryId) => (store.get(id) || []).some(message =>
        message.deliveryId === deliveryId || message.clientMsgId === deliveryId),
    },
    idFactory: () => 'm1',
    postPersist: event => {
      order.push(`global:${event.type}`);
      assert.equal(Object.isFrozen(event), true);
    },
    onPostPersistError: error => callbackErrors.push(error.message),
  });
  service.append('s1', { role: 'user', content: 'committed', deliveryId: 'delivery-1' }, {
    afterCommit: () => { order.push('local'); throw new Error('broadcast failed'); },
  });
  assert.deepEqual(order, ['write', 'global:append', 'local']);
  assert.deepEqual(callbackErrors, ['broadcast failed']);
  assert.equal(service.containsDelivery('s1', 'delivery-1'), true);
  assert.equal(service.hasPersistedDelivery('s1', 'delivery-1'), true);

  failWrites = true;
  assert.throws(() => service.append('s1', { role: 'assistant', content: 'not committed' }, {
    afterCommit: () => order.push('must-not-run'),
  }), /injected write failure/);
  assert.equal(order.includes('must-not-run'), false);
  assert.deepEqual(service.read('s1').map(message => message.content), ['committed']);
});

test('chat history deletes the repository before invalidating its cache', () => {
  let stored = [{ id: 'm1', role: 'user', content: 'first' }];
  let failDelete = true;
  const service = createChatHistoryService({
    history: {
      read: () => stored,
      write: (_id, messages) => { stored = messages; },
      deleteSession: () => {
        if (failDelete) throw new Error('delete denied');
        stored = [];
        return true;
      },
      hasPersistedDelivery: () => false,
    },
    idFactory: () => 'm2',
  });
  service.read('s1');
  stored = [{ id: 'external', role: 'user', content: 'external replacement' }];
  assert.throws(() => service.deleteSession('s1'), /delete denied/);
  assert.deepEqual(service.read('s1').map(message => message.content), ['first']);
  failDelete = false;
  assert.equal(service.deleteSession('s1'), true);
  assert.deepEqual(service.read('s1'), []);
});

// Real fs. The native repository only has one door, so the tests tell the two
// write strategies apart by inode: an atomic rewrite renames a fresh temp file
// over the target (new inode), while append/truncate keeps the existing file.
function transcriptHarness(t, prefix) {
  const root = assertTestDir(fs.mkdtempSync(path.join(os.tmpdir(), prefix)));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const repository = createChatHistoryFileRepository({ dataDir: root });
  const lines = sessionId => fs.readFileSync(repository.fileFor(sessionId), 'utf8')
    .split('\n').filter(Boolean);
  const inode = sessionId => {
    try { return fs.statSync(repository.fileFor(sessionId)).ino; }
    catch (error) { if (error.code === 'ENOENT') return null; throw error; }
  };
  return { repository, lines, inode };
}

test('appending a message extends the transcript instead of rewriting it', (t) => {
  const { repository, inode, lines } = transcriptHarness(t, 'multicc-history-append-');
  const first = { id: 'a', role: 'user', content: 'one' };
  const second = { id: 'b', role: 'assistant', content: 'two' };

  repository.write('s1', [first]);
  const created = inode('s1');
  assert.notEqual(created, null, 'the first write has to materialize the file');

  repository.write('s1', [first, second]);
  assert.equal(inode('s1'), created, 'appending must not rewrite the whole transcript');
  assert.equal(lines('s1').length, 2);
  assert.deepEqual(repository.read('s1'), [first, second]);

  // The streaming interim save replaces the trailing message over and over;
  // that is the write this whole design exists for.
  const interimA = { id: 'c', role: 'assistant', content: 'partial…', _interim: true };
  const interimB = { id: 'c', role: 'assistant', content: 'partial… more', _interim: true };
  repository.write('s1', [first, second, interimA]);
  const appended = inode('s1');
  repository.write('s1', [first, second, interimB]);
  assert.equal(inode('s1'), appended, 'replacing the trailing message truncates and appends');
  assert.equal(lines('s1').length, 3, 'the superseded interim leaves no residue');
  assert.deepEqual(repository.read('s1'), [first, second, interimB]);

  // Trimming from the front cannot be expressed as a tail edit.
  repository.write('s1', [second, interimB]);
  assert.notEqual(inode('s1'), appended, 'a front trim falls back to the full rewrite');
  assert.deepEqual(repository.read('s1'), [second, interimB]);
});

test('an interrupted append loses only its own line; real corruption still surfaces', (t) => {
  const { repository } = transcriptHarness(t, 'multicc-history-torn-');
  const first = { id: 'a', role: 'user', content: 'one', deliveryId: 'd1' };
  repository.write('s1', [first, { id: 'b', role: 'assistant', content: 'two' }]);

  // A crash mid-append can only leave a partial final line — the same message
  // the previous rename-based write would also have lost.
  const file = repository.fileFor('s1');
  fs.appendFileSync(file, '{"id":"c","role":"assis');
  assert.deepEqual(repository.read('s1').map(m => m.id), ['a', 'b']);
  assert.equal(repository.hasPersistedDelivery('s1', 'd1'), true,
    'the delivery proof survives a torn tail');

  // A damaged line that is not the tail is corruption and must not be silently
  // dropped — the outbox treats this read as proof a delivery reached disk.
  fs.writeFileSync(file, '{"id":"a"}\nnot json at all\n{"id":"c"}\n', { mode: 0o600 });
  assert.throws(() => repository.readStrict('s1'), { code: 'CHAT_HISTORY_CORRUPT' });
  assert.throws(() => repository.hasPersistedDelivery('s1', 'd1'), { code: 'CHAT_HISTORY_CORRUPT' });

  // A file that yields nothing parseable is corrupt, not torn.
  fs.writeFileSync(file, '{corrupt json', { mode: 0o600 });
  assert.throws(() => repository.readStrict('s1'));
  assert.deepEqual(repository.read('s1'), []);
});

test('legacy JSON-array transcripts stay readable and convert on the next write', (t) => {
  const { repository, inode, lines } = transcriptHarness(t, 'multicc-history-legacy-');
  const legacy = [{ id: 'a', role: 'user', content: 'one' }];
  fs.mkdirSync(repository.root, { recursive: true, mode: 0o700 });
  fs.writeFileSync(repository.fileFor('s1'), JSON.stringify(legacy, null, 2), { mode: 0o600 });
  const before = inode('s1');

  assert.deepEqual(repository.read('s1'), legacy, 'pre-JSONL files still load');
  assert.equal(repository.hasPersistedDelivery('s1', 'nope'), false);

  const next = [...legacy, { id: 'b', role: 'assistant', content: 'two' }];
  repository.write('s1', next);
  assert.notEqual(inode('s1'), before, 'an untracked file is rewritten, which migrates it');
  assert.equal(lines('s1').length, 2, 'the file is JSONL afterwards');
  assert.deepEqual(repository.read('s1'), next);
});

test('a transcript touched by anything else is rewritten rather than appended to', (t) => {
  const { repository, inode, lines } = transcriptHarness(t, 'multicc-history-foreign-');
  const first = { id: 'a', role: 'user', content: 'one' };
  repository.write('s1', [first]);
  const before = inode('s1');
  assert.notEqual(before, null);

  // Another writer (a second process, a restore, a manual edit) invalidates the
  // recorded offsets; appending onto them would corrupt the file.
  fs.appendFileSync(repository.fileFor('s1'), `${JSON.stringify({ id: 'x' })}\n`);
  repository.write('s1', [first, { id: 'b', role: 'assistant', content: 'two' }]);
  assert.notEqual(inode('s1'), before, 'a size mismatch forces the safe path');
  assert.equal(lines('s1').length, 2);
  assert.deepEqual(repository.read('s1').map(m => m.id), ['a', 'b']);
});

test('MULTICC_HISTORY_APPEND=0 restores full-rewrite-only writes', (t) => {
  const root = assertTestDir(fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-history-killswitch-')));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const repository = createChatHistoryFileRepository({ dataDir: root, appendEnabled: false });
  const inode = () => fs.statSync(repository.fileFor('s1')).ino;
  const first = { id: 'a', role: 'user', content: 'one' };
  repository.write('s1', [first]);
  const created = inode();
  repository.write('s1', [first, { id: 'b', role: 'assistant', content: 'two' }]);
  assert.notEqual(inode(), created, 'every write goes through the atomic rewrite');
  assert.deepEqual(repository.read('s1').map(m => m.id), ['a', 'b'],
    'both modes read and write the same files');
});

test('chat history file adapter stays under the supplied data root and writes privately', (t) => {
  const root = assertTestDir(fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-history-port-')));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const repository = createChatHistoryFileRepository({ dataDir: root });
  repository.write('../unsafe', [{ role: 'user', content: 'safe' }]);
  assert.equal(repository.fileFor('../unsafe').startsWith(path.join(root, 'chat_history') + path.sep), true);
  assert.deepEqual(repository.read('../unsafe'), [{ role: 'user', content: 'safe' }]);
  assert.equal(fs.statSync(repository.root).mode & 0o777, 0o700);
  assert.equal(fs.statSync(repository.fileFor('../unsafe')).mode & 0o777, 0o600);
  assert.deepEqual(repository.listSessionIds(), ['___unsafe']);
  assert.equal(repository.renameSession('../unsafe', 'renamed'), true);
  assert.equal(repository.renameSession('../unsafe', 'renamed-again'), false);
  assert.deepEqual(repository.listSessionIds(), ['renamed']);
  assert.equal(fs.statSync(repository.fileFor('renamed')).mode & 0o777, 0o600);
});

test('chat history file adapter strictly proves persisted deliveries and deletes sessions', (t) => {
  const root = assertTestDir(fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-history-delivery-')));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const repository = createChatHistoryFileRepository({ dataDir: root });
  assert.equal(repository.hasPersistedDelivery('s1', 'delivery-1'), false);
  repository.write('s1', [{ role: 'user', content: 'safe', deliveryId: 'delivery-1' }]);
  assert.equal(repository.hasPersistedDelivery('s1', 'delivery-1'), true);
  assert.equal(repository.hasPersistedDelivery('s1', 'missing'), false);

  fs.writeFileSync(repository.fileFor('s1'), '{corrupt json', { mode: 0o600 });
  assert.throws(() => repository.hasPersistedDelivery('s1', 'delivery-1'));
  assert.equal(repository.read('s1').length, 0);

  repository.write('s1', [{ role: 'user', content: 'restored', clientMsgId: 'client-1' }]);
  assert.equal(repository.hasPersistedDelivery('s1', 'client-1'), true);
  assert.equal(repository.deleteSession('s1'), true);
  assert.equal(repository.deleteSession('s1'), false);
});

test('chat history delivery proof propagates permission errors and bypasses service cache',
  { skip: typeof process.getuid === 'function' && process.getuid() === 0 }, (t) => {
  const root = assertTestDir(fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-history-denied-')));
  const file = path.join(root, 'chat_history', 's1.json');
  t.after(() => {
    try { fs.chmodSync(file, 0o600); } catch (_) {}
    fs.rmSync(root, { recursive: true, force: true });
  });
  const repository = createChatHistoryFileRepository({ dataDir: root });
  repository.write('s1', [{ role: 'user', content: 'safe', deliveryId: 'delivery-1' }]);
  assert.equal(repository.hasPersistedDelivery('s1', 'delivery-1'), true);
  assert.equal(repository.hasPersistedDelivery('s1', 'missing'), false);

  // A real read failure is not "no such delivery": it must surface.
  fs.chmodSync(file, 0o000);
  assert.throws(() => repository.hasPersistedDelivery('s1', 'delivery-1'), { code: 'EACCES' });
  fs.chmodSync(file, 0o600);

  let persisted = [];
  const service = createChatHistoryService({
    history: {
      read: () => [{ role: 'user', content: 'cached', deliveryId: 'cached-only' }],
      write: () => {},
      deleteSession: () => false,
      hasPersistedDelivery: (_sessionId, deliveryId) => persisted.some(message => message.deliveryId === deliveryId),
    },
    idFactory: () => 'm1',
  });
  service.read('s1');
  assert.equal(service.hasPersistedDelivery('s1', 'cached-only'), false);
  persisted = [{ deliveryId: 'disk-only' }];
  assert.equal(service.hasPersistedDelivery('s1', 'disk-only'), true);
});


test('native session transitions match the frozen policy over numeric and status boundaries', (t) => {
  // `now: undefined` falls back to Date.now() in both implementations, and the
  // two differential calls run in separate milliseconds; pin the clock so the
  // frozen policy comparison stays deterministic.
  const realNow = Date.now;
  Date.now = () => 1794182756492;
  t.after(() => { Date.now = realNow; });
  const old = require('./helpers/legacy-session-state-transition');
  const next = require('../src/native/binding').getNative().sessionStateApi();
  const statuses = [...old.SESSION_STATUSES, undefined, null, false, 4, '', 'unknown', '中文\ud800', 'a\0b', ['running'], Symbol('bad')];
  const numbers = [undefined, null, false, true, -0, 0, 1, -1, 3.5, NaN, Infinity, -Infinity, '', '2', 'bad', [], [3], 4n, new Date(50)];
  function outcome(fn) { try { const value = fn(); return { value, frozen: Object.isFrozen(value), stateFrozen: Object.isFrozen(value.state), keys: Object.keys(value.state) }; }
    catch (e) { return { error: e.constructor.name, message: e.message }; } }
  let comparisons = 0;
  for (const status of statuses) for (const now of numbers) for (const pendingWork of [false, true]) {
    const previous = { status: 'running', lastActivity: 20, runStartedAt: 10, runEndedAt: null };
    assert.deepEqual(outcome(() => next.transitionSessionState(previous, { status }, { now, pendingWork })),
      outcome(() => old.transitionSessionState(previous, { status }, { now, pendingWork })), `status/clock ${comparisons}`);
    comparisons++;
  }
  for (const value of numbers) for (const field of ['lastActivity', 'runStartedAt', 'runEndedAt']) {
    const previous = { status: 'running', lastActivity: 20, runStartedAt: 10, runEndedAt: null, [field]: value };
    for (const status of ['idle', 'running', 'waiting']) {
      assert.deepEqual(outcome(() => next.transitionSessionState(previous, { status }, { now: 100 })),
        outcome(() => old.transitionSessionState(previous, { status }, { now: 100 }))); comparisons++;
    }
  }
  assert.deepEqual(next.initialSessionState(), old.initialSessionState());
  console.log(`session transition differential: ${comparisons} cases`);
});

test('native session transition reads only selected fields in the original getter order', () => {
  const old = require('./helpers/legacy-session-state-transition');
  const next = require('../src/native/binding').getNative().sessionStateApi();
  function exercise(module, changedStatus) {
    const reads = []; let statusReads = 0;
    const previous = { get status() { reads.push('status'); return ++statusReads === 1 ? 'running' : changedStatus; },
      get lastActivity() { reads.push('activity'); return { valueOf() { reads.push('activity-number'); return 20; } }; },
      get runStartedAt() { reads.push('started'); return 10; }, get runEndedAt() { reads.push('ended'); return null; },
      get private() { throw Error('private field read'); } };
    const patch = { get status() { reads.push('patch'); return undefined; } };
    let value, error;
    try { value = module.transitionSessionState(previous, patch, { now: { valueOf() { reads.push('now'); return 100; } } }); }
    catch (e) { error = [e.constructor.name, e.message]; }
    return { reads, value, error };
  }
  for (const status of ['running', 'idle', undefined, null, 'bad', Symbol('x')]) {
    assert.deepEqual(exercise(next, status), exercise(old, status), String(status));
  }
});

test('held query identities preserve identical adjacent answers across history reload', () => {
  const store = new Map();
  const create = () => createChatHistoryService({
    history: {
      read: id => store.get(id) || [], write: (id, rows) => store.set(id, rows),
      deleteSession: id => store.delete(id), hasPersistedDelivery: () => false,
    }, idFactory: () => 'unused', clock: () => 1000,
  });
  const history = create();
  history.append('s', { id: 't1:held:1', heldResultId: 't1:held:1', role: 'assistant', content: '相同的回答' });
  history.append('s', { id: 't1:held:2', heldResultId: 't1:held:2', role: 'assistant', content: '相同的回答' });
  assert.equal(store.get('s').length, 2);
  assert.equal(create().read('s').length, 2);
});

test('public session text redacts before truncating in UTF-16 units', () => {
  const { sanitizePublicText } = require('../src/native/binding').getSessionDto();
  assert.equal(sanitizePublicText('Bearer demo sk-abcdefgh token=x C:\\home\\a.txt /demo/path'), 'Bearer [redacted] [redacted] token=[redacted] [path] [path]');
  assert.equal(sanitizePublicText('😀x', 1), '\ud83d');
  assert.equal(sanitizePublicText('\udfff/one/two!', -1), '\udfff[path]');
  assert.throws(() => sanitizePublicText('text', 2n), TypeError);
  const calls = [];
  assert.equal(sanitizePublicText({ toString() { calls.push('text'); return 'secret=demo'; } },
    { valueOf() { calls.push('max'); return 10; } }), 'secret=[re');
  assert.deepEqual(calls, ['text', 'max']);
  assert.equal(sanitizePublicText(null, { valueOf() { throw new Error('unused'); } }), null);
});

test('public DTO traversal follows live arrays, property deletion and passthrough identity', () => {
  const { assertDtoSafe, toSessionDto, unattendedDto, SUPPORTED_CLIS } = require('../src/native/binding').getSessionDto();
  const injected = [];
  injected.forEach = visit => visit({ cwd: 'fixture' }, 'tag');
  assert.throws(() => assertDtoSafe(injected), { message: 'sensitive DTO key at $[tag].cwd' });
  const emptied = [{ cwd: 'fixture' }];
  emptied.forEach = () => {};
  assert.equal(assertDtoSafe(emptied), emptied);
  const changed = { get first() { delete this.cwd; return 1; }, cwd: 'fixture' };
  assert.equal(assertDtoSafe(changed), changed);
  const marker = {};
  class CustomDate extends Date { toISOString() { return marker; } }
  SUPPORTED_CLIS.add(marker);
  try {
    const dto = toSessionDto({ id: 's', cli: marker, createdAt: new CustomDate(0) });
    assert.equal(dto.cli, marker);
    assert.equal(dto.createdAt, marker);
  } finally { SUPPORTED_CLIS.delete(marker); }
  const criteria = ['before'];
  criteria.slice = () => ['after'];
  assert.deepEqual(unattendedDto({ criteria }).criteria, ['after']);
});

const frozenSessionDto = require('./helpers/frozen-file-batch21/session-dto');
function sessionDtoOutcome(api, name, make) {
  const events = [];
  const args = make(events);
  try {
    const value = api[name](...args);
    if (name === 'assertDtoSafe') { assert.equal(value, args[0]); return { value: 'input identity', events }; }
    return { value, events };
  }
  catch (error) { return { thrown: error.name, message: error.message, events }; }
}
function compareSessionDto(name, make) {
  const candidate = require('../src/native/binding').getSessionDto();
  assert.deepEqual(sessionDtoOutcome(candidate, name, make), sessionDtoOutcome(frozenSessionDto, name, make), name);
}

test('frozen session DTO preserves public projections, primitive bounds and UTF-16', () => {
  for (const value of [undefined, null, false, true, 0, -0, NaN, Infinity, 1n, '', '😀\ud800', {}, [], Symbol('fixture')]) {
    compareSessionDto('sanitizePublicText', () => [value, 3]);
    compareSessionDto('unattendedDto', () => [value]);
    compareSessionDto('toSessionDto', () => [{ id: 's', label: value, clients: value, createdAt: value, mergeState: value, subagent: value, unattended: value }]);
  }
  for (const status of ['active','achieved','needs_human','exhausted','stopped','error','other']) {
    compareSessionDto('unattendedDto', () => [{ status, goal: 'g', criteria: ['a', null, 'b'], history: [null, { verdict: 'achieved', reason: 'done', at: 1 }], lastVerdict: { verdict: 'continue', reason: 'r', nextInstruction: 'next', humanReason: 'h', at: -1 }, stall: { sameInstruction: 2.9, auxFailures: -1, consecutiveFaults: '3' }, maxDurationMinutes: 5000, pausedBy: 'input', retryAt: 5, retryCategory: 'fault', evaluating: true }]);
  }
  compareSessionDto('toSessionDto', () => [{ id: 's', cli: 'codex', kind: 'chat', subagent: { providerId: 'p', model: 'm', effectiveModel: 'e', inherited: true }, mergeState: { ahead: '2', behind: -1, dirty: true, mergeReady: false, rebaseInProgress: true }, claudeWorkflow: false, preferSubtasks: true, workspaceState: 'thawing', autoCommit: false, providerSelection: { version: 1, mode: 'auto', protocol: 'openai_responses', candidates: [{ providerId: 'official', model: null, priority: 1, enabled: true }], maxAttempts: 2, sticky: true, allowCrossTrust: true } }]);
});

test('frozen session DTO agrees on live getters, array overrides and abrupt completion', () => {
  const watch = (events, value) => new Proxy(value, { get(target, key, receiver) { events.push(String(key)); return Reflect.get(target, key, receiver); } });
  compareSessionDto('toSessionDto', events => [watch(events, { id: 's', cli: 'codex', kind: 'chat', claudeWorkflow: true, preferSubtasks: false, subagent: watch(events, { providerId: 'p', model: 'm', inherited: true }), mergeState: watch(events, { ahead: 1, behind: 2 }), createdAt: new Date(0), lastActivity: 0, unattended: watch(events, { status: 'active', criteria: ['x'], history: [{ verdict: 'continue' }], lastVerdict: { verdict: 'achieved' }, stall: {}, pausedBy: 'user', retryCategory: 'capacity' }) })]);
  for (const name of ['toSessionDto', 'unattendedDto', 'assertDtoSafe']) compareSessionDto(name, events => [new Proxy({}, { get(_, key) { events.push(String(key)); throw new RangeError('sentinel'); }, ownKeys() { events.push('keys'); throw new RangeError('sentinel'); } })]);
  compareSessionDto('unattendedDto', events => [{ criteria: { get slice() { events.push('unused'); throw new Error('unused'); } }, history: [null, false, 0, { get at() { events.push('at'); return { valueOf() { events.push('number'); return 3; } }; } }] }]);
  compareSessionDto('assertDtoSafe', events => {
    const values = []; values.forEach = fn => { events.push('visit'); fn({ get value() { events.push('child'); return 1; } }, 'custom'); };
    return [values, { toString() { events.push('location'); return 'root'; } }];
  });
});

test('frozen DTO traversal snapshots object entries and preserves sparse array access', () => {
  compareSessionDto('assertDtoSafe', events => [{ get first() { events.push('first'); delete this.cwd; return { safe: true }; }, cwd: '/fixture' }]);
  compareSessionDto('assertDtoSafe', () => [{ nested: [{ password: 'fixture' }] }]);
  compareSessionDto('assertDtoSafe', events => { const values = [1, , 3]; Object.defineProperty(values, 0, { get() { events.push('zero'); values[1] = { ok: true }; return 1; } }); return [values]; });
  const candidate = require('../src/native/binding').getSessionDto();
  for (const name of ['SUPPORTED_CLIS','SUPPORTED_KINDS']) {
    assert.deepEqual([...candidate[name]], [...frozenSessionDto[name]]);
    const marker = {}; candidate[name].add(marker); frozenSessionDto[name].add(marker);
    try { compareSessionDto('toSessionDto', () => [{ id: 's', cli: marker, kind: marker }]); }
    finally { candidate[name].delete(marker); frozenSessionDto[name].delete(marker); }
  }
});

test('tmux startup awaits each terminal and reads the next session from the live tables', async () => {
  const { recoverTmuxSessions } = require('../src/native/binding').getNative();
  const sessions = new Map(), invalidSessions = new Map();
  const persistedSessions = new Map(['first', 'claimed', 'invalid', 'broken', 'last'].map(id =>
    [id, { kind: 'terminal', cli: 'codex' }]));
  const created = [], warnings = [], errors = [];
  const entered = Promise.withResolvers(), resume = Promise.withResolvers();
  const originalMessage = {};
  const failure = { message: originalMessage };
  const recovery = recoverTmuxSessions({
    prefix: 'multicc-', list: () => ['foreign', ...Array.from(persistedSessions.keys(), id => 'multicc-' + id)],
    sessions, persistedSessions, invalidSessions,
    async createSession(id) {
      created.push(id);
      if (id === 'first') { entered.resolve(); await resume.promise; }
      if (id === 'broken') throw failure;
    },
    logger: { log() {}, warn: msg => warnings.push(msg), error: (...args) => errors.push(args) },
  });
  await entered.promise;
  assert.deepEqual(created, ['first']);
  sessions.set('claimed', {});
  invalidSessions.set('invalid', 'duplicate path');
  resume.resolve();
  assert.equal(await recovery, undefined);
  assert.deepEqual(created, ['first', 'broken', 'last']);
  assert.deepEqual(warnings, ['[multicc] skipping recovery of invalid: duplicate path']);
  assert.equal(errors.length, 1);
  assert.equal(errors[0][0], '[multicc] Failed to recover session broken:');
  assert.equal(errors[0][1], originalMessage);
  assert.equal(await recoverTmuxSessions({ list: () => Promise.reject(failure) }), undefined);
});

'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { chatUrl, createTransportAdapter, resolve } = require('../public/chat-shell-entry');
const response = (body, status = 200) => ({ ok: status < 300, status, json: async () => body });

test('real task boot preserves resolved read-only and chat URLs with external mode', async () => {
  const vm = require('node:vm');
  const boot = fs.readFileSync(path.join(__dirname, '../public/chat-task-boot.js'), 'utf8');
  for (const readOnly of [true, false]) {
    for (const external of ['', '1']) {
      const replaced = [], errors = [], calls = [];
      const fetch = async route => {
        calls.push(route);
        if (route.endsWith('/chat-session')) return response(readOnly
          ? { ok: true, readOnly: true, sessionId: null, url: '/air?task=task-one' } : { ok: true, sessionId: 'bound' });
        if (route.endsWith('/tasks/resolve')) return response({ sessionId: 'execution' });
        return response({ id: 'sh_main' });
      };
      // chat.js 顶层 `const SHARE_MODE` 是 classic script 的全局词法绑定，boot 读它；
      // 这里按普通聊天页（非分享）注入。
      const context = { URL, SHARE_MODE: false, isReadOnly: () => false, _taskId: 'task-one', _sessionName: '',
        _params: new URLSearchParams({ task: 'task-one', air: '1', ...(external ? { external } : {}) }),
        window: { fetch, MultiCCChatShellEntry: { resolve, chatUrl } },
        location: { href: 'http://localhost:3000/chat.html?task=task-one', replace: target => replaced.push(target) },
        connect: () => assert.fail('task must resolve before connecting'),
        addSystemMsg: message => errors.push(message), statusEl: {},
      };
      await vm.runInNewContext(boot + '\nbootChatEntry();', context);
      assert.deepEqual(errors, []);
      assert.deepEqual(replaced, ['http://localhost:3000' + (readOnly
        ? '/chat.html?task=task-one&readOnly=1&air=1' : '/chat.html?session=execution&air=1') + (external ? '&external=1' : '')]);
      if (readOnly) assert.equal(calls.length, 1, 'read-only history must not create or select an execution');
    }
  }
});

test('ordinary chat remains in the full chat UI and task links resolve to the bound chat UI', async () => {
  const calls = [];
  const fetch = async (url, init) => {
    calls.push({ url, init });
    if (url.endsWith('/chat-session')) return response({ ok: true, sessionId: 'bound' });
    if (url.endsWith('/tasks/resolve')) return response({ id: 'task-one', title: 'Task one', sessionId: 'execution' });
    return response({ id: 'sh_main' });
  };
  assert.equal(await resolve({ sessionId: 'ordinary', fetch }), null);
  assert.equal(calls.length, 0, 'ordinary chat must connect without shell-page discovery');
  assert.equal(await resolve({ taskId: 'task-one', fetch }), '/chat.html?session=execution');
  assert.equal(calls.at(-1).url, '/api/task-shells/sh_main/tasks/resolve');
  assert.deepEqual(JSON.parse(calls.at(-1).init.body), { taskId: 'task-one' });
  assert.equal(chatUrl('execution', { external: '1' }), '/chat.html?session=execution&external=1');
  assert.equal(chatUrl('execution', { air: true }), '/chat.html?session=execution&air=1');
});

test('read-only task boot hydrates the original chat renderers without opening a socket', async () => {
  const vm = require('node:vm');
  const boot = fs.readFileSync(path.join(__dirname, '../public/chat-task-boot.js'), 'utf8');
  const hidden = new Map(), calls = [], rendered = {};
  const snapshot = { task: { title: 'Archived task' }, messages: [{ id: 'm1', role: 'assistant', content: 'done', tools: [{ name: 'Read' }] }], hasMore: true,
    execution: { cwd: '/work/archive', queue: { state: 'frozen', queued: [{ entryId: 'q1', text: 'later' }] }, classify: { state: 'D', goal: 'ship', phase: 'done' } } };
  const context = { URL, URLSearchParams, _taskId: 'task-old', _params: new URLSearchParams({ task: 'task-old', readOnly: '1', air: '1' }),
    window: { fetch: async (url, init) => { calls.push({ url, init }); return response(snapshot); },
      MultiCCChatSessionQueue: { render: (...args) => { rendered.queue = args; } },
      MultiCCTaskArtifacts: { setScope: value => { rendered.artifacts = value; } } },
    document: { body: { classList: { add: value => { rendered.bodyClass = value; } } },
      getElementById: id => { if (!hidden.has(id)) hidden.set(id, { style: {} }); return hidden.get(id); } },
    updateTabIdentity: (...args) => { rendered.identity = args; }, resetHistoryPagination: () => { rendered.reset = true; },
    updateCwdDisplay: cwd => { rendered.cwd = cwd; },
    chatHistoryView: { clearMessages: () => { rendered.cleared = true; } },
    chatHistoryStore: { acceptHistory: value => ({ value }) }, applyHistoryPlan: value => { rendered.plan = value; rendered.cwdAtRender = rendered.cwd; },
    renderAuxClassify: (...args) => { rendered.classify = args; }, connect: () => assert.fail('read-only history must not open a socket'),
    addSystemMsg: message => assert.fail(message), statusEl: {}, encodeURIComponent,
  };
  await vm.runInNewContext(boot + '\nbootChatEntry();', context);
  assert.equal(calls[0].url, '/api/task-shell-tasks/task-old/history?limit=50&historyScope=archive');
  assert.equal(rendered.bodyClass, 'chat-read-only');
  assert.deepEqual(rendered.identity, ['Archived task', 'task-old']);
  assert.equal(rendered.cwdAtRender, '/work/archive');
  assert.equal(calls.length, 1);
  assert.equal(rendered.plan.value.messages[0].tools[0].name, 'Read');
  assert.equal(rendered.queue[0][0].entryId, 'q1');
  assert.deepEqual(JSON.parse(JSON.stringify(rendered.classify)), ['ship', 'done', 'D', '', { goalState: null, cancelledAt: null, cancelReason: null }]);
  assert.equal(rendered.artifacts.taskId, 'task-old');
  assert.equal(context.statusEl.textContent, '只读历史');
  // The persisted apiError envelope rides the same snapshot, so the read-only
  // page repaints the API-error bar exactly like the live WS task_state path;
  // a user-stopped turn (cancelledAt) never repaints it.
  const rendered2 = {};
  const snapshot2 = { task: { title: 't' }, messages: [], execution: { queue: {}, classify: {
    state: 'E', goal: 'g', phase: 'done', apiError: { provider: 'claude', httpStatus: 502 } } } };
  const context2 = { URL, URLSearchParams, _taskId: 'task-err', _params: new URLSearchParams({ task: 'task-err', readOnly: '1' }),
    window: { fetch: async () => response(snapshot2),
      MultiCCChatSessionQueue: { render: () => {} }, MultiCCTaskArtifacts: { setScope: () => {} } },
    document: { body: { classList: { add: () => {} } }, getElementById: () => ({ style: {} }) },
    updateTabIdentity: () => {}, resetHistoryPagination: () => {},
    chatHistoryView: { clearMessages: () => {} }, chatHistoryStore: { acceptHistory: v => ({ v }) },
    applyHistoryPlan: () => {}, renderAuxClassify: () => {},
    renderApiError: envelope => { rendered2.apiError = envelope; },
    addSystemMsg: m => assert.fail(m), statusEl: {}, encodeURIComponent };
  await vm.runInNewContext(boot + '\nbootChatEntry();', context2);
  assert.deepEqual(rendered2.apiError, { provider: 'claude', httpStatus: 502 });
  const rendered3 = {};
  const context3 = { ...context2, _taskId: 'task-cancel',
    _params: new URLSearchParams({ task: 'task-cancel', readOnly: '1' }),
    window: { fetch: async () => response({ task: { title: 't' }, messages: [], execution: { queue: {}, classify: {
      state: 'E', goal: 'g', phase: 'done', apiError: { provider: 'claude' }, cancelledAt: 1 } } }),
      MultiCCChatSessionQueue: { render: () => {} }, MultiCCTaskArtifacts: { setScope: () => {} } },
    renderApiError: envelope => { rendered3.apiError = envelope; } };
  await vm.runInNewContext(boot + '\nbootChatEntry();', context3);
  assert.equal(rendered3.apiError, undefined, 'a user-cancelled turn is not an upstream failure');
  const rendered4 = {};
  const context4 = { ...context2, _taskId: 'task-restart',
    _params: new URLSearchParams({ task: 'task-restart', readOnly: '1' }),
    window: { fetch: async () => response({ task: { title: 't' }, messages: [], execution: { queue: {}, classify: {
      state: 'E', goal: 'g', phase: 'done', apiError: { provider: 'claude' }, cancelledAt: 1, cancelReason: 'server_restart' } } }),
      MultiCCChatSessionQueue: { render: () => {} }, MultiCCTaskArtifacts: { setScope: () => {} } },
    renderApiError: envelope => { rendered4.apiError = envelope; } };
  await vm.runInNewContext(boot + '\nbootChatEntry();', context4);
  assert.deepEqual(rendered4.apiError, { provider: 'claude' }, 'server_restart interruption keeps the error banner');
});

test('task-link HTTP failures do not enter a second UI', async () => {
  for (const status of [401, 403, 404, 409, 500, 501, 502]) {
    await assert.rejects(resolve({ taskId: 'task-one', fetch: async () => response({ error: 'failed' }, status) }));
  }
  await assert.rejects(resolve({ taskId: 'task-one', fetch: async () => { throw new Error('offline'); } }));
});

test('a pre-restart server route table keeps the bound full chat page', async () => {
  const fetch = async url => {
    if (url.endsWith('/chat-session')) return response({ ok: true, sessionId: 'bound' });
    if (url.endsWith('/tasks/resolve')) return { ok: false, status: 404, json: async () => { throw new SyntaxError('HTML'); } };
    return response({ id: 'sh_main' });
  };
  assert.equal(await resolve({ taskId: 'task-one', fetch }), '/chat.html?session=bound');
});

test('transparent shell transport wraps work, answers and cancel with active turn identity', () => {
  const sent = [];
  let sequence = 0;
  const adapter = createTransportAdapter({ send: value => (sent.push(value), true), makeClientMsgId: () => `cancel-${++sequence}` });
  // Idle init with a historical turnId: answers can still reference the turn,
  // but cancel must refuse when no turn is actively streaming.
  adapter.ingest({ type: 'system', subtype: 'init', is_streaming: false, taskShell: true, turnId: 'turn-1' });
  assert.equal(adapter.send({ type: 'cancel' }), false);
  assert.equal(sent.length, 0);
  assert.equal(adapter.send({ type: 'user_message', text: 'work', clientMsgId: 'c1' }), true);
  assert.deepEqual(sent.pop(), { type: 'user_message', text: 'work', clientMsgId: 'c1', taskShell: true });
  adapter.ingest({ type: 'task_shell_routed', clientMsgId: 'c1', receiptId: 'sr_1', sessionId: 'same' });
  assert.equal(adapter.send({ type: 'user_message', text: 'answer', clientMsgId: 'c2', userInputRequestId: 'q1' }), true);
  assert.deepEqual(sent.pop(), { type: 'user_message', text: 'answer', clientMsgId: 'c2', userInputRequestId: 'q1', taskShell: true, turnId: 'turn-1' });
  adapter.ingest({ type: 'task_shell_routed', clientMsgId: 'c2', receiptId: 'sr_2', sessionId: 'same' });
  // Live turn starts: cancel binds to the active turn and deduplicates double-clicks.
  adapter.ingest({ type: 'stream_start', turnId: 'turn-2' });
  assert.equal(adapter.send({ type: 'cancel' }), true);
  assert.deepEqual(sent.pop(), { type: 'cancel', taskShell: true, turnId: 'turn-2', clientMsgId: 'cancel-1' });
  assert.equal(adapter.send({ type: 'cancel' }), true);
  assert.equal(sent.length, 0, 'duplicate in-flight cancel must not send a second frame');
  // Raced stale_control for a pending cancel clears awaiting without emitting raw error noise.
  const raced = adapter.ingest({ type: 'error', code: 'stale_control', error: 'The task has moved to another turn', clientMsgId: 'cancel-1' });
  assert.deepEqual(raced.events, []);
  assert.equal(adapter.state().pending, null);
  // stream_end clears activeTurnId so cancel refuses again until a new turn starts.
  adapter.ingest({ type: 'stream_end', turnId: 'turn-2' });
  assert.equal(adapter.send({ type: 'cancel' }), false);
});

test('shell receipts buffer until acknowledgement, remap client identity and replay idempotently', () => {
  const sent = [];
  const adapter = createTransportAdapter({ send: value => (sent.push(value), true) });
  adapter.ingest({ type: 'system', subtype: 'init', is_streaming: false, taskShell: true });
  adapter.send({ type: 'user_message', text: 'hello', clientMsgId: 'client-1' });
  assert.deepEqual(adapter.ingest({ type: 'message_admission_progress', clientMsgId: 'sr_1', state: 'waiting' }).events, []);
  assert.equal(adapter.replayPending(), true);
  assert.equal(sent.length, 2);
  const routed = adapter.ingest({ type: 'task_shell_routed', clientMsgId: 'client-1', receiptId: 'sr_1', sessionId: 'execution' });
  assert.equal(routed.routeSessionId, 'execution');
  assert.equal(routed.events[0].clientMsgId, 'client-1');
  assert.equal(adapter.state().pending, null);
});

test('a send leaves while an earlier receipt is still outstanding', () => {
  const sent = [];
  const adapter = createTransportAdapter({ send: value => (sent.push(value), true) });
  adapter.ingest({ type: 'system', subtype: 'init', is_streaming: false, taskShell: true });
  // 服务端按会话有持久 FIFO，回执只是「这条是谁发的、跑在哪」的答案。
  // 回执没回来之前拦下一条，只会把排队中的消息丢掉、并让 composer 把健康的
  // socket 报成断开、把刚清空的输入框再填回去。
  assert.equal(adapter.send({ type: 'user_message', text: 'one', clientMsgId: 'client-1' }), true);
  assert.equal(adapter.send({ type: 'user_message', text: 'two', clientMsgId: 'client-2' }), true);
  assert.deepEqual(sent.map(message => message.text), ['one', 'two']);
  assert.equal(adapter.state().pending.clientMsgId, 'client-1', 'state still reports the oldest in-flight send');
});

test('an unacknowledged sibling keeps its receipt echo buffered after the first ack', () => {
  const sent = [];
  const adapter = createTransportAdapter({ send: value => (sent.push(value), true) });
  adapter.ingest({ type: 'system', subtype: 'init', is_streaming: false, taskShell: true });
  adapter.send({ type: 'user_message', text: 'one', clientMsgId: 'client-1' });
  adapter.send({ type: 'user_message', text: 'two', clientMsgId: 'client-2' });
  // 两条回显先到，此刻服务端只知道回执 id：谁都不能提前放行，否则先按 sr_ 渲染
  // 一泡、回执到了再按浏览器 id 渲染第二泡。
  assert.deepEqual(adapter.ingest({ type: 'message_admission_progress', message: 'one', clientMsgId: 'sr_1', state: 'waiting' }).events, []);
  assert.deepEqual(adapter.ingest({ type: 'message_admission_progress', message: 'two', clientMsgId: 'sr_2', state: 'waiting' }).events, []);
  const first = adapter.ingest({ type: 'task_shell_routed', clientMsgId: 'client-1', receiptId: 'sr_1', sessionId: 'execution' });
  assert.deepEqual(first.events.map(event => event.clientMsgId), ['client-1']);
  assert.equal(adapter.state().pending.clientMsgId, 'client-2');
  const second = adapter.ingest({ type: 'task_shell_routed', clientMsgId: 'client-2', receiptId: 'sr_2', sessionId: 'execution' });
  assert.deepEqual(second.events.map(event => event.clientMsgId), ['client-2']);
  assert.equal(adapter.state().pending, null);
});

test('reconnect replays every unacknowledged send, not only the oldest', () => {
  const sent = [];
  const adapter = createTransportAdapter({ send: value => (sent.push(value), true) });
  adapter.ingest({ type: 'system', subtype: 'init', is_streaming: false, taskShell: true });
  adapter.send({ type: 'user_message', text: 'one', clientMsgId: 'client-1' });
  adapter.send({ type: 'user_message', text: 'two', clientMsgId: 'client-2' });
  assert.equal(adapter.replayPending(), true);
  assert.deepEqual(sent.map(message => message.text), ['one', 'two', 'one', 'two']);
  adapter.ingest({ type: 'task_shell_routed', clientMsgId: 'client-1', receiptId: 'sr_1', sessionId: 'execution' });
  assert.equal(adapter.replayPending(), true);
  assert.deepEqual(sent.slice(4).map(message => message.text), ['two'], 'acked sends must not be replayed again');
});

test('a send the socket refuses leaves nothing in flight', () => {
  const adapter = createTransportAdapter({ send: () => false });
  adapter.ingest({ type: 'system', subtype: 'init', is_streaming: false, taskShell: true });
  assert.equal(adapter.send({ type: 'user_message', text: 'lost', clientMsgId: 'client-1' }), false);
  assert.equal(adapter.state().pending, null);
  assert.equal(adapter.replayPending(), false);
});

test('a rejected send drops its own echo but keeps the sibling in flight', () => {
  const adapter = createTransportAdapter({ send: () => true });
  adapter.ingest({ type: 'system', subtype: 'init', is_streaming: false, taskShell: true });
  adapter.send({ type: 'user_message', text: 'one', clientMsgId: 'client-1' });
  adapter.send({ type: 'user_message', text: 'two', clientMsgId: 'client-2' });
  adapter.ingest({ type: 'message_admission_progress', message: 'one', clientMsgId: 'sr_1', state: 'waiting' });
  adapter.ingest({ type: 'message_admission_progress', message: 'two', clientMsgId: 'sr_2', state: 'waiting' });
  adapter.ingest({ type: 'chat_history', messages: [{ id: 'stored-old', role: 'user', content: 'old', clientMsgId: 'sr_old' }] });
  const failure = adapter.ingest({ type: 'error', notDelivered: true, clientMsgId: 'client-2', receiptId: 'sr_2', error: 'stale' });
  assert.deepEqual(failure.events.map(event => event.type), ['chat_history', 'error'], 'authoritative history survives, the failed echo does not');
  assert.equal(adapter.state().pending.clientMsgId, 'client-1');
  const ack = adapter.ingest({ type: 'task_shell_routed', clientMsgId: 'client-1', receiptId: 'sr_1', sessionId: 'execution' });
  assert.deepEqual(ack.events.map(event => event.clientMsgId), ['client-1']);
  assert.equal(adapter.state().pending, null);
});

test('user-facing chat entry never navigates to the manual task shell', () => {
  const root = path.join(__dirname, '..');
  const entry = fs.readFileSync(path.join(root, 'public/chat-shell-entry.js'), 'utf8');
  const boot = fs.readFileSync(path.join(root, 'public/chat-task-boot.js'), 'utf8');
  assert.doesNotMatch(entry, /task-shell\.html/);
  assert.doesNotMatch(boot, /task-shell\.html/);
});

test('pending cancel or unrelated user send never traps an auto-continuing FIFO user message', () => {
  const adapter = createTransportAdapter({ send: () => true });
  adapter.ingest({ type: 'system', subtype: 'init', is_streaming: true, taskShell: true, turnId: 'turn-1' });
  adapter.send({ type: 'cancel', clientMsgId: 'cancel-1' });

  const started = adapter.ingest({
    type: 'session_queue',
    event: 'started',
    entryId: 'entry-fifo-1',
    clientMsgId: 'sr_fifo_prev_tab',
    message: '先前排队的 FIFO 消息',
    items: [],
  });
  assert.equal(started.events.length, 1, 'pending cancel must not trap FIFO started event');
  assert.equal(started.events[0].event, 'started');

  const meta = adapter.ingest({
    type: 'chat_msg_meta',
    id: 'm_fifo_1',
    role: 'user',
    clientMsgId: 'sr_fifo_prev_tab',
    message: { id: 'm_fifo_1', role: 'user', content: '先前排队的 FIFO 消息', clientMsgId: 'sr_fifo_prev_tab' },
  });
  assert.equal(meta.events.length, 1, 'pending cancel must not trap FIFO chat_msg_meta');

  // Even while a new user_message is awaiting task_shell_routed, an already-queued
  // FIFO continuation with different text must pass through immediately.
  adapter.send({ type: 'user_message', text: '新发的消息', clientMsgId: 'client-new' });
  const unrelatedFifo = adapter.ingest({
    type: 'chat_msg_meta',
    id: 'm_fifo_2',
    role: 'user',
    clientMsgId: 'sr_fifo_other',
    message: { id: 'm_fifo_2', role: 'user', content: '更早排队的另一条消息', clientMsgId: 'sr_fifo_other' },
  });
  assert.equal(unrelatedFifo.events.length, 1, 'unrelated FIFO chat_msg_meta must not be trapped by awaiting');
  assert.equal(unrelatedFifo.events[0].message.content, '更早排队的另一条消息');

  // An error matching awaiting clientMsgId clears awaiting even without notDelivered: true.
  const err = adapter.ingest({ type: 'error', clientMsgId: 'client-new', error: 'provider failed' });
  assert.equal(err.events.at(-1).type, 'error');
  assert.equal(adapter.state().pending?.clientMsgId, 'cancel-1');
});

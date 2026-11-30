'use strict';

const assert = require('node:assert/strict');
const test = require('node:test');

const { createOrchestrationRoutes } = require('../src/native/binding').orchestrationRoutesHost;

function fakeApp() {
  const routes = new Map();
  return {
    routes,
    get(path, handler) { routes.set(`GET ${path}`, handler); },
    post(path, handler) { routes.set(`POST ${path}`, handler); },
    delete(path, handler) { routes.set(`DELETE ${path}`, handler); },
  };
}

async function invoke(app, method, route, options = {}) {
  const handler = app.routes.get(`${method} ${route}`);
  assert.equal(typeof handler, 'function', `missing ${method} ${route}`);
  const headers = Object.fromEntries(Object.entries(options.headers || {})
    .map(([key, value]) => [key.toLowerCase(), value]));
  const request = {
    params: options.params || {},
    query: options.query || {},
    body: options.body,
    headers,
    protocol: options.protocol || 'http',
    get(name) { return headers[String(name).toLowerCase()] || (name.toLowerCase() === 'host' ? 'localhost:3000' : undefined); },
    id: 'request-id',
  };
  const response = {
    statusCode: 200,
    body: undefined,
    locals: {},
    status(code) { this.statusCode = code; return this; },
    json(body) { this.body = body; return this; },
  };
  await handler(request, response);
  return { request, response };
}

function fixture(options = {}) {
  const records = options.records || new Map([['s1', { id: 's1', cwd: '/repo' }]]);
  const calls = [];
  const runtime = {
    operations: {
      async list(query) {
        calls.push({ type: 'operations.list', query });
        if (options.referencesOnly) throw new Error('historical payloads must not be loaded');
        return options.operations || [];
      },
      ...(options.referencesOnly ? {
        async listReferences(query) {
          calls.push({ type: 'operations.listReferences', query });
          return options.operations || [];
        },
      } : {}),
      async listTasks(query) {
        calls.push({ type: 'operations.listTasks', query });
        if (options.listTasksError) throw options.listTasksError;
        return options.tasks || [];
      },
      async taskActivity(query) {
        calls.push({ type: 'operations.taskActivity', query });
        if (options.taskActivityError) throw options.taskActivityError;
        return options.taskActivity || [];
      },
    },
    async register(input) {
      calls.push({ type: 'register', input });
      if (options.registerError) throw options.registerError;
      return options.registration || { id: 'w1', token: 'secret', status: 'pending' };
    },
    async resolveCallback(id, token, data) {
      calls.push({ type: 'resolve', id, token, data });
      if (options.resolveError) throw options.resolveError;
      return options.resolveResult || { ok: true, id, status: 'resolved' };
    },
    async listForSession(sessionId) {
      calls.push({ type: 'listForSession', sessionId });
      if (options.listError) throw options.listError;
      return options.durableWaits || [{ id: 'durable' }];
    },
    async stats() {
      calls.push({ type: 'stats' });
      return options.durableStats || { waits: 2, outbox: 1 };
    },
    async cancel(id) {
      calls.push({ type: 'cancel', id });
      if (options.cancelError) throw options.cancelError;
      return options.cancelResult || { ok: true, id };
    },
    async scheduleMessage(input) {
      calls.push({ type: 'scheduleMessage', input });
      if (options.scheduleMessageError) throw options.scheduleMessageError;
      return options.scheduledMessage || {
        id: 'scheduled-1', sessionId: input.sessionId, message: input.message,
        dueAt: 20_000, status: 'pending', duplicate: false,
      };
    },
    async listScheduledMessages(sessionId) {
      calls.push({ type: 'listScheduledMessages', sessionId });
      if (options.listScheduledMessagesError) throw options.listScheduledMessagesError;
      return options.scheduledMessages || [];
    },
    async cancelScheduledMessage(sessionId, messageId) {
      calls.push({ type: 'cancelScheduledMessage', sessionId, messageId });
      if (options.cancelScheduledMessageError) throw options.cancelScheduledMessageError;
      return options.cancelScheduledMessageResult || { ok: true, id: messageId };
    },
    async startDetached(input) {
      calls.push({ type: 'startDetached', input });
      if (options.startError) throw options.startError;
      return options.started || {
        operation: { id: 'op1', externalId: 'task1', pid: 7, status: 'running' },
        state: null,
        idempotent: false,
      };
    },
  };
  if (options.scheduler) {
    runtime.sessionScheduler = {
      async status(sessionId) {
        calls.push({ type: 'queue.status', sessionId });
        return options.queueStatus || {
          sessionId,
          state: 'frozen',
          freezeReason: 'awaiting_user_input',
          active: { entryId: 'entry-1', taskId: 'task-1' },
          queued: [{ entryId: 'entry-2', position: 1 }],
        };
      },
      async resolve(sessionId, input) {
        calls.push({ type: 'queue.resolve', sessionId, input });
        return options.queueResolve || { ok: true, action: input.action };
      },
      async cancelQueued(sessionId, entryId, input) {
        calls.push({ type: 'queue.cancel-queued', sessionId, entryId, input });
        return options.queueCancelQueued || {
          ok: true,
          cancelled: { entryId },
          schedule: { state: 'frozen', queued: [] },
        };
      },
      async insertQueued(sessionId, entryId, input) {
        calls.push({ type: 'queue.insert-queued', sessionId, entryId, input });
        return options.queueInsertQueued || {
          ok: true,
          inserted: { entryId },
          schedule: { state: 'frozen', queued: [{ entryId, position: 1 }] },
        };
      },
      async reorderQueued(sessionId, entryId, input) {
        calls.push({ type: 'queue.reorder-queued', sessionId, entryId, input });
        return options.queueReorderQueued || {
          ok: true,
          unchanged: false,
          reordered: { entryId, from: 2, to: 0 },
          schedule: { state: 'frozen', queued: [{ entryId, position: 1 }] },
        };
      },
      async editQueued(sessionId, entryId, input) {
        calls.push({ type: 'queue.edit-queued', sessionId, entryId, input });
        return options.queueEditQueued || {
          ok: true,
          edited: { entryId },
          schedule: { state: 'frozen', queued: [{ entryId, position: 1 }] },
        };
      },
    };
    runtime.tick = async () => {
      calls.push({ type: 'queue.tick' });
      return { ok: true };
    };
  }
  const waitInjector = {
    listForSession(sessionId) {
      calls.push({ type: 'legacy.list', sessionId });
      return options.legacyWaits || [{ id: 'legacy' }];
    },
    stats() { return options.legacyStats || { waits: 3, timers: 1 }; },
    cancel(id) {
      calls.push({ type: 'legacy.cancel', id });
      return options.legacyCancel || { ok: false, error: 'not found' };
    },
  };
  const detached = {
    status(id) {
      calls.push({ type: 'detached.status', id });
      return options.detachedStates && Object.hasOwn(options.detachedStates, id)
        ? options.detachedStates[id]
        : null;
    },
  };
  const routes = createOrchestrationRoutes({
    records,
    dismissUserInput: options.dismissUserInput,
    runtime,
    waitInjector,
    detached,
    cwdForSession: session => `/cwd/${session.id}`,
    resolveCwd: (base, value) => `${base}/${value}`,
    toWaitDto: wait => ({ waitId: wait.id, status: wait.status || null }),
    withApiMeta: (payload, context) => ({ ...payload, apiVersion: '1', requestId: context.requestId }),
    requestContext: req => ({ requestId: req.id }),
    cancelActiveTurn: async sessionId => {
      calls.push({ type: 'queue.cancel-active', sessionId });
      return { ok: true };
    },
    v1Error(req, res, status, message, code) {
      return res.status(status).json({ ok: false, error: message, code, requestId: req.id });
    },
  });
  // Both halves on one fake app: the nine host-port routes (Rust front door) and
  // the seven out-of-scope routes that stay on the public Express app.
  const app = fakeApp();
  routes.mountHostRoutes(app);
  return { app, calls, records, routes, runtime };
}

test('dependency and mount boundaries own the orchestration routes', () => {
  assert.throws(() => createOrchestrationRoutes({}), /records.get/);
  const current = fixture();
  // The fixture mounts the host half only -- there is no public half any more,
  // so this is the module's entire route surface.
  assert.deepEqual([...current.app.routes.keys()].sort(), [
    'DELETE /api/sessions/:id/scheduled-messages/:messageId',
    'DELETE /api/wait/:wid',
    'GET /api/cross-machine/dispatches/:opId',
    'GET /api/cross-machine/receipts/pending',
    'GET /api/cross-machine/targets',
    'GET /api/detached/:taskId',
    'GET /api/sessions/:id/detached',
    'GET /api/sessions/:id/dispatches',
    'GET /api/sessions/:id/scheduled-messages',
    'GET /api/sessions/:id/tasks',
    'GET /api/sessions/:id/waits',
    'GET /api/v1/sessions/:id/waits',
    'POST /api/cross-machine/dispatches',
    'POST /api/cross-machine/dispatches/:opId/cancel',
    'POST /api/cross-machine/receipts/ack',
    'POST /api/sessions/:id/run-detached',
    'POST /api/sessions/:id/scheduled-messages',
    'POST /api/sessions/:id/wait',
    'POST /api/wait/:wid/resolve',
  ]);
  // The queue trio stays conditional on its deps (this fixture has no
  // `dismissUserInput`), exactly as before the wait/detached batch.
  assert.equal(current.app.routes.has('POST /api/sessions/:id/user-input/dismiss'), false);
  assert.equal(Object.keys(current.routes).length, 1);
  assert.throws(() => current.routes.mountHostRoutes(current.app), /already mounted/);
});

test('every route is host-only; the module exposes no public mount at all', () => {
  const noop = async () => ({});
  const routes = createOrchestrationRoutes({
    records: new Map(),
    runtime: {
      register: noop, resolveCallback: noop, listForSession: noop, stats: noop, cancel: noop,
      startDetached: noop, scheduleMessage: noop, listScheduledMessages: noop,
      cancelScheduledMessage: noop,
      operations: { list: noop, listTasks: noop },
      sessionScheduler: { status: noop },
    },
    waitInjector: { listForSession() {}, stats() {}, cancel() {} },
    detached: { status() {} },
    dismissUserInput: noop,
    cwdForSession() {}, resolveCwd() {}, toWaitDto() {}, withApiMeta() {}, requestContext() {}, v1Error() {},
  });
  const hostApp = fakeApp();
  routes.mountHostRoutes(hostApp);
  assert.deepEqual([...hostApp.routes.keys()].sort(), [
    'DELETE /api/sessions/:id/scheduled-messages/:messageId',
    'DELETE /api/wait/:wid',
    'GET /api/cross-machine/dispatches/:opId',
    'GET /api/cross-machine/receipts/pending',
    'GET /api/cross-machine/targets',
    'GET /api/detached/:taskId',
    'GET /api/sessions/:id/detached',
    'GET /api/sessions/:id/dispatches',
    'GET /api/sessions/:id/queue',
    'GET /api/sessions/:id/scheduled-messages',
    'GET /api/sessions/:id/tasks',
    'GET /api/sessions/:id/waits',
    'GET /api/v1/sessions/:id/waits',
    'POST /api/cross-machine/dispatches',
    'POST /api/cross-machine/dispatches/:opId/cancel',
    'POST /api/cross-machine/receipts/ack',
    'POST /api/sessions/:id/queue/action',
    'POST /api/sessions/:id/run-detached',
    'POST /api/sessions/:id/scheduled-messages',
    'POST /api/sessions/:id/user-input/dismiss',
    'POST /api/sessions/:id/wait',
    'POST /api/wait/:wid/resolve',
  ]);
  // No `mountRoutes` export exists to put any of them back on a real app: a
  // second mount would answer before the front door for whatever it holds.
  assert.deepEqual(Object.keys(routes), ['mountHostRoutes']);
  assert.equal(typeof routes.mountRoutes, 'undefined');
  // Both waits listings are captured, and they remain two distinct handlers.
  assert.ok(hostApp.routes.has('GET /api/sessions/:id/waits'));
  assert.ok(hostApp.routes.has('GET /api/v1/sessions/:id/waits'));
  assert.notEqual(
    hostApp.routes.get('GET /api/sessions/:id/waits'),
    hostApp.routes.get('GET /api/v1/sessions/:id/waits'),
  );
});

test('dispatch and detached status views only load operation references', async () => {
  const reference = {
    id: 'op-ref', externalId: 'task-ref', kind: 'dispatch', ownerSessionId: 's1',
    status: 'completed', createdAt: 1, startedAt: 2, completedAt: 4, updatedAt: 5,
    spec: { targetId: 'worker', chatId: 'worker', taskId: 'task-ref', resultMode: 'async' },
  };
  const current = fixture({
    referencesOnly: true, operations: [reference],
    detachedStates: { 'task-ref': { pid: 7, done: true } },
  });
  const dispatches = await invoke(current.app, 'GET', '/api/sessions/:id/dispatches', {
    params: { id: 's1' }, query: { activeOnly: 'false', recentTerminalLimit: '1' },
  });
  assert.equal(dispatches.response.statusCode, 200);
  const item = dispatches.response.body.dispatches[0];
  assert.equal(item.operationId, 'op-ref');
  assert.equal(item.mode, 'async');
  assert.equal(item.startedAt, 2);
  assert.equal(item.completedAt, 4);
  assert.equal(item.updatedAt, 5);
  const detached = await invoke(current.app, 'GET', '/api/sessions/:id/detached', {
    params: { id: 's1' },
  });
  assert.equal(detached.response.body.tasks[0].operationId, 'op-ref');
  const exact = await invoke(current.app, 'GET', '/api/detached/:taskId', {
    params: { taskId: 'task-ref' },
  });
  assert.equal(exact.response.body.operationId, 'op-ref');
  assert.equal(current.calls.filter(call => call.type === 'operations.listReferences').length, 3);
  assert.equal(current.calls.some(call => call.type === 'operations.list'), false);
});

test('scheduled message routes scope durable create, list and cancellation to the session', async () => {
  const scheduledMessages = [{
    id: 'scheduled-1', sessionId: 's1', message: '稍后继续',
    dueAt: 20_000, status: 'pending',
  }];
  const current = fixture({ scheduledMessages });
  const created = await invoke(current.app, 'POST', '/api/sessions/:id/scheduled-messages', {
    params: { id: 's1' },
    headers: { 'idempotency-key': 'schedule-once' },
    body: { message: '稍后继续', delaySeconds: 600 },
  });
  assert.equal(created.response.statusCode, 201);
  assert.equal(created.response.body.ok, true);
  assert.deepEqual(current.calls.find(call => call.type === 'scheduleMessage'), {
    type: 'scheduleMessage',
    input: {
      sessionId: 's1', message: '稍后继续', delaySeconds: 600,
      clientScheduleId: 'schedule-once',
    },
  });

  const listed = await invoke(current.app, 'GET', '/api/sessions/:id/scheduled-messages', {
    params: { id: 's1' },
  });
  assert.equal(listed.response.statusCode, 200);
  assert.deepEqual(listed.response.body, { ok: true, scheduledMessages, count: 1 });

  const cancelled = await invoke(
    current.app,
    'DELETE',
    '/api/sessions/:id/scheduled-messages/:messageId',
    { params: { id: 's1', messageId: 'scheduled-1' } },
  );
  assert.equal(cancelled.response.statusCode, 200);
  assert.deepEqual(current.calls.find(call => call.type === 'cancelScheduledMessage'), {
    type: 'cancelScheduledMessage', sessionId: 's1', messageId: 'scheduled-1',
  });

  const duplicate = fixture({
    scheduledMessage: { ...scheduledMessages[0], duplicate: true },
  });
  const duplicateResult = await invoke(
    duplicate.app,
    'POST',
    '/api/sessions/:id/scheduled-messages',
    { params: { id: 's1' }, body: { text: '稍后继续', delaySec: 600, clientScheduleId: 'same' } },
  );
  assert.equal(duplicateResult.response.statusCode, 200);
  assert.equal(duplicateResult.response.body.duplicate, true);

  const missing = fixture({ records: new Map() });
  for (const [method, route, params] of [
    ['POST', '/api/sessions/:id/scheduled-messages', { id: 'missing' }],
    ['GET', '/api/sessions/:id/scheduled-messages', { id: 'missing' }],
    ['DELETE', '/api/sessions/:id/scheduled-messages/:messageId', { id: 'missing', messageId: 'x' }],
  ]) {
    const response = await invoke(missing.app, method, route, { params, body: {} });
    assert.equal(response.response.statusCode, 404);
  }

  const invalid = fixture({
    scheduleMessageError: Object.assign(new Error('delay too long'), { statusCode: 400 }),
  });
  const invalidResult = await invoke(invalid.app, 'POST', '/api/sessions/:id/scheduled-messages', {
    params: { id: 's1' }, body: { message: 'later', delaySeconds: 9999999 },
  });
  assert.equal(invalidResult.response.statusCode, 400);
  assert.equal(invalidResult.response.body.error, 'delay too long');

  const notFound = fixture({
    cancelScheduledMessageResult: { ok: false, code: 'not_found' },
  });
  const notFoundResult = await invoke(
    notFound.app,
    'DELETE',
    '/api/sessions/:id/scheduled-messages/:messageId',
    { params: { id: 's1', messageId: 'missing' } },
  );
  assert.equal(notFoundResult.response.statusCode, 404);
});

test('session FIFO status and explicit resolution require confirmation and remain idempotent', async () => {
  const current = fixture({ scheduler: true });
  assert.equal(current.app.routes.has('GET /api/sessions/:id/queue'), true);
  assert.equal(current.app.routes.has('POST /api/sessions/:id/queue/action'), true);

  const status = await invoke(current.app, 'GET', '/api/sessions/:id/queue', {
    params: { id: 's1' },
  });
  assert.equal(status.response.statusCode, 200);
  assert.equal(status.response.body.queue.state, 'frozen');
  assert.equal(status.response.body.queue.freezeReason, 'awaiting_user_input');

  const unconfirmed = await invoke(current.app, 'POST', '/api/sessions/:id/queue/action', {
    params: { id: 's1' },
    body: { action: 'skip' },
  });
  assert.equal(unconfirmed.response.statusCode, 409);
  assert.equal(unconfirmed.response.body.error, 'confirmation_required');

  const resumed = await invoke(current.app, 'POST', '/api/sessions/:id/queue/action', {
    params: { id: 's1' },
    headers: { 'idempotency-key': 'resume-once' },
    body: {
      action: 'resume',
      confirm: true,
      reason: 'operator verified state',
      text: '继续当前任务',
    },
  });
  assert.equal(resumed.response.statusCode, 200);
  assert.deepEqual(current.calls.find(call => call.type === 'queue.resolve'), {
    type: 'queue.resolve',
    sessionId: 's1',
    input: {
      action: 'resume',
      reason: 'operator verified state',
      actor: 'user',
      text: '继续当前任务',
      idempotencyKey: 'resume-once',
    },
  });
  assert.equal(current.calls.some(call => call.type === 'queue.tick'), true);

  const cancelled = await invoke(current.app, 'POST', '/api/sessions/:id/queue/action', {
    params: { id: 's1' },
    body: { action: 'cancel', confirm: true },
  });
  assert.equal(cancelled.response.statusCode, 200);
  assert.equal(current.calls.some(call => call.type === 'queue.cancel-active'), true);

  const queuedCancelled = await invoke(current.app, 'POST', '/api/sessions/:id/queue/action', {
    params: { id: 's1' },
    body: {
      action: 'cancel_queued',
      entryId: 'entry-2',
      confirm: true,
      reason: 'duplicate',
    },
  });
  assert.equal(queuedCancelled.response.statusCode, 200);
  assert.deepEqual(current.calls.find(call => call.type === 'queue.cancel-queued'), {
    type: 'queue.cancel-queued',
    sessionId: 's1',
    entryId: 'entry-2',
    input: { actor: 'user', reason: 'duplicate' },
  });

  const inserted = await invoke(current.app, 'POST', '/api/sessions/:id/queue/action', {
    params: { id: 's1' },
    body: {
      action: 'insert_queued',
      entryId: 'entry-3',
      confirm: true,
    },
  });
  assert.equal(inserted.response.statusCode, 200);
  assert.deepEqual(current.calls.find(call => call.type === 'queue.insert-queued'), {
    type: 'queue.insert-queued',
    sessionId: 's1',
    entryId: 'entry-3',
    input: { actor: 'user' },
  });
  assert.equal(
    current.calls.filter(call => call.type === 'queue.cancel-active').length,
    2,
    'insert now cancels/releases the current turn before ticking the selected entry',
  );

  const reordered = await invoke(current.app, 'POST', '/api/sessions/:id/queue/action', {
    params: { id: 's1' },
    body: {
      action: 'reorder_queued',
      entryId: 'entry-2',
      toIndex: 0,
      confirm: true,
    },
  });
  assert.equal(reordered.response.statusCode, 200);
  assert.deepEqual(current.calls.find(call => call.type === 'queue.reorder-queued'), {
    type: 'queue.reorder-queued',
    sessionId: 's1',
    entryId: 'entry-2',
    input: { toIndex: 0, direction: null, actor: 'user' },
  });
  assert.equal(
    current.calls.filter(call => call.type === 'queue.cancel-active').length,
    2,
    'moving a staged message is ordering only: it never cancels the running turn',
  );
});

test('edit_queued rewrites a pending staged message and maps its error codes', async () => {
  const current = fixture({ scheduler: true });
  const edited = await invoke(current.app, 'POST', '/api/sessions/:id/queue/action', {
    params: { id: 's1' },
    body: {
      action: 'edit_queued',
      entryId: 'entry-2',
      text: 'rewritten input',
      confirm: true,
    },
  });
  assert.equal(edited.response.statusCode, 200);
  assert.deepEqual(current.calls.find(call => call.type === 'queue.edit-queued'), {
    type: 'queue.edit-queued',
    sessionId: 's1',
    entryId: 'entry-2',
    input: { text: 'rewritten input', actor: 'user' },
  });
  // 编辑不触发 tick：正文是快照级修改，不推进队列。
  assert.equal(current.calls.some(call => call.type === 'queue.tick'), false);

  const missing = fixture({ scheduler: true, queueEditQueued: { ok: false, code: 'queued_entry_not_found' } });
  const missingResult = await invoke(missing.app, 'POST', '/api/sessions/:id/queue/action', {
    params: { id: 's1' },
    body: {
      action: 'edit_queued',
      entryId: 'gone',
      text: 'x',
      confirm: true,
    },
  });
  assert.equal(missingResult.response.statusCode, 404);

  // 超长拒绝要原样带上限值：客户端靠它把 raw code 翻译成可读的「最多 N 字符」。
  const tooLong = fixture({ scheduler: true, queueEditQueued: { ok: false, code: 'queued_entry_text_too_long', limit: 20000 } });
  const tooLongResult = await invoke(tooLong.app, 'POST', '/api/sessions/:id/queue/action', {
    params: { id: 's1' },
    body: {
      action: 'edit_queued',
      entryId: 'entry-2',
      text: 'x'.repeat(20001),
      confirm: true,
    },
  });
  assert.equal(tooLongResult.response.statusCode, 409);
  assert.equal(tooLongResult.response.body.code, 'queued_entry_text_too_long');
  assert.equal(tooLongResult.response.body.limit, 20000);
});

test('reorder_queued is ordering only and reports the queue error codes verbatim', async () => {
  const current = fixture({ scheduler: true });
  const before = current.calls.filter(call => call.type === 'queue.tick').length;
  const moved = await invoke(current.app, 'POST', '/api/sessions/:id/queue/action', {
    params: { id: 's1' },
    body: {
      action: 'reorder_queued',
      entryId: 'entry-2',
      direction: 'up',
      confirm: true,
    },
  });
  assert.equal(moved.response.statusCode, 200);
  assert.equal(moved.response.body.reordered.to, 0);
  // A reorder must not advance the FIFO: nothing is promoted, so nothing may
  // claim a slot. Ticking here would start the entry the user just moved down.
  assert.equal(current.calls.filter(call => call.type === 'queue.tick').length, before);

  for (const [code, status] of [
    ['queued_entry_not_found', 404],
    ['queued_entry_already_claimed', 409],
    ['queued_entry_not_pending', 409],
  ]) {
    const failing = fixture({ scheduler: true, queueReorderQueued: { ok: false, code } });
    const response = await invoke(failing.app, 'POST', '/api/sessions/:id/queue/action', {
      params: { id: 's1' },
      body: { action: 'reorder_queued', entryId: 'entry-2', toIndex: 1, confirm: true },
    });
    assert.equal(response.response.statusCode, status, `${code} maps to ${status}`);
    assert.equal(response.response.body.code, code);
  }

  const unconfirmed = await invoke(current.app, 'POST', '/api/sessions/:id/queue/action', {
    params: { id: 's1' },
    body: { action: 'reorder_queued', entryId: 'entry-2', toIndex: 1 },
  });
  assert.equal(unconfirmed.response.statusCode, 409);
  assert.equal(unconfirmed.response.body.error, 'confirmation_required');
});

test('insert_queued answers with the authoritative post-tick schedule, not the stale mutate snapshot', async () => {
  // The mutate-time snapshot still lists the selected entry as queued/pending;
  // after cancelActiveTurn + tick the entry is claimed (active) and the FIFO is
  // empty. Returning the stale snapshot made Flutter clients that apply the
  // HTTP schedule resurrect the FIFO card until a manual refresh.
  const current = fixture({
    scheduler: true,
    queueInsertQueued: {
      ok: true,
      inserted: { entryId: 'entry-3' },
      schedule: {
        state: 'queued',
        queued: [{ entryId: 'entry-3', state: 'pending', position: 1, priority: true }],
      },
    },
    queueStatus: {
      sessionId: 's1',
      state: 'running',
      freezeReason: null,
      active: { entryId: 'entry-3', taskId: 'task-3' },
      queued: [],
      updatedAt: 424242,
    },
  });
  const inserted = await invoke(current.app, 'POST', '/api/sessions/:id/queue/action', {
    params: { id: 's1' },
    body: { action: 'insert_queued', entryId: 'entry-3', confirm: true },
  });
  assert.equal(inserted.response.statusCode, 200);
  assert.equal(inserted.response.body.ok, true);
  assert.equal(inserted.response.body.schedule.state, 'running');
  assert.deepEqual(inserted.response.body.schedule.queued, []);
  assert.equal(inserted.response.body.schedule.active.entryId, 'entry-3');
  assert.equal(inserted.response.body.schedule.updatedAt, 424242);
  // The refresh read must happen after the tick that claims the entry, so the
  // response can never be older than the WS snapshots tick already broadcast.
  const kinds = current.calls.map(call => call.type);
  const tickIndex = kinds.lastIndexOf('queue.tick');
  const statusIndex = kinds.lastIndexOf('queue.status');
  assert.ok(tickIndex >= 0, 'insert_queued must tick to claim the entry');
  assert.ok(statusIndex > tickIndex, 'schedule refresh must follow the tick');

  // Failure paths keep the old contract: no tick, no refresh, structured code.
  const claimed = fixture({
    scheduler: true,
    queueInsertQueued: { ok: false, code: 'queued_entry_already_claimed' },
  });
  const rejected = await invoke(claimed.app, 'POST', '/api/sessions/:id/queue/action', {
    params: { id: 's1' },
    body: { action: 'insert_queued', entryId: 'entry-3', confirm: true },
  });
  assert.equal(rejected.response.statusCode, 409);
  assert.equal(rejected.response.body.code, 'queued_entry_already_claimed');
  assert.equal(claimed.calls.some(call => call.type === 'queue.tick'), false);
  assert.equal(claimed.calls.some(call => call.type === 'queue.status'), false);
});

test('wait registration preserves validation payload, callback URL and errors', async () => {
  const missing = fixture({ records: new Map() });
  const notFound = await invoke(missing.app, 'POST', '/api/sessions/:id/wait', {
    params: { id: 'missing' }, body: {},
  });
  assert.equal(notFound.response.statusCode, 404);

  const current = fixture();
  const registered = await invoke(current.app, 'POST', '/api/sessions/:id/wait', {
    params: { id: 's1' },
    protocol: 'https',
    headers: { host: 'example.test' },
    body: {
      mode: 'poll', pollCmd: 'echo ok', pollUrl: 'https://probe',
      untilContains: 'DONE', untilRegex: 'D.NE', intervalSec: 4,
      maxChecks: 8, injectPrefix: 'prefix', timeoutSec: 20,
    },
  });
  assert.equal(registered.response.statusCode, 200);
  assert.equal(registered.response.body.callbackUrl,
    'https://example.test/api/wait/w1/resolve?token=secret');
  assert.deepEqual(current.calls[0].input, {
    session: 's1', mode: 'poll', cwd: '/cwd/s1', pollCmd: 'echo ok', pollUrl: 'https://probe',
    untilContains: 'DONE', untilRegex: 'D.NE', intervalSec: 4, maxChecks: 8,
    injectPrefix: 'prefix', timeoutSec: 20,
  });

  const failed = fixture({ registerError: new Error('invalid wait') });
  const response = await invoke(failed.app, 'POST', '/api/sessions/:id/wait', {
    params: { id: 's1' }, body: {},
  });
  assert.equal(response.response.statusCode, 400);
  assert.deepEqual(response.response.body, { error: 'invalid wait' });
});

test('callback strips body token and preserves success, duplicate and error mappings', async () => {
  const current = fixture({ resolveResult: { ok: true, idempotent: true } });
  const resolved = await invoke(current.app, 'POST', '/api/wait/:wid/resolve', {
    params: { wid: 'w1' }, body: { token: 'body-secret', answer: 42 },
  });
  assert.equal(resolved.response.statusCode, 200);
  assert.deepEqual(current.calls[0], {
    type: 'resolve', id: 'w1', token: 'body-secret', data: { answer: 42 },
  });
  assert.equal(resolved.response.body.duplicate, true);
  assert.equal(resolved.response.body.status, 'resolved');

  for (const [code, status, error] of [
    ['invalid_token', 403, 'bad token'],
    ['not_found', 404, 'wait not found'],
    ['payload_conflict', 409, 'callback payload conflicts with resolved wait'],
    ['invalid', 400, 'invalid'],
  ]) {
    const failure = fixture({ resolveResult: { ok: false, code } });
    const result = await invoke(failure.app, 'POST', '/api/wait/:wid/resolve', {
      params: { wid: 'w1' }, query: { token: 'query-token' }, body: { data: 'value' },
    });
    assert.equal(result.response.statusCode, status);
    assert.equal(result.response.body.error, error);
    assert.equal(failure.calls[0].token, 'query-token');
    assert.equal(failure.calls[0].data, 'value');
  }

  const thrown = fixture({ resolveError: Object.assign(new Error('bad callback'), { statusCode: 422 }) });
  const result = await invoke(thrown.app, 'POST', '/api/wait/:wid/resolve', {
    params: { wid: 'w1' }, headers: { 'x-wait-token': 'header-token' }, body: '',
  });
  assert.equal(result.response.statusCode, 422);
  assert.equal(thrown.calls[0].token, 'header-token');
});

test('legacy and v1 wait lists merge durable state without changing contracts', async () => {
  const current = fixture({
    durableWaits: [{ id: 'd1', status: 'resolved' }],
    legacyWaits: [{ id: 'l1', mode: 'poll' }],
    durableStats: { waits: 2, outbox: 4 },
    legacyStats: { waits: 3, timers: 5 },
  });
  const legacy = await invoke(current.app, 'GET', '/api/sessions/:id/waits', { params: { id: 's1' } });
  assert.deepEqual(legacy.response.body.waits, [
    { id: 'd1', status: 'resolved' },
    { id: 'l1', mode: 'poll', status: 'pending' },
  ]);
  assert.deepEqual(legacy.response.body.stats, {
    waits: 5, timers: 5, outbox: 4, legacyWaits: 3,
  });
  const v1 = await invoke(current.app, 'GET', '/api/v1/sessions/:id/waits', {
    params: { id: 's1' },
  });
  assert.equal(v1.response.body.apiVersion, '1');
  assert.deepEqual(v1.response.body.waits, [
    { waitId: 'd1', status: 'resolved' }, { waitId: 'l1', status: 'pending' },
  ]);
  assert.equal(v1.response.body.count, 2);

  const missing = fixture({ records: new Map() });
  const notFound = await invoke(missing.app, 'GET', '/api/v1/sessions/:id/waits', {
    params: { id: 'missing' },
  });
  assert.equal(notFound.response.statusCode, 404);
  assert.equal(notFound.response.body.code, 'session_not_found');

  const failed = fixture({ listError: new Error('disk') });
  const legacyFailure = await invoke(failed.app, 'GET', '/api/sessions/:id/waits', {
    params: { id: 's1' },
  });
  assert.equal(legacyFailure.response.statusCode, 500);
  const v1Failure = await invoke(failed.app, 'GET', '/api/v1/sessions/:id/waits', {
    params: { id: 's1' },
  });
  assert.equal(v1Failure.response.statusCode, 500);
  assert.equal(v1Failure.response.body.code, 'wait_list_failed');
});

test('wait cancellation falls back to legacy and keeps status mapping', async () => {
  const fallback = fixture({
    cancelResult: { ok: false, code: 'not_found' },
    legacyCancel: { ok: true, id: 'legacy' },
  });
  const cancelled = await invoke(fallback.app, 'DELETE', '/api/wait/:wid', {
    params: { wid: 'w1' },
  });
  assert.equal(cancelled.response.statusCode, 200);
  assert.deepEqual(cancelled.response.body, { ok: true, id: 'legacy', status: 'cancelled' });

  const conflict = fixture({ cancelResult: { ok: false, code: 'leased' } });
  assert.equal((await invoke(conflict.app, 'DELETE', '/api/wait/:wid', {
    params: { wid: 'w1' },
  })).response.statusCode, 409);
  const missing = fixture({ cancelResult: { ok: false, code: 'not_found' } });
  assert.equal((await invoke(missing.app, 'DELETE', '/api/wait/:wid', {
    params: { wid: 'w1' },
  })).response.statusCode, 404);
});

test('run-detached preserves cwd, idempotency, defaults, daemon and response DTO', async () => {
  const missing = fixture({ records: new Map() });
  assert.equal((await invoke(missing.app, 'POST', '/api/sessions/:id/run-detached', {
    params: { id: 'missing' }, body: { command: 'echo ok' },
  })).response.statusCode, 404);
  const empty = fixture();
  assert.equal((await invoke(empty.app, 'POST', '/api/sessions/:id/run-detached', {
    params: { id: 's1' }, body: {},
  })).response.statusCode, 400);

  const current = fixture({
    started: {
      operation: { id: 'op1', externalId: 'task1', pid: null, status: 'running' },
      state: { pid: 99, logPath: '/tmp/log' },
      idempotent: true,
    },
  });
  const started = await invoke(current.app, 'POST', '/api/sessions/:id/run-detached', {
    params: { id: 's1' },
    headers: { 'idempotency-key': 'header-key' },
    body: { cmd: '  npm   run build  ', cwd: 'sub', daemon: 'true', intervalSec: 1, maxChecks: 0 },
  });
  assert.equal(started.response.statusCode, 200);
  assert.deepEqual(current.calls[0].input, {
    sessionId: 's1',
    idempotencyKey: 'header-key',
    spec: {
      command: '  npm   run build  ', cwd: '/cwd/s1/sub', label: 'npm run build',
      daemon: true, intervalSec: 3, maxChecks: 360,
      injectPrefix: '[后台任务完成] npm run build',
    },
  });
  assert.deepEqual(started.response.body, {
    ok: true, executionKind: 'detached_process', workerDispatched: false,
    dispatchEndpoint: null,
    note: '已启动后台 shell 进程；这不会向 worker 会话派活。如需派活，请在发起会话内使用 MultiCC Router MCP 的 route_task 或 dispatch_master。',
    taskId: 'task1', waitId: null, pid: 99, logPath: '/tmp/log',
    intervalSec: 3, maxChecks: 360, daemon: true, operationId: 'op1',
    status: 'running', duplicate: true,
  });

  const failed = fixture({ startError: Object.assign(new Error('duplicate key'), { statusCode: 409, operationId: 'op2' }) });
  const error = await invoke(failed.app, 'POST', '/api/sessions/:id/run-detached', {
    params: { id: 's1' }, body: { command: 'echo ok' },
  });
  assert.equal(error.response.statusCode, 409);
  assert.deepEqual(error.response.body, { error: 'duplicate key', operationId: 'op2' });
});

test('detached and task query routes preserve filtering and status enrichment', async () => {
  const operations = [
    { id: 'op1', externalId: 'task1', status: 'running' },
    { id: 'op2', externalId: 'missing', status: 'done' },
  ];
  const current = fixture({
    operations,
    detachedStates: { task1: { pid: 10, done: false } },
    tasks: [{ id: 'native1', status: 'interrupted' }],
  });
  const list = await invoke(current.app, 'GET', '/api/sessions/:id/detached', {
    params: { id: 's1' },
  });
  assert.deepEqual(list.response.body.tasks, [
    { pid: 10, done: false, operationId: 'op1', status: 'running' },
  ]);
  assert.deepEqual(current.calls[0].query, { kind: 'detached', ownerSessionId: 's1' });

  const tasks = await invoke(current.app, 'GET', '/api/sessions/:id/tasks', {
    params: { id: 's1' },
  });
  assert.deepEqual(tasks.response.body, {
    tasks: [{ id: 'native1', status: 'interrupted' }], count: 1,
  });
  const status = await invoke(current.app, 'GET', '/api/detached/:taskId', {
    params: { taskId: 'task1' },
  });
  assert.equal(status.response.body.operationId, 'op1');
  assert.equal(status.response.body.status, 'running');

  const missing = await invoke(current.app, 'GET', '/api/detached/:taskId', {
    params: { taskId: 'unknown' },
  });
  assert.equal(missing.response.statusCode, 404);
});

test('task activity query forwards IDs to the native projection and preserves terminal status', async () => {
  const current = fixture({ taskActivity: [{ taskId: 't1', status: 'completed', createdAt: 1, updatedAt: 2 }] });
  const taskIds = JSON.stringify(['t1', 't2']);
  const response = await invoke(current.app, 'GET', '/api/sessions/:id/tasks', {
    params: { id: 's1' }, query: { taskIds },
  });
  assert.deepEqual(current.calls, [{ type: 'operations.taskActivity', query: { sessionId: 's1', taskIds } }]);
  assert.deepEqual(response.response.body, {
    tasks: [{ taskId: 't1', status: 'completed', createdAt: 1, updatedAt: 2 }], count: 1,
  });
  const invalid = fixture({ taskActivityError: Object.assign(new Error('taskIds 每次最多查询 100 项'), { statusCode: 400 }) });
  const rejected = await invoke(invalid.app, 'GET', '/api/sessions/:id/tasks', {
    params: { id: 's1' }, query: { taskIds: ['invalid-input'] },
  });
  assert.equal(rejected.response.statusCode, 400);
  assert.deepEqual(invalid.calls[0].query.taskIds, ['invalid-input']);
});

test('session dispatch query joins durable operations with authoritative FIFO state', async () => {
  const operations = [
    {
      id: 'op-running', kind: 'dispatch', ownerSessionId: 's1', status: 'admitted',
      requestOutboxId: 'operation:op-running:request', createdAt: 20, updatedAt: 21,
      spec: { targetId: 'worker', chatId: 'worker', taskId: 'task-live', resultMode: 'sync' },
    },
    {
      id: 'op-targeted', kind: 'dispatch', ownerSessionId: 'caller', status: 'completed',
      requestOutboxId: 'operation:op-targeted:request', createdAt: 10, completedAt: 15,
      spec: { targetId: 's1', chatId: 's1', taskId: 'task-old', resultMode: 'async' },
    },
    {
      id: 'op-unrelated', kind: 'dispatch', ownerSessionId: 'other', status: 'running',
      createdAt: 30, spec: { targetId: 'elsewhere', chatId: 'elsewhere' },
    },
  ];
  const current = fixture({
    scheduler: true,
    operations,
    queueStatus: {
      active: { entryId: 'operation:op-running:request' }, queued: [],
    },
  });
  const active = await invoke(current.app, 'GET', '/api/sessions/:id/dispatches', {
    params: { id: 's1' }, query: {},
  });
  assert.equal(active.response.statusCode, 200);
  assert.equal(active.response.body.authoritative, 'durable_operation_plus_target_fifo');
  assert.equal(active.response.body.count, 1);
  assert.deepEqual(active.response.body.dispatches[0], {
    operationId: 'op-running', status: 'admitted', terminal: false,
    relation: 'owner', ownerSessionId: 's1', targetSessionId: 'worker',
    executionSessionId: 'worker', taskId: 'task-live', mode: 'sync',
    queueState: 'started', createdAt: 20, startedAt: null,
    completedAt: null, updatedAt: 21,
  });
  assert.match(active.response.body.note, /not dispatch completion/);

  const allTargeted = await invoke(current.app, 'GET', '/api/sessions/:id/dispatches', {
    params: { id: 's1' }, query: { relation: 'target', activeOnly: 'false' },
  });
  assert.equal(allTargeted.response.body.count, 1);
  assert.equal(allTargeted.response.body.dispatches[0].operationId, 'op-targeted');
  assert.equal(allTargeted.response.body.dispatches[0].queueState, 'terminal');

  const invalid = await invoke(current.app, 'GET', '/api/sessions/:id/dispatches', {
    params: { id: 's1' }, query: { relation: 'invalid' },
  });
  assert.equal(invalid.response.statusCode, 400);
});

test('dispatch projection carries label and task-bound marker for hidden workers', async () => {
  const operations = [
    {
      id: 'op-bound', kind: 'dispatch', ownerSessionId: 's1', status: 'completed',
      requestOutboxId: 'operation:op-bound:request', createdAt: 10, completedAt: 15,
      spec: { targetId: 'worker-9', chatId: 'worker-9', taskId: '#A1N3', resultMode: 'async' },
    },
    {
      id: 'op-plain', kind: 'dispatch', ownerSessionId: 's1', status: 'completed',
      requestOutboxId: 'operation:op-plain:request', createdAt: 12, completedAt: 16,
      spec: { targetId: 'plain', chatId: 'plain', resultMode: 'one_way', oneWay: true },
    },
  ];
  const current = fixture({
    operations,
    records: new Map([
      ['s1', { id: 's1', cwd: '/repo' }],
      // Task-bound workers are hidden from /api/sessions, so the projection is
      // the only channel that can hand the UI their「任务 · …」label.
      ['worker-9', {
        id: 'worker-9', label: '任务 · App UI 适配', taskBoundTaskId: '#A1N3', cwd: '/repo',
      }],
      ['plain', { id: 'plain', label: '普通 worker', cwd: '/repo' }],
    ]),
  });
  const result = await invoke(current.app, 'GET', '/api/sessions/:id/dispatches', {
    params: { id: 's1' }, query: { activeOnly: 'false' },
  });
  assert.equal(result.response.statusCode, 200);
  const bound = result.response.body.dispatches.find(d => d.operationId === 'op-bound');
  assert.equal(bound.targetSessionId, 'worker-9');
  assert.equal(bound.targetLabel, '任务 · App UI 适配');
  assert.equal(bound.targetTaskBoundTaskId, '#A1N3');
  const plain = result.response.body.dispatches.find(d => d.operationId === 'op-plain');
  assert.equal(plain.targetLabel, '普通 worker');
  // The bound-task marker stays absent for ordinary targets (minimal DTO).
  assert.equal('targetTaskBoundTaskId' in plain, false);
  // Unknown targets (record evicted) degrade to no label fields at all.
  const unknown = fixture({
    operations: [operations[0]],
  });
  const degraded = await invoke(unknown.app, 'GET', '/api/sessions/:id/dispatches', {
    params: { id: 's1' }, query: { activeOnly: 'false' },
  });
  const row = degraded.response.body.dispatches.find(d => d.operationId === 'op-bound');
  assert.equal('targetLabel' in row, false);
  assert.equal('targetTaskBoundTaskId' in row, false);
});

test('queued dispatch carries queuePosition and queueLength; non-queued omits both', async () => {
  const operations = [
    {
      id: 'op-q1', kind: 'dispatch', ownerSessionId: 's1', status: 'registered',
      requestOutboxId: 'operation:op-q1:request', createdAt: 40, updatedAt: 41,
      spec: { targetId: 'worker', chatId: 'worker', taskId: 'task-q1', resultMode: 'sync' },
    },
    {
      id: 'op-live', kind: 'dispatch', ownerSessionId: 's1', status: 'running',
      requestOutboxId: 'operation:op-live:request', createdAt: 30, updatedAt: 31,
      spec: { targetId: 'worker', chatId: 'worker', taskId: 'task-live', resultMode: 'async' },
    },
  ];
  const current = fixture({
    scheduler: true,
    operations,
    queueStatus: {
      active: { entryId: 'operation:op-live:request' },
      queued: [
        { entryId: 'operation:op-q1:request', position: 2 },
        { entryId: 'entry-other', position: 3 },
      ],
    },
  });
  const list = await invoke(current.app, 'GET', '/api/sessions/:id/dispatches', {
    params: { id: 's1' }, query: {},
  });
  assert.equal(list.response.statusCode, 200);
  const queued = list.response.body.dispatches.find(d => d.operationId === 'op-q1');
  assert.equal(queued.queueState, 'queued');
  assert.equal(queued.queuePosition, 2);
  // Depth counts every queued entry, not just dispatch-backed ones — the FIFO
  // is the session's whole queue and the user needs the true backlog size.
  assert.equal(queued.queueLength, 2);
  const running = list.response.body.dispatches.find(d => d.operationId === 'op-live');
  // active.entryId matches → the authoritative FIFO says this op owns the
  // turn ('started'), which outranks the operation status' 'running'.
  assert.equal(running.queueState, 'started');
  assert.equal('queueLength' in running, false, 'queueLength only while queued');
  assert.equal(running.queuePosition, undefined);
});

test('dispatch recent view keeps every live operation ahead of bounded terminal history', async () => {
  const operations = [
    {
      id: 'op-old-live', kind: 'dispatch', ownerSessionId: 's1', status: 'running',
      requestOutboxId: 'operation:op-old-live:request', createdAt: 1, updatedAt: 2,
      spec: { targetId: 'worker', chatId: 'worker', resultMode: 'async' },
    },
    ...[10, 20, 30].map(createdAt => ({
      id: `op-done-${createdAt}`, kind: 'dispatch', ownerSessionId: 's1', status: 'completed',
      requestOutboxId: `operation:op-done-${createdAt}:request`, createdAt,
      completedAt: createdAt + 1, updatedAt: createdAt + 1,
      spec: { targetId: 'worker', chatId: 'worker', resultMode: 'async' },
    })),
  ];
  const current = fixture({ scheduler: true, operations, queueStatus: { active: null, queued: [] } });
  const result = await invoke(current.app, 'GET', '/api/sessions/:id/dispatches', {
    params: { id: 's1' },
    query: { activeOnly: 'false', relation: 'both', recentTerminalLimit: '2' },
  });
  assert.equal(result.response.statusCode, 200);
  assert.deepEqual(
    result.response.body.dispatches.map(item => item.operationId),
    ['op-old-live', 'op-done-30', 'op-done-20'],
  );
  assert.equal(result.response.body.activeCount, 1);
  assert.equal(result.response.body.activeTruncated, false);
  assert.equal(result.response.body.terminalCount, 3);
  assert.equal(result.response.body.returnedTerminalCount, 2);
  assert.equal(result.response.body.recentTerminalLimit, 2);

  const invalid = await invoke(current.app, 'GET', '/api/sessions/:id/dispatches', {
    params: { id: 's1' }, query: { activeOnly: 'false', recentTerminalLimit: '21' },
  });
  assert.equal(invalid.response.statusCode, 400);
  assert.match(invalid.response.body.error, /recentTerminalLimit/);

  const crowdedOperations = [
    ...Array.from({ length: 101 }, (_, index) => ({
      id: `op-live-${index}`, kind: 'dispatch', ownerSessionId: 's1', status: 'running',
      requestOutboxId: `operation:op-live-${index}:request`, createdAt: 1000 - index,
      spec: { targetId: 'worker', chatId: 'worker', resultMode: 'async' },
    })),
    ...operations.filter(operation => operation.status === 'completed'),
  ];
  const crowded = fixture({
    scheduler: true,
    operations: crowdedOperations,
    queueStatus: { active: null, queued: [] },
  });
  const bounded = await invoke(crowded.app, 'GET', '/api/sessions/:id/dispatches', {
    params: { id: 's1' },
    query: { activeOnly: 'false', relation: 'both', recentTerminalLimit: '2' },
  });
  assert.equal(bounded.response.statusCode, 200);
  assert.equal(bounded.response.body.dispatches.length, 102);
  assert.equal(bounded.response.body.activeCount, 101);
  assert.equal(bounded.response.body.activeTruncated, true);
  assert.equal(bounded.response.body.returnedTerminalCount, 2);
  assert.equal(bounded.response.body.dispatches.slice(-2).every(item => item.terminal), true);
});


test('manual question dismissal validates identity and never calls queue retry or tick', async () => {
  const received = [];
  const h = fixture({ dismissUserInput: async (...args) => { received.push(args); return { ok: true }; } });
  const route = '/api/sessions/:id/user-input/dismiss';
  assert.equal((await invoke(h.app, 'POST', route, { params: { id: 'missing' }, body: { requestId: 'old' } })).response.statusCode, 404);
  assert.equal((await invoke(h.app, 'POST', route, { params: { id: 's1' }, body: {} })).response.statusCode, 400);
  assert.equal(received.length, 0);
  assert.equal((await invoke(h.app, 'POST', route, { params: { id: 's1' }, body: { requestId: 'old' } })).response.statusCode, 200);
  assert.deepEqual(received, [['s1', 'old']]);
  assert.equal(h.calls.length, 0);
});

test('insert_queued requires start evidence and reports terminal delivery failure', async () => {
  for (const [delivery, active, started, status] of [
    [null, null, false, 200],
    [null, { entryId: 'entry-x' }, false, 200],
    [null, { entryId: 'entry-x', startedAt: 123 }, true, 200],
    [{ state: 'delivered' }, null, true, 200],
    [{ state: 'dead-letter', lastError: 'task_identity_mismatch' }, null, false, 409],
  ]) {
    const f = fixture({ scheduler: true, queueStatus: { active, queued: [] } });
    f.runtime.outbox = { get: async () => delivery };
    const result = await invoke(f.app, 'POST', '/api/sessions/:id/queue/action', {
      params: { id: 's1' }, body: { action: 'insert_queued', entryId: 'entry-x', confirm: true },
    });
    assert.equal(result.response.statusCode, status);
    assert.equal(result.response.body.started, started);
    if (status === 409) {
      assert.equal(result.response.body.ok, false);
      assert.equal(result.response.body.code, 'queue_delivery_failed');
      assert.equal(result.response.body.retryable, false);
    }
  }
});

'use strict';

const assert = require('node:assert/strict');
const fs = require('fs');
const os = require('os');
const path = require('path');
const test = require('node:test');
const auditDir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-router-audit-test-'));
process.env.MULTICC_DATA_DIR = auditDir;
test.after(() => fs.rmSync(auditDir, { recursive: true, force: true }));
const { createOperationService } = require('../src/native/binding').orchestrationServices;
const { createOrchestrationStore } = require('../src/native/binding').orchestrationJson;
const { createSessionWorkScheduler } = require('../src/native/binding').sessionWork;
const { createOutbox } = require('../src/native/binding').outboxRuntime;
const { createRouterToolRuntime } = require('../src/native/binding').routerToolRuntime;

function fixture(t, overrides = {}) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-router-tool-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const store = createOrchestrationStore({ file: path.join(dir, 'orchestration.json') });
  let sequence = 0;
  const operations = createOperationService({
    store,
    idFactory: () => `op_router_${++sequence}`,
  });
  const records = new Map([
    ['caller', { id: 'caller', dirId: 'dir-a', kind: 'chat', type: 'worker' }],
    ['worker-a', { id: 'worker-a', dirId: 'dir-a', kind: 'chat', type: 'worker' }],
    ['worker-b', { id: 'worker-b', dirId: 'dir-b', kind: 'chat', type: 'worker' }],
    ['terminal-a', { id: 'terminal-a', dirId: 'dir-a', kind: 'terminal', type: null }],
    ['terminal-a-gw-chat', {
      id: 'terminal-a-gw-chat', dirId: 'dir-a', kind: 'chat',
      type: null, ephemeral: true, gatewayFor: 'terminal-a',
    }],
    ['commander', { id: 'commander', dirId: 'dir-a', kind: 'chat', type: 'commander' }],
    ['aux', { id: 'aux', dirId: 'dir-a', kind: 'chat', type: 'aux' }],
  ]);
  const admissions = [];
  const userInputSignals = [];
  const externalWaits = new Map();
  const externalWaitRegistrations = [];
  const dispatchToSession = async (targetId, message, opts) => {
    admissions.push({ targetId, message, opts });
    const admitted = await operations.admitDispatch({
      ownerSessionId: opts.ownerSessionId,
      resultSessionId: opts.ownerSessionId,
      idempotencyKey: opts.idempotencyKey,
      // Mirrors gateway-host: a caller-precomputed id (printed in the task
      // text) is admitted as-is; otherwise the store generates one.
      operationId: opts.operationId || undefined,
      spec: {
        targetId,
        targetLabel: targetId,
        chatId: targetId,
        message,
        replyTo: opts.replyTo || null,
        gateway: false,
        oneWay: opts.oneWay,
        resultMode: opts.resultMode,
        taskId: 'tsk-worker-a',
        taskStart: false,
        taskSource: 'task-shell',
        taskText: opts.taskText || null,
      },
    });
    return {
      ok: true,
      operationId: admitted.id,
      status: admitted.status,
      duplicate: admitted.idempotent,
      chatId: targetId,
      taskId: 'tsk-worker-a',
    };
  };
  const runtime = createRouterToolRuntime({
    records,
    dispatchToSession,
    operations,
    completeDispatch: (id, result, opts) => operations.completeDispatch(id, result, opts),
    recordUserInput: async signal => {
      const duplicate = userInputSignals.some(existing => existing.requestId === signal.requestId);
      if (!duplicate) userInputSignals.push(signal);
      return { ok: true, duplicate };
    },
    registerExternalWait: async spec => {
      externalWaitRegistrations.push(spec);
      if (externalWaits.has(spec.id)) {
        const error = new Error('wait already exists');
        error.code = 'WAIT_ALREADY_EXISTS';
        throw error;
      }
      const at = 10_000;
      const metadata = {
        source: spec.source,
        reason: spec.reason,
        registrationFingerprint: spec.registrationFingerprint,
        ...(spec.mode === 'callback'
          ? { timeoutSec: spec.timeoutSec, expireAt: at + spec.timeoutSec * 1000 }
          : { delaySec: spec.delaySec, dueAt: at + spec.delaySec * 1000 }),
      };
      const wait = {
        id: spec.id,
        sessionId: spec.session,
        mode: spec.mode,
        status: 'pending',
        metadata,
        createdAt: at,
        resolvedAt: null,
        cancelledAt: null,
      };
      externalWaits.set(wait.id, wait);
      return {
        ...wait,
        token: spec.mode === 'callback' ? 'callback-secret' : null,
        callbackUrl: null,
        dueAt: metadata.dueAt || null,
      };
    },
    getExternalWait: async id => externalWaits.get(id) || null,
    listExternalWaits: async sessionId => [...externalWaits.values()]
      .filter(wait => wait.sessionId === sessionId && wait.status === 'pending'),
    cancelExternalWait: async id => {
      const wait = externalWaits.get(id);
      if (!wait) return { ok: false, code: 'not_found' };
      if (wait.status === 'cancelled') return { ok: true, idempotent: true };
      if (wait.status !== 'pending') {
        return { ok: false, code: 'not_pending', status: wait.status };
      }
      wait.status = 'cancelled';
      wait.cancelledAt = 11_000;
      return { ok: true, idempotent: false };
    },
    pollIntervalMs: 2,
    ...overrides,
  });
  return {
    admissions, dispatchToSession, externalWaitRegistrations, externalWaits,
    operations, records, runtime, store, userInputSignals,
  };
}

async function nextTurn() {
  await new Promise(resolve => setImmediate(resolve));
}

test('detached_result requires the originating capability and respects an existing FIFO claim', async t => {
  const { operations, runtime, store } = fixture(t, {
    detachedResult: (...args) => scheduler.detachedResult(...args),
  });
  const scheduler = createSessionWorkScheduler({ store });
  const owner = runtime.issueContext({ sessionId: 'caller', turnId: 'one' });
  const other = runtime.issueContext({ sessionId: 'worker-a', turnId: 'two' });
  const job = await operations.admitDetached({ sessionId: 'caller', spec: { command: 'verify' } });
  await operations.completeDetached(job.id, { exitCode: 0, logTail: 'all passed' });
  const args = { operation_id: job.id };
  const read = await runtime.execute(owner, 'detached_result', args);
  assert.equal(read.result.logTail, 'all passed');
  const ack = { ...args, acknowledge_version: read.result_version };
  for (const attempt of [args, ack]) {
    await assert.rejects(runtime.execute(other, 'detached_result', attempt), { code: 'detached_operation_not_found' });
  }
  await assert.rejects(runtime.execute(owner, 'detached_result', { ...ack, session_id: 'caller' }), { code: 'invalid_arguments' });
  await assert.rejects(runtime.execute(owner, 'detached_result', { ...args, acknowledge_version: null }), { code: 'invalid_arguments' });
  const outbox = createOutbox({ store });
  const [claimed] = await outbox.claim({ workerId: 'delivery', limit: 1 });
  assert.equal((await runtime.execute(owner, 'detached_result', ack)).notification, 'leased');
  assert.equal((await outbox.get(claimed.id)).state, 'leased');
  await outbox.defer(claimed.id, claimed.leaseToken, 'busy', { delayMs: 0 });
  assert.equal((await runtime.execute(owner, 'detached_result', ack)).notification, 'withdrawn');
});

test('preferred wait_for_user_answer and its legacy alias share one idempotent signal', async t => {
  const { runtime, userInputSignals } = fixture(t);
  const capability = runtime.issueContext({ sessionId: 'caller', turnId: 'turn-question' });
  const args = {
    question: '选择发布环境',
    reason: '两个环境的发布风险不同',
    options: ['测试环境', '生产环境'],
  };
  const first = await runtime.execute(capability, 'wait_for_user_answer', args);
  const duplicate = await runtime.execute(capability, 'request_user_input', args);
  assert.equal(first.status, 'waiting_reply_signal_recorded');
  assert.equal(first.request_id, duplicate.request_id);
  assert.equal(duplicate.duplicate, true);
  assert.equal(userInputSignals.length, 1);
  assert.deepEqual(userInputSignals[0].options, args.options);
  assert.equal(userInputSignals[0].turnId, 'turn-question');
});

test('request_user_input validates bounded choices without dispatching work', async t => {
  const { admissions, runtime } = fixture(t);
  const capability = runtime.issueContext({ sessionId: 'caller', turnId: 'turn-invalid-question' });
  await assert.rejects(
    runtime.execute(capability, 'request_user_input', {
      question: '请选择',
      options: ['唯一选项'],
      allow_multiple: true,
    }),
    error => error.code === 'invalid_arguments',
  );
  assert.equal(admissions.length, 0);
});

test('request_secret_input records a secret-mode signal and never returns a value path', async t => {
  const { runtime, userInputSignals } = fixture(t);
  const capability = runtime.issueContext({ sessionId: 'caller', turnId: 'turn-secret' });
  const args = { name: 'OPENAI_API_KEY', question: '请填写 OpenAI API Key', reason: '调用发布接口' };
  const first = await runtime.execute(capability, 'request_secret_input', args);
  const duplicate = await runtime.execute(capability, 'request_secret_input', args);
  assert.equal(first.status, 'waiting_secret_input_recorded');
  assert.equal(first.secret_name, 'OPENAI_API_KEY');
  assert.equal(first.request_id, duplicate.request_id);
  assert.equal(duplicate.duplicate, true);
  assert.equal(userInputSignals.length, 1);
  assert.equal(userInputSignals[0].inputType, 'secret');
  assert.equal(userInputSignals[0].secretName, 'OPENAI_API_KEY');
  assert.deepEqual(userInputSignals[0].options, []);
  // The tool contract must steer the model away from expecting the value.
  assert.match(first.instruction, /NEVER returned to you/);
  // Bad names and unknown arguments are rejected.
  const bad = runtime.issueContext({ sessionId: 'caller', turnId: 'turn-secret-bad' });
  await assert.rejects(
    runtime.execute(capability, 'request_secret_input', { name: '../etc/passwd', question: 'x' }),
    error => error.code === 'invalid_arguments',
  );
  await assert.rejects(
    runtime.execute(bad, 'request_secret_input', { ...args, value: 'sk-leak' }),
    error => error.code === 'invalid_arguments',
  );
});

test('list_secrets projects metadata only', async t => {
  const { runtime } = fixture(t, {
    listSecrets: () => [
      { name: 'OPENAI_API_KEY', description: '主账号', updatedAt: '2026-09-19T00:00:00.000Z' },
      { name: 'github_token', description: '', updatedAt: null },
    ],
  });
  const capability = runtime.issueContext({ sessionId: 'caller', turnId: 'turn-list-secrets' });
  const result = await runtime.execute(capability, 'list_secrets', {});
  assert.equal(result.ok, true);
  assert.deepEqual(result.secrets.map(s => s.name), ['OPENAI_API_KEY', 'github_token']);
  for (const secret of result.secrets) {
    assert.ok(!('value' in secret), 'list_secrets must never expose values');
  }
  // Unknown arguments are rejected even for a read-only tool.
  await assert.rejects(
    runtime.execute(capability, 'list_secrets', { name: 'x' }),
    error => error.code === 'invalid_arguments',
  );
});

test('run_with_secrets / http_request_with_secret forward only names and map secret-tool errors', async t => {
  const calls = [];
  const { SecretToolError } = require('../src/native/binding').secretTools;
  const { runtime } = fixture(t, {
    secretTools: {
      runWithSecrets: async (context, args) => {
        calls.push({ tool: 'run', sessionId: context.sessionId, args });
        if (args.secrets[0] === 'MISSING') throw new SecretToolError('unknown_secret', 'no such entry', 404);
        return { ok: true, exit_code: 0, stdout: '[REDACTED:ARK_API_KEY]' };
      },
      httpRequestWithSecret: async (context, args) => {
        calls.push({ tool: 'http', sessionId: context.sessionId, args });
        return { ok: true, status: 200 };
      },
    },
  });
  const capability = runtime.issueContext({ sessionId: 'caller', turnId: 'turn-secret-tools' });
  const run = await runtime.execute(capability, 'run_with_secrets', { secrets: ['ARK_API_KEY'], command: 'true' });
  assert.equal(run.stdout, '[REDACTED:ARK_API_KEY]');
  const http = await runtime.execute(capability, 'http_request_with_secret', { url: 'https://a.example.com/' });
  assert.equal(http.status, 200);
  assert.deepEqual(calls.map(c => c.sessionId), ['caller', 'caller']);
  await assert.rejects(
    runtime.execute(capability, 'run_with_secrets', { secrets: ['MISSING'], command: 'true' }),
    error => error.code === 'unknown_secret' && error.statusCode === 404,
  );
});

test('secret tools answer secret_tools_unavailable when the host did not configure them', async t => {
  const { runtime } = fixture(t);
  const capability = runtime.issueContext({ sessionId: 'caller', turnId: 'turn-secret-tools-off' });
  for (const tool of ['run_with_secrets', 'http_request_with_secret']) {
    await assert.rejects(
      runtime.execute(capability, tool, {}),
      error => error.code === 'secret_tools_unavailable' && error.statusCode === 501,
    );
  }
});

test('generate_image is capability-scoped to an eligible host bridge and keeps its artifact-only result', async t => {
  const calls = [];
  const { runtime } = fixture(t, {
    imageBridge: {
      isEligible: session => session?.id === 'caller',
      generate: async input => {
        calls.push(input);
        return { ok: true, artifact: { url: '/artifacts/image_safe/image.png', path: '/private/not-exposed.png' } };
      },
    },
  });
  const capability = runtime.issueContext({ sessionId: 'caller', turnId: 'turn-image', taskId: 'task-a' });
  const result = await runtime.execute(capability, 'generate_image', {
    prompt: 'a calm blue circle', reference_image_paths: ['/workspace/reference.png'],
  });
  assert.equal(result.artifact.url, '/artifacts/image_safe/image.png');
  assert.equal(calls.length, 1);
  assert.equal(calls[0].context.sessionId, 'caller');
  assert.equal(calls[0].session.id, 'caller');
  await assert.rejects(
    runtime.execute(capability, 'generate_image', { prompt: 'x', credential: 'no' }),
    error => error.code === 'invalid_arguments',
  );
});

test('generate_image is unavailable to a non-eligible session without invoking the bridge', async t => {
  let calls = 0;
  const { runtime } = fixture(t, {
    imageBridge: { isEligible: () => false, generate: async () => { calls += 1; } },
  });
  const capability = runtime.issueContext({ sessionId: 'caller', turnId: 'turn-no-image' });
  await assert.rejects(
    runtime.execute(capability, 'generate_image', { prompt: 'x' }),
    error => error.code === 'image_generation_unavailable' && error.statusCode === 409,
  );
  assert.equal(calls, 0);
});

test('get_task_context is read-only, paginated and scoped to the caller capability', async t => {
  const calls = [];
  const { runtime } = fixture(t, { getTaskContext: async (context, query) => {
    calls.push({ ...context, query });
    return { ok: true, current_task_id: context.taskId, task_ids: ['task-old'], context: 'bounded' };
  } });
  const capability = runtime.issueContext({ sessionId: 'caller', turnId: 'turn-context', taskId: 'task-current' });
  const result = await runtime.execute(capability, 'get_task_context', {});
  assert.equal(result.current_task_id, 'task-current');
  assert.equal(calls[0].sessionId, 'caller');
  const query = { task_id: 'task-old', message_id: 'source:msg', offset: 12000 };
  await runtime.execute(capability, 'get_task_context', query);
  assert.deepEqual(calls[1].query, query);
  await assert.rejects(runtime.execute(capability, 'get_task_context', { limit: 0 }), { code: 'invalid_arguments' });
  await assert.rejects(runtime.execute(capability, 'get_task_context', { offset: -1 }), { code: 'invalid_arguments' });
  await assert.rejects(runtime.execute(capability, 'get_task_context', { session_id: 'unrelated' }), {
    code: 'invalid_arguments',
  });
});

test('external callback wait is session-bound, at-most-once, and never exposes raw injection controls', async t => {
  const { externalWaitRegistrations, runtime } = fixture(t);
  const capability = runtime.issueContext({
    sessionId: 'caller',
    turnId: 'turn-callback',
    taskId: 'task-1',
    baseUrl: 'http://127.0.0.1:3000',
  });
  const args = {
    mode: 'callback',
    reason: '等待 CI 发布结果',
    timeout_seconds: 300,
    idempotency_key: 'ci-release-42',
  };
  const first = await runtime.execute(capability, 'wait_for_external_result', args);
  assert.equal(first.ok, true);
  assert.equal(first.duplicate, false);
  assert.match(
    first.callback_url,
    /^http:\/\/127\.0\.0\.1:3000\/api\/wait\/wait-router-[a-f0-9]{24}\/resolve\?token=callback-secret$/,
  );
  assert.equal('token' in first, false);
  assert.deepEqual(externalWaitRegistrations[0], {
    id: first.wait_id,
    session: 'caller',
    mode: 'callback',
    reason: '等待 CI 发布结果',
    source: 'router-mcp',
    taskId: 'task-1',
    registrationFingerprint: externalWaitRegistrations[0].registrationFingerprint,
    timeoutSec: 300,
  });
  assert.equal('pollCmd' in externalWaitRegistrations[0], false);
  assert.equal('pollUrl' in externalWaitRegistrations[0], false);
  assert.equal('injectPrefix' in externalWaitRegistrations[0], false);

  const replay = await runtime.execute(capability, 'wait_for_external_result', args);
  assert.equal(replay.wait_id, first.wait_id);
  assert.equal(replay.duplicate, true);
  assert.equal(replay.callback_url, null);
  assert.equal(replay.callback_url_unavailable, true);
  assert.equal(externalWaitRegistrations.length, 1);

  await assert.rejects(
    runtime.execute(capability, 'wait_for_external_result', {
      ...args,
      reason: 'same key, different purpose',
    }),
    error => error.code === 'idempotency_conflict',
  );
  await assert.rejects(
    runtime.execute(capability, 'wait_for_external_result', {
      mode: 'delay',
      reason: 'same key, different mode',
      delay_seconds: 30,
      idempotency_key: args.idempotency_key,
    }),
    error => error.code === 'idempotency_conflict',
  );
});

test('durable delay can be inspected and cancelled only by its owning session', async t => {
  const { externalWaits, runtime } = fixture(t);
  const capability = runtime.issueContext({
    sessionId: 'caller',
    turnId: 'turn-delay',
    baseUrl: 'http://127.0.0.1:3000',
  });
  const created = await runtime.execute(capability, 'wait_for_external_result', {
    mode: 'delay',
    reason: '十分钟后复查部署',
    delay_seconds: 600,
  });
  assert.equal(created.ok, true);
  assert.equal(created.duplicate, false);
  assert.equal(created.due_at, 610_000);

  const duplicate = await runtime.execute(capability, 'wait_for_external_result', {
    mode: 'delay',
    reason: '十分钟后复查部署',
    delay_seconds: 600,
  });
  assert.equal(duplicate.wait_id, created.wait_id);
  assert.equal(duplicate.duplicate, true);

  const status = await runtime.execute(capability, 'get_external_wait', {
    wait_id: created.wait_id,
  });
  assert.equal(status.status, 'pending');
  assert.equal(status.reason, '十分钟后复查部署');

  const otherSession = runtime.issueContext({
    sessionId: 'worker-a',
    turnId: 'turn-other',
  });
  await assert.rejects(
    runtime.execute(otherSession, 'get_external_wait', { wait_id: created.wait_id }),
    error => error.code === 'external_wait_not_found',
  );
  externalWaits.set('wait_system_internal', {
    id: 'wait_system_internal',
    sessionId: 'caller',
    mode: 'delay',
    status: 'pending',
  });
  await assert.rejects(
    runtime.execute(capability, 'cancel_external_wait', {
      wait_id: 'wait_system_internal',
    }),
    error => error.code === 'external_wait_not_found',
  );

  const cancelled = await runtime.execute(capability, 'cancel_external_wait', {
    wait_id: created.wait_id,
  });
  assert.equal(cancelled.status, 'cancelled');
  assert.equal(cancelled.duplicate, false);
  const replayedCancel = await runtime.execute(capability, 'cancel_external_wait', {
    wait_id: created.wait_id,
  });
  assert.equal(replayedCancel.duplicate, true);

  const replayedRegistration = await runtime.execute(capability, 'wait_for_external_result', {
    mode: 'delay',
    reason: '十分钟后复查部署',
    delay_seconds: 600,
  });
  assert.equal(replayedRegistration.wait_id, created.wait_id);
  assert.equal(replayedRegistration.status, 'cancelled');
  assert.match(replayedRegistration.instruction, /already cancelled/);
});

test('external wait rejects unsupported modes, ambiguous timing, and per-session overflow', async t => {
  const { runtime } = fixture(t);
  const capability = runtime.issueContext({
    sessionId: 'caller',
    turnId: 'turn-wait-bounds',
    baseUrl: 'http://127.0.0.1:3000',
  });
  for (const [args, code] of [
    [{ mode: 'poll', reason: 'run a command' }, 'invalid_arguments'],
    [{ mode: 'delay', reason: 'missing duration' }, 'invalid_arguments'],
    [{
      mode: 'callback', reason: 'ambiguous', delay_seconds: 10,
    }, 'invalid_arguments'],
    [{
      mode: 'delay', reason: 'ambiguous', delay_seconds: 10, timeout_seconds: 20,
    }, 'invalid_arguments'],
    [{
      mode: 'delay',
      reason: 'must not accept host controls',
      delay_seconds: 10,
      session_id: 'worker-a',
      pollCmd: 'echo unsafe',
    }, 'invalid_arguments'],
  ]) {
    await assert.rejects(
      runtime.execute(capability, 'wait_for_external_result', args),
      error => error.code === code,
    );
  }
  for (let index = 0; index < 8; index++) {
    const wait = await runtime.execute(capability, 'wait_for_external_result', {
      mode: 'delay',
      reason: `bounded ${index}`,
      delay_seconds: index + 1,
      idempotency_key: `bounded-${index}`,
    });
    assert.equal(wait.ok, true);
  }
  await assert.rejects(
    runtime.execute(capability, 'wait_for_external_result', {
      mode: 'delay',
      reason: 'one too many',
      delay_seconds: 20,
      idempotency_key: 'bounded-overflow',
    }),
    error => error.code === 'external_wait_limit',
  );
});

test('route_task durably admits one-way work and is turn-idempotent', async t => {
  const { admissions, operations, runtime } = fixture(t);
  const capability = runtime.issueContext({ sessionId: 'caller', turnId: 'turn-1' });
  const first = await runtime.execute(capability, 'route_task', {
    target_session_id: 'worker-a',
    message: 'inspect the module',
  });
  const duplicate = await runtime.execute(capability, 'route_task', {
    target_session_id: 'worker-a',
    message: 'inspect the module',
  });
  assert.equal(first.ok, true);
  assert.equal(first.operation_id, duplicate.operation_id);
  assert.equal(duplicate.duplicate, true);
  assert.equal(admissions[0].opts.oneWay, true);
  assert.equal(admissions[0].opts.replyTo, null);
  assert.equal(admissions[0].opts.taskId, undefined, 'router delegates identity selection to the canonical task service');
  const operation = await operations.get(first.operation_id);
  assert.equal(operation.spec.resultMode, 'none');
  assert.equal(operation.spec.taskId, first.task_id);
});

test('route_task attributes the sender so the recipient can trace who dispatched', async t => {
  const { admissions, runtime } = fixture(t);
  const capability = runtime.issueContext({ sessionId: 'caller', turnId: 'turn-sender' });
  await runtime.execute(capability, 'route_task', {
    target_session_id: 'worker-a',
    message: 'inspect the module',
  });
  // The delivered message carries an attribution line naming the caller, with
  // the caller's own content preserved verbatim after it.
  assert.match(
    admissions[0].message,
    /^\[Dispatched by: caller · caller\]\n\ninspect the module$/,
  );
  // The caller is still passed as structured metadata for the task board.
  assert.equal(admissions[0].opts.ownerSessionId, 'caller');
});

test('route_task preserves the recipient task across turns without inheriting caller identity', async t => {
  let active = {
    turnId: 'turn-task-start',
    taskId: 'tsk-canonical-upstream',
    taskStart: true,
    taskSource: 'task-board',
  };
  const { admissions, operations, runtime } = fixture(t, {
    resolveContext: () => active,
  });
  const capability = runtime.issueContext({ sessionId: 'caller', dynamic: true });
  const first = await runtime.execute(capability, 'route_task', {
    target_session_id: 'worker-a',
    message: 'initial work',
  });
  active = {
    turnId: 'turn-task-followup',
    taskId: 'tsk-canonical-upstream',
    taskStart: false,
    taskSource: 'task-board',
  };
  const followup = await runtime.execute(capability, 'route_task', {
    target_session_id: 'worker-a',
    message: 'follow-up details',
  });
  assert.equal(first.task_id, 'tsk-worker-a');
  assert.equal(followup.task_id, first.task_id);
  assert.notEqual(followup.operation_id, first.operation_id);
  assert.equal(admissions.length, 2);
  assert.deepEqual(admissions.map(item => item.opts.taskId), [undefined, undefined]);
  assert.deepEqual(admissions.map(item => item.opts.taskSource), [undefined, undefined]);
  assert.equal((await operations.list({ kind: 'dispatch' })).length, 2);
});

test('ordinary route_task uses the recipient canonical identity', async t => {
  const { admissions, runtime } = fixture(t, {
    resolveContext: () => ({
      turnId: 'turn-unrelated',
      taskId: 'tsk-unfinished-prior',
      taskStart: false,
      taskSource: 'router-tool',
    }),
  });
  const capability = runtime.issueContext({ sessionId: 'caller', dynamic: true });
  const result = await runtime.execute(capability, 'route_task', {
    target_session_id: 'worker-a',
    message: 'supplement this worker task',
  });
  assert.notEqual(result.task_id, 'tsk-unfinished-prior');
  assert.equal(result.task_id, 'tsk-worker-a');
  assert.equal(admissions[0].opts.taskStart, undefined);
  assert.equal(admissions[0].opts.taskId, undefined, 'router delegates identity selection to the canonical task service');
});

test('explicit idempotency survives a fresh turn without creating a second logical task', async t => {
  const { admissions, operations, runtime } = fixture(t);
  const args = {
    target_session_id: 'worker-a',
    message: 'idempotent work',
    idempotency_key: 'delivery-stable-1',
  };
  const first = await runtime.execute(
    runtime.issueContext({ sessionId: 'caller', turnId: 'turn-retry-1' }),
    'route_task',
    args,
  );
  const replay = await runtime.execute(
    runtime.issueContext({ sessionId: 'caller', turnId: 'turn-retry-2' }),
    'route_task',
    args,
  );
  assert.equal(replay.task_id, first.task_id);
  assert.equal(replay.operation_id, first.operation_id);
  assert.equal(replay.duplicate, true);
  assert.equal((await operations.list({ kind: 'dispatch' })).length, 1);
  assert.equal(admissions.length, 2, 'both HTTP/tool attempts reach the canonical idempotent admission');
});

test('dispatch_master returns admitted immediately and backflow outbox is emitted on completion', async t => {
  const { admissions, operations, runtime, store } = fixture(t);
  const masterCapability = runtime.issueContext({ sessionId: 'caller', turnId: 'turn-master' });
  const result = await runtime.execute(masterCapability, 'dispatch_master', {
    target_session_id: 'worker-a',
    message: 'run deterministic checks',
    idempotency_key: 'master-1',
    mode: 'async',
  });
  assert.equal(result.ok, true);
  assert.equal(result.admitted, true);
  assert.equal(result.status, 'admitted');
  assert.equal(result.queued, true);
  assert.equal(result.result, undefined);
  assert.match(result.instruction, /Do not poll/);
  assert.match(result.instruction, /end this turn naturally/);
  assert.equal(admissions.length, 1);
  assert.match(admissions[0].message, /dispatch_slave/);
  assert.match(admissions[0].message, /do not poll/);
  const operationId = result.operation_id;
  // The receipt address travels with the task text: the id printed in the
  // 【回传要求】 instruction IS the admitted operation id.
  assert.match(admissions[0].message, new RegExp(operationId));
  const slaveCapability = runtime.issueContext({
    sessionId: 'worker-a',
    turnId: 'turn-slave',
    originDispatchId: operationId,
  });
  const slave = await runtime.execute(slaveCapability, 'dispatch_slave', {
    operation_id: operationId,
    result: 'checks passed',
  });
  assert.equal(slave.accepted, true);
  const snapshot = await store.snapshot();
  const outboxEntry = snapshot.outbox[`operation:${operationId}:result`];
  assert.ok(outboxEntry, 'backflow outbox entry must exist');
  assert.equal(outboxEntry.payload.type, 'dispatch.result');
  assert.match(outboxEntry.payload.deliveryText, /📜 dispatch 结果回流/);
  assert.match(outboxEntry.payload.deliveryText, /checks passed/);
});

test('dispatch_master requires an explicit receipt mode and rejects async timeouts', async t => {
  const { runtime } = fixture(t);
  const capability = runtime.issueContext({ sessionId: 'caller', turnId: 'turn-mode-guard' });
  await assert.rejects(
    runtime.execute(capability, 'dispatch_master', {
      target_session_id: 'worker-a', message: 'missing mode',
    }),
    error => error.code === 'invalid_arguments' && /mode must be sync or async/.test(error.message),
  );
  await assert.rejects(
    runtime.execute(capability, 'dispatch_master', {
      target_session_id: 'worker-a', message: 'invalid async timeout',
      mode: 'async', timeout_seconds: 30,
    }),
    error => error.code === 'invalid_arguments' && /only valid when mode is sync/.test(error.message),
  );
});

test('dispatch_master retry reattaches idempotently without duplicate operations', async t => {
  const { admissions, operations, runtime } = fixture(t);
  const capability = runtime.issueContext({ sessionId: 'caller', turnId: 'turn-retry' });
  const args = {
    target_session_id: 'worker-a',
    message: 'slow task',
    idempotency_key: 'slow-1',
    mode: 'async',
  };
  const first = await runtime.execute(capability, 'dispatch_master', args);
  assert.equal(first.ok, true);
  assert.equal(first.admitted, true);
  assert.equal(first.status, 'admitted');
  assert.equal((await operations.get(first.operation_id)).status, 'admitted');
  const retry = await runtime.execute(capability, 'dispatch_master', args);
  assert.equal(retry.ok, true);
  assert.equal(retry.operation_id, first.operation_id);
  assert.equal(retry.duplicate, true);
  assert.equal(admissions.length, 2);
  assert.equal(admissions[1].opts.idempotencyKey, admissions[0].opts.idempotencyKey);
  assert.equal((await operations.list({ kind: 'dispatch' })).length, 1);
});

test('dispatch_status recovers ambiguous receipts from durable operation and FIFO state', async t => {
  let admittedId = null;
  const { operations, runtime } = fixture(t, {
    schedulerStatus: async targetId => ({
      active: admittedId ? {
        entryId: `operation:${admittedId}:request`,
        taskId: 'task-live',
      } : null,
      queued: [],
      sessionId: targetId,
    }),
  });
  const capability = runtime.issueContext({ sessionId: 'caller', turnId: 'turn-recover' });
  const dispatched = await runtime.execute(capability, 'dispatch_master', {
    target_session_id: 'worker-a',
    message: 'ambiguous long task',
    idempotency_key: 'recover-1',
    mode: 'async',
  });
  admittedId = dispatched.operation_id;

  const recovered = await runtime.execute(capability, 'dispatch_status', {
    target_session_id: 'worker-a',
  });
  assert.equal(recovered.count, 1);
  assert.equal(recovered.dispatches[0].operation_id, admittedId);
  assert.equal(recovered.dispatches[0].queue_state, 'started');
  assert.equal(recovered.dispatches[0].terminal, false);
  assert.match(recovered.instruction, /Do not infer completion/);

  const exact = await runtime.execute(capability, 'dispatch_status', {
    operation_id: admittedId,
  });
  assert.equal(exact.dispatch.operation_id, admittedId);
  assert.match(exact.instruction, /Do not re-dispatch/);

  const bystander = runtime.issueContext({ sessionId: 'worker-a', turnId: 'turn-bystander' });
  await assert.rejects(
    runtime.execute(bystander, 'dispatch_status', { operation_id: admittedId }),
    error => error.code === 'dispatch_not_found',
  );

  await operations.completeDispatch(admittedId, {
    status: 'completed', sessionName: 'worker-a', text: 'finished safely',
  });
  const terminal = await runtime.execute(capability, 'dispatch_status', {
    operation_id: admittedId,
  });
  assert.equal(terminal.dispatch.terminal, true);
  assert.equal(terminal.dispatch.queue_state, 'terminal');
  assert.equal(terminal.dispatch.result, 'finished safely');
});

test('dispatch_status reads full results only after filtering and limiting references', async t => {
  const reads = [];
  const references = Array.from({ length: 500 }, (_, index) => ({
    id: `op_history_${index}`, kind: 'dispatch', ownerSessionId: 'caller',
    status: 'completed', createdAt: index,
    spec: { targetId: index % 2 ? 'worker-b' : 'worker-a' },
  }));
  const { runtime } = fixture(t, {
    operations: {
      async list() { throw new Error('full historical payload scan'); },
      async listReferences(query) {
        assert.equal(query.ownerSessionId, 'caller');
        assert.equal(query.kind, 'dispatch');
        return references;
      },
      async get(id) {
        reads.push(id);
        return { ...references.find(row => row.id === id), result: { text: `result ${id}` } };
      },
    },
  });
  const context = runtime.issueContext({ sessionId: 'caller', turnId: 'bounded-status' });
  const result = await runtime.execute(context, 'dispatch_status', {
    active_only: false, target_session_id: 'worker-a', limit: 2,
  });
  assert.deepEqual(reads, ['op_history_498', 'op_history_496']);
  assert.equal(result.count, 2);
  assert.equal(result.dispatches[0].result, 'result op_history_498');
});

test('target and slave lineage validation fail closed', async t => {
  const { operations, runtime } = fixture(t);
  const capability = runtime.issueContext({ sessionId: 'caller', turnId: 'turn-guard' });
  for (const [target, code] of [
    ['caller', 'self_dispatch'],
    ['worker-b', 'cross_directory'],
    ['commander', 'invalid_target'],
    ['aux', 'invalid_target'],
    ['terminal-a', 'terminal_target_requires_explicit_opt_in'],
    ['terminal-a-gw-chat', 'terminal_gateway_not_direct_target'],
    ['missing', 'target_not_found'],
  ]) {
    await assert.rejects(
      runtime.execute(capability, 'route_task', {
        target_session_id: target, message: 'x',
      }),
      error => error.code === code,
    );
  }
  await assert.rejects(
    runtime.execute(capability, 'dispatch_master', {
      target_session_id: 'terminal-a',
      message: 'must not reach a terminal by default',
      mode: 'async',
    }),
    error => error.code === 'terminal_target_requires_explicit_opt_in',
  );
  const genericTerminalCapability = runtime.issueContext({
    sessionId: 'caller',
    turnId: 'turn-terminal-generic',
    userText: '给我安装好 zcode 和 qoder 终端',
  });
  await assert.rejects(
    runtime.execute(genericTerminalCapability, 'route_task', {
      target_session_id: 'terminal-a',
      message: 'install terminal software',
      allow_terminal: true,
    }),
    error => error.code === 'terminal_target_not_explicitly_requested',
  );
  const terminalCapability = runtime.issueContext({
    sessionId: 'caller',
    turnId: 'turn-terminal-explicit',
    userText: '请把这个任务派给 terminal-a',
  });
  const terminal = await runtime.execute(terminalCapability, 'route_task', {
    target_session_id: 'terminal-a',
    message: 'run the explicitly requested command',
    allow_terminal: true,
  });
  assert.equal(terminal.ok, true);
  assert.equal(terminal.execution_session_id, 'terminal-a');
  const admitted = await operations.admitDispatch({
    ownerSessionId: 'caller',
    resultSessionId: 'caller',
    spec: {
      targetId: 'worker-a',
      chatId: 'worker-a',
      message: 'x',
      resultMode: 'tool',
    },
  });
  const wrongWorker = runtime.issueContext({
    sessionId: 'caller',
    turnId: 'turn-wrong',
  });
  await assert.rejects(
    runtime.execute(wrongWorker, 'dispatch_slave', {
      operation_id: admitted.id, result: 'spoofed',
    }),
    error => error.code === 'dispatch_not_addressed_to_caller',
  );
  await assert.rejects(
    runtime.execute(capability, 'dispatch_slave', { result: 'no operation id' }),
    error => error.code === 'invalid_arguments' && /operation_id is required/.test(error.message),
  );
});

test('slave receipts by id from any turn, and a late receipt corrects an auto-failed dispatch', async t => {
  const { operations, runtime, store } = fixture(t);
  // Real dispatch flow: the id printed in the task text is the admitted id.
  const masterCapability = runtime.issueContext({ sessionId: 'caller', turnId: 'turn-late' });
  const dispatched = await runtime.execute(masterCapability, 'dispatch_master', {
    target_session_id: 'worker-a',
    message: 'task that gets interrupted',
    idempotency_key: 'late-1',
    mode: 'async',
  });
  const operationId = dispatched.operation_id;

  // (a) The dispatched turn is long gone (interruption/continuation split):
  // the worker receipts from a fresh turn with NO originDispatchId, by id.
  // The host meanwhile auto-settled it as missing (finalizeDispatch parity).
  await operations.completeDispatch(operationId, {
    status: 'failed',
    sessionName: 'worker-a',
    text: 'worker 已结束，但没有调用 dispatch_slave 提交 async 回执。',
    error: 'missing receipt',
    source: 'missing_dispatch_slave',
  });
  const continuation = runtime.issueContext({
    sessionId: 'worker-a',
    turnId: 'turn-continuation',   // no originDispatchId on purpose
  });
  const corrected = await runtime.execute(continuation, 'dispatch_slave', {
    operation_id: operationId,
    result: 'finished after a continuation split',
  });
  assert.equal(corrected.accepted, true);
  assert.equal(corrected.corrected, true);
  assert.equal(corrected.status, 'completed');
  const operation = await operations.get(operationId);
  assert.equal(operation.status, 'completed');
  assert.equal(operation.result.text, 'finished after a continuation split');

  // The corrected receipt is a NEW outbox delivery (sequence-suffixed), so
  // the caller wakes with the correction; the original failure stays queued
  // in history.
  const snapshot = await store.snapshot();
  assert.ok(snapshot.outbox[`operation:${operationId}:result`], 'original auto-fail delivery');
  const correctedEntry = snapshot.outbox[`operation:${operationId}:result:2`];
  assert.ok(correctedEntry, 'corrected receipt delivery');
  assert.match(correctedEntry.payload.deliveryText, /迟到回执/);
  assert.match(correctedEntry.payload.deliveryText, /finished after a continuation split/);

  // (b) A receipt against a genuinely settled operation is a duplicate, not
  // another correction: the second receipt must not overwrite the first.
  const stale = await runtime.execute(continuation, 'dispatch_slave', {
    operation_id: operationId,
    result: 'late duplicate',
  });
  assert.equal(stale.duplicate, true);
  assert.equal(stale.corrected, undefined);
  assert.equal((await operations.get(operationId)).result.text, 'finished after a continuation split');
  assert.equal(snapshot.outbox[`operation:${operationId}:result:3`], undefined);
});

test('dispatch_master sync streams progress and returns final result inline without backflow', async t => {
  let progressSink = null;
  let unsubscribed = false;
  const { operations, runtime, store } = fixture(t, {
    subscribeDispatchProgress: ({ onProgress }) => {
      progressSink = onProgress;
      return () => { unsubscribed = true; };
    },
  });
  const progress = [];
  const capability = runtime.issueContext({ sessionId: 'caller', turnId: 'turn-sync' });
  const pending = runtime.execute(capability, 'dispatch_master', {
    target_session_id: 'worker-a',
    message: 'produce a synchronous result',
    idempotency_key: 'sync-1',
    mode: 'sync',
    timeout_seconds: 2,
  }, { onProgress: update => progress.push(update) });

  let operation;
  for (let i = 0; i < 20 && !operation; i++) {
    await new Promise(resolve => setImmediate(resolve));
    [operation] = await operations.list({ kind: 'dispatch' });
  }
  assert.ok(operation);
  progressSink({ kind: 'text', message: 'half way' });
  await operations.completeDispatch(operation.id, {
    status: 'completed', sessionName: 'worker-a', text: 'sync finished',
  });
  const result = await pending;
  assert.equal(result.ok, true);
  assert.equal(result.mode, 'sync');
  assert.equal(result.result, 'sync finished');
  assert.deepEqual(progress, [{ kind: 'text', message: 'half way' }]);
  assert.equal(unsubscribed, true);
  const snapshot = await store.snapshot();
  assert.equal(snapshot.outbox[`operation:${operation.id}:result`], undefined);
  assert.match(operation.spec.message, /reasoning\/thinking/);
  assert.doesNotMatch(operation.spec.message, /dispatch_slave/);
});

test('slave completion is exactly-once and capabilities revoke or expire', async t => {
  const clock = { value: 10 };
  const { operations, runtime } = fixture(t, {
    now: () => clock.value,
    capabilityTtlMs: 10,
  });
  const admitted = await operations.admitDispatch({
    ownerSessionId: 'caller',
    resultSessionId: 'caller',
    spec: {
      targetId: 'worker-a',
      chatId: 'worker-a',
      message: 'x',
      resultMode: 'tool',
    },
  });
  const slave = runtime.issueContext({
    sessionId: 'worker-a',
    turnId: 'turn-once',
    originDispatchId: admitted.id,
  });
  const first = await runtime.execute(slave, 'dispatch_slave', {
    operation_id: admitted.id, result: 'first',
  });
  const duplicate = await runtime.execute(slave, 'dispatch_slave', {
    operation_id: admitted.id, result: 'second',
  });
  assert.equal(first.duplicate, false);
  assert.equal(duplicate.duplicate, true);
  assert.equal((await operations.get(admitted.id)).result.text, 'first');

  const revoked = runtime.issueContext({ sessionId: 'caller', turnId: 'turn-revoke' });
  runtime.revoke(revoked);
  await assert.rejects(
    runtime.execute(revoked, 'route_task', {
      target_session_id: 'worker-a', message: 'x',
    }),
    error => error.code === 'invalid_capability',
  );
  const expired = runtime.issueContext({ sessionId: 'caller', turnId: 'turn-expire' });
  clock.value += 11;
  await assert.rejects(
    runtime.execute(expired, 'route_task', {
      target_session_id: 'worker-a', message: 'x',
    }),
    error => error.code === 'expired_capability',
  );
});

test('persistent CLI capability resolves the active turn dynamically', async t => {
  let active = null;
  const { admissions, runtime } = fixture(t, {
    resolveContext: () => active,
  });
  const capability = runtime.issueContext({
    sessionId: 'caller',
    dynamic: true,
  });
  await assert.rejects(
    runtime.execute(capability, 'route_task', {
      target_session_id: 'worker-a', message: 'queued work',
    }),
    error => error.code === 'turn_not_active',
  );
  active = { turnId: 'turn-dynamic-1', originDispatchId: null };
  const first = await runtime.execute(capability, 'route_task', {
    target_session_id: 'worker-a', message: 'queued work',
  });
  active = { turnId: 'turn-dynamic-2', originDispatchId: null };
  const second = await runtime.execute(capability, 'route_task', {
    target_session_id: 'worker-a', message: 'queued work',
  });
  assert.notEqual(first.operation_id, second.operation_id);
  assert.equal(admissions.length, 2);
});

test('admission observers receive the turn correlation captured before dispatch resolves', async t => {
  let active = { turnId: 'turn-original', requestId: 'request-original' };
  let releaseDispatch;
  let markEntered;
  const dispatchGate = new Promise(resolve => { releaseDispatch = resolve; });
  const dispatchEntered = new Promise(resolve => { markEntered = resolve; });
  const observed = [];
  const { runtime } = fixture(t, {
    resolveContext: () => active,
    dispatchToSession: async targetId => {
      markEntered();
      await dispatchGate;
      return {
        ok: true,
        operationId: 'op-correlation-original',
        status: 'admitted',
        duplicate: false,
        chatId: targetId,
      };
    },
    onAdmitted: async admission => { observed.push(admission); },
  });
  const capability = runtime.issueContext({ sessionId: 'caller', dynamic: true });
  const pending = runtime.execute(capability, 'route_task', {
    target_session_id: 'worker-a',
    message: 'capture this turn',
  });
  await dispatchEntered;
  active = { turnId: 'turn-next', requestId: 'request-next' };
  releaseDispatch();
  await pending;

  assert.equal(observed.length, 1);
  assert.equal(observed[0].callerTurnId, 'turn-original');
  assert.equal(observed[0].callerRequestId, 'request-original');
  assert.equal(observed[0].operationId, 'op-correlation-original');
});

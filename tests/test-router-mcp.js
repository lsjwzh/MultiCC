'use strict';

const assert = require('node:assert/strict');
const { spawn } = require('child_process');
const fs = require('fs');
const http = require('http');
const readline = require('readline');
const test = require('node:test');

async function listen(server) {
  await new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', resolve);
  });
  return server.address().port;
}

async function close(server) {
  await new Promise(resolve => server.close(resolve));
}

function clientFor(port, originDispatchId = '', imageBridge = false) {
  const env = {
    ...process.env,
    MULTICC_BASE_URL: `http://127.0.0.1:${port}`,
    MULTICC_ROUTER_CAPABILITY: 'cap-test',
    MULTICC_ORIGIN_DISPATCH_ID: originDispatchId,
  };
  // The host may mark this very process image-bridge-eligible; keep the child
  // hermetic so non-eligible cases never inherit MULTICC_IMAGE_BRIDGE.
  if (imageBridge) env.MULTICC_IMAGE_BRIDGE = '1';
  else delete env.MULTICC_IMAGE_BRIDGE;
  const child = spawn(process.execPath, [
    require.resolve('../src/native/detached-client-entry'),
  ], {
    env,
    stdio: ['pipe', 'pipe', 'pipe'],
  });
  const pending = new Map();
  const notifications = [];
  const lines = readline.createInterface({ input: child.stdout, crlfDelay: Infinity });
  child.once('exit', (code, signal) => {
    for (const waiter of pending.values()) {
      waiter.reject(new Error(`Router MCP exited: ${signal || code}`));
    }
    pending.clear();
  });
  lines.on('line', line => {
    const message = JSON.parse(line);
    if (message.id == null) {
      notifications.push(message);
      return;
    }
    const waiter = pending.get(message.id);
    if (waiter) {
      pending.delete(message.id);
      waiter.resolve(message);
    }
  });
  let sequence = 0;
  function call(method, params = {}) {
    const id = ++sequence;
    return new Promise((resolve, reject) => {
      pending.set(id, { resolve, reject });
      child.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', id, method, params })}\n`);
    });
  }
  function notify(method, params) {
    child.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', method, params })}\n`);
  }
  async function stop() {
    if (child.exitCode !== null || child.signalCode !== null) return;
    child.stdin.end();
    await new Promise(resolve => {
      child.once('exit', resolve);
      setTimeout(() => {
        if (child.exitCode == null) child.kill('SIGTERM');
      }, 500).unref();
    });
  }
  return { call, notify, notifications, stop };
}

test('stdio MCP handles ping and cancellation while a router call is waiting', { timeout: 10000 }, async t => {
  let opened;
  const received = new Promise(resolve => { opened = resolve; });
  const server = http.createServer(req => {
    req.resume();
    req.on('end', () => opened());
  });
  const client = clientFor(await listen(server));
  t.after(async () => { await client.stop(); await close(server); });
  const dispatch = client.call('tools/call', {
    name: 'dispatch_master', arguments: { target_session_id: 'worker', message: 'work', mode: 'sync' },
  });
  await received;
  assert.deepEqual((await client.call('ping')).result, {});
  client.notify('notifications/cancelled', { requestId: 1 });
  const response = await dispatch;
  assert.equal(response.result.structuredContent.code, 'router_call_interrupted');
  assert.equal(response.result.structuredContent.recovery_tool, 'dispatch_status');
});

test('stdio MCP advertises scoped tools and bridges calls with the capability', async t => {
  const requests = [];
  const server = http.createServer((req, res) => {
    let body = '';
    req.setEncoding('utf8');
    req.on('data', chunk => { body += chunk; });
    req.on('end', () => {
      requests.push({
        url: req.url,
        capability: req.headers['x-multicc-router-capability'],
        body: JSON.parse(body),
      });
      if (req.url.endsWith('/dispatch_master') && JSON.parse(body).arguments?.mode === 'sync') {
        res.setHeader('content-type', 'application/x-ndjson');
        res.write(`${JSON.stringify({ type: 'progress', progress: { kind: 'reasoning', message: 'worker thought' } })}\n`);
        res.write(`${JSON.stringify({ type: 'progress', progress: { kind: 'text', message: 'worker delta' } })}\n`);
        res.end(`${JSON.stringify({ type: 'result', result: { ok: true, mode: 'sync', result: 'worker final' } })}\n`);
        return;
      }
      res.setHeader('content-type', 'application/json');
      res.end(JSON.stringify({
        ok: true,
        result: { ok: true, operation_id: 'op-1' },
      }));
    });
  });
  const port = await listen(server);
  t.after(() => close(server));

  const plain = clientFor(port);
  t.after(() => plain.stop());
  const initialized = await plain.call('initialize', { protocolVersion: '2025-06-18' });
  assert.equal(initialized.result.serverInfo.name, 'multicc-router');
  const listed = await plain.call('tools/list');
  assert.deepEqual(listed.result.tools.map(tool => tool.name), [
    'get_task_context',
    'wait_for_user_answer', 'request_secret_input', 'list_secrets',
    'run_with_secrets', 'http_request_with_secret',
    'wait_for_external_result', 'get_external_wait', 'cancel_external_wait', 'detached_result',
    'list_machines', 'route_task', 'dispatch_cancel', 'dispatch_status', 'dispatch_master',
    'dispatch_slave',
  ]);
  const contextTool = listed.result.tools.find(tool => tool.name === 'get_task_context');
  assert.deepEqual(Object.keys(contextTool.inputSchema.properties), ['task_id', 'before', 'message_id', 'offset', 'limit']);
  assert.equal(contextTool.annotations.readOnlyHint, true);
  assert.match(contextTool.description, /across projects without a relationship requirement/);
  assert.match(contextTool.inputSchema.properties.task_id.description, /another project or an unrelated task/);
  const questionTool = listed.result.tools.find(tool => tool.name === 'wait_for_user_answer');
  assert.deepEqual(questionTool.inputSchema.required, ['question']);
  assert.equal(questionTool.inputSchema.properties.options.maxItems, 12);
  assert.match(questionTool.description, /blocking question/);
  const externalWaitTool = listed.result.tools
    .find(tool => tool.name === 'wait_for_external_result');
  assert.deepEqual(externalWaitTool.inputSchema.properties.mode.enum, [
    'callback', 'delay',
  ]);
  assert.equal(externalWaitTool.annotations.idempotentHint, false);
  for (const forbidden of [
    'session_id', 'pollCmd', 'pollUrl', 'cwd', 'injectPrefix', 'message',
  ]) {
    assert.equal(forbidden in externalWaitTool.inputSchema.properties, false);
  }
  const waitStatusTool = listed.result.tools
    .find(tool => tool.name === 'get_external_wait');
  assert.deepEqual(waitStatusTool.inputSchema.required, ['wait_id']);
  assert.equal(waitStatusTool.annotations.readOnlyHint, true);
  const detachedTool = listed.result.tools.find(tool => tool.name === 'detached_result');
  assert.deepEqual(detachedTool.inputSchema.required, ['operation_id']);
  assert.deepEqual(Object.keys(detachedTool.inputSchema.properties), ['operation_id', 'acknowledge_version']);
  assert.equal(detachedTool.annotations.readOnlyHint, false);
  const asked = await plain.call('tools/call', {
    name: 'wait_for_user_answer',
    arguments: {
      question: '选择发布环境',
      options: ['测试环境', '生产环境'],
    },
  });
  assert.equal(asked.result.isError, false);
  assert.equal(requests[0].url, '/api/internal/router-tools/wait_for_user_answer');
  assert.deepEqual(requests[0].body.arguments.options, ['测试环境', '生产环境']);
  const routeSchema = listed.result.tools.find(tool => tool.name === 'route_task').inputSchema;
  const routeTool = listed.result.tools.find(tool => tool.name === 'route_task');
  for (const name of ['route_task', 'dispatch_master']) {
    const tool = listed.result.tools.find(item => item.name === name);
    assert.match(tool.description, /Never pre-create tasks through management HTTP APIs/);
    assert.match(tool.description, /new_task/);
  }
  assert.match(routeTool.description, /busy.*available|available.*busy/i);
  assert.match(routeSchema.properties.target_session_id.description, /busy.*available|available.*busy/i);
  assert.match(routeSchema.properties.message.description, /objective/i);
  assert.match(routeSchema.properties.message.description, /constraints/i);
  assert.match(routeSchema.properties.message.description, /acceptance/i);
  assert.match(routeSchema.properties.message.description, /necessary/i);
  assert.match(routeSchema.properties.message.description, /redact|secret/i);
  assert.deepEqual(routeSchema.properties.allow_terminal, {
    type: 'boolean',
    default: false,
    description: 'Set true only when the originating user message names this terminal session by its exact id or complete label. Mentioning terminal/CLI software is not sufficient.',
  });
  const called = await plain.call('tools/call', {
    name: 'route_task',
    arguments: { target_session_id: 'worker', message: 'do it' },
  });
  assert.equal(called.result.isError, false);
  assert.equal(called.result.structuredContent.operation_id, 'op-1');
  assert.equal(requests[1].url, '/api/internal/router-tools/route_task');
  assert.equal(requests[1].capability, 'cap-test');
  assert.deepEqual(requests[1].body.arguments, {
    target_session_id: 'worker',
    message: 'do it',
  });
  const masterTool = listed.result.tools.find(tool => tool.name === 'dispatch_master');
  assert.deepEqual(masterTool.inputSchema.required, ['message', 'mode']);
  assert.deepEqual(masterTool.inputSchema.properties.mode.enum, ['sync', 'async']);
  assert.match(masterTool.description, /do not poll/i);
  assert.match(masterTool.description, /dispatch_status/);
  assert.match(masterTool.description, /busy.*available|available.*busy/i);
  const dispatchStatusTool = listed.result.tools.find(tool => tool.name === 'dispatch_status');
  assert.equal(dispatchStatusTool.annotations.readOnlyHint, true);
  assert.equal(dispatchStatusTool.inputSchema.required, undefined);
  assert.match(dispatchStatusTool.description, /terminated stream/);
  const sync = await plain.call('tools/call', {
    name: 'dispatch_master',
    arguments: {
      target_session_id: 'worker', message: 'sync work', mode: 'sync',
    },
    _meta: { progressToken: 'progress-1' },
  });
  assert.equal(sync.result.structuredContent.result, 'worker final');
  assert.deepEqual(plain.notifications[0], {
    jsonrpc: '2.0',
    method: 'notifications/progress',
    params: { progressToken: 'progress-1', progress: 1, message: 'worker thought' },
  });
  assert.deepEqual(plain.notifications[1], {
    jsonrpc: '2.0',
    method: 'notifications/progress',
    params: { progressToken: 'progress-1', progress: 2, message: 'worker delta' },
  });

  const legacy = await plain.call('tools/call', { name: 'request_user_input', arguments: { question: 'legacy' } });
  assert.equal(legacy.result.isError, false, 'unlisted legacy alias stays callable');
  assert.equal(requests.at(-1).url, '/api/internal/router-tools/request_user_input');

  const dispatched = clientFor(port, 'op-origin');
  t.after(() => dispatched.stop());
  const dispatchedList = await dispatched.call('tools/list');
  assert.deepEqual(dispatchedList.result.tools.map(tool => tool.name), [
    'get_task_context',
    'wait_for_user_answer', 'request_secret_input', 'list_secrets',
    'run_with_secrets', 'http_request_with_secret',
    'wait_for_external_result', 'get_external_wait', 'cancel_external_wait', 'detached_result',
    'list_machines', 'route_task', 'dispatch_cancel', 'dispatch_status', 'dispatch_master',
    'dispatch_slave',
  ]);
});

test('image bridge tool is advertised only when the host marks this process eligible', async t => {
  const server = http.createServer((req, res) => {
    req.resume();
    req.on('end', () => { res.setHeader('content-type', 'application/json'); res.end(JSON.stringify({ ok: true, result: { ok: true } })); });
  });
  const port = await listen(server);
  t.after(() => close(server));
  const eligible = clientFor(port, '', true);
  t.after(() => eligible.stop());
  const listed = await eligible.call('tools/list');
  const tool = listed.result.tools.find(entry => entry.name === 'generate_image');
  assert.ok(tool);
  assert.deepEqual(tool.inputSchema.required, ['prompt']);
  assert.equal(tool.inputSchema.properties.reference_image_paths.maxItems, 4);
  const called = await eligible.call('tools/call', { name: 'generate_image', arguments: { prompt: 'a blue circle' } });
  assert.equal(called.result.isError, false);
});

test('an incomplete sync stream returns an explicit dispatch_status recovery contract', async t => {
  const server = http.createServer((req, res) => {
    req.resume();
    req.on('end', () => {
      res.setHeader('content-type', 'application/x-ndjson');
      res.end(`${JSON.stringify({
        type: 'progress', progress: { kind: 'text', message: 'admitted then disconnected' },
      })}\n`);
    });
  });
  const port = await listen(server);
  t.after(() => close(server));
  const client = clientFor(port);
  t.after(() => client.stop());
  const response = await client.call('tools/call', {
    name: 'dispatch_master',
    arguments: { target_session_id: 'worker', message: 'long task', mode: 'sync' },
  });
  assert.equal(response.result.isError, true);
  assert.equal(response.result.structuredContent.code, 'router_call_interrupted');
  assert.equal(response.result.structuredContent.recovery_tool, 'dispatch_status');
  assert.match(response.result.structuredContent.message, /does not cancel/);
});

test('host prompt prefers scoped durable wait tools and keeps raw polling privileged', () => {
  const source = require('../src/native/binding').getHostPrompts().createHostPrompts({}).multiccImgHint;
  assert.match(source, /登记后可结束回合/);
  assert.match(source, /wait_for_external_result/);
  assert.match(source, /detached_result/);
  assert.match(source, /get_external_wait/);
  assert.match(source, /cancel_external_wait/);
  assert.match(source, /仅在宿主必须运行命令或请求 URL 时/);
  assert.match(source, /DELETE `\/api\/wait\/:wid` 撤回未领取的自定义提醒/);
  assert.doesNotMatch(source, /-d '\{\"mode\":\"callback\"\}'/);
});

test('permanent admission failures retain retryable:false through JSON and streamed MCP responses', async t => {
  let stream = false;
  const server = http.createServer((req, res) => {
    req.resume();
    req.on('end', () => {
      const error = { code: 'task_identity_mismatch', retryable: false };
      if (stream) {
        res.setHeader('content-type', 'application/x-ndjson');
        res.end(JSON.stringify({ type: 'error', ...error }) + '\n');
      } else {
        res.writeHead(409, { 'content-type': 'application/json' });
        res.end(JSON.stringify(error));
      }
    });
  });
  const client = clientFor(await listen(server));
  t.after(async () => { await client.stop(); await close(server); });
  for (const mode of ['async', 'sync']) {
    stream = mode === 'sync';
    const response = await client.call('tools/call', {
      name: 'dispatch_master', arguments: { target_session_id: 'worker', message: 'work', mode },
    });
    assert.equal(response.result.isError, true);
    assert.equal(response.result.structuredContent.code, 'task_identity_mismatch');
    assert.equal(response.result.structuredContent.retryable, false);
  }
});

for (const [implementation, load] of [
  ['frozen', () => require('./helpers/frozen-batch34/detached-client')],
  ['native', () => require('../src/native/binding').detachedClient],
]) test(implementation + ': session caller acknowledges only a handled detached result and retries a lost ACK', async t => {
  const { startDetached, detachedJob } = load();
  assert.throws(() => detachedJob(''), /operationId is required/);
  assert.throws(() => detachedJob(42), /operationId is required/);
  const standalone = detachedJob('manual');
  assert.throws(() => standalone.consume(null), TypeError);
  assert.throws(() => standalone.acknowledge(''), /result_version is required/);
  const testEnv = {
    MULTICC_BASE_URL: 'http://127.0.0.1:12345',
    MULTICC_SESSION_ID: 'owner',
    MULTICC_ROUTER_CAPABILITY: 'test-owner-capability',
  };
  for (const [key, value] of Object.entries(testEnv)) {
    const previous = process.env[key];
    process.env[key] = value;
    t.after(() => {
      if (previous === undefined) delete process.env[key];
      else process.env[key] = previous;
    });
  }
  let complete = false;
  let reads = 0;
  let confirmations = 0;
  const version = 'a'.repeat(64);
  t.mock.method(globalThis, 'fetch', async (url, options) => {
    const body = JSON.parse(options.body);
    if (new URL(url).pathname === '/api/sessions/owner/run-detached') {
      assert.deepEqual(body, { command: 'verify', idempotencyKey: 'verify-once' });
      return Response.json({ ok: true, operationId: 'op-test', taskId: 'd-test' });
    }
    assert.equal(new URL(url).pathname, '/api/internal/router-tools/detached_result');
    assert.equal(options.headers['x-multicc-router-capability'], 'test-owner-capability');
    const args = body.arguments;
    assert.equal(args.operation_id, 'op-test');
    if (Object.hasOwn(args, 'acknowledge_version')) {
      assert.equal(args.acknowledge_version, version);
      confirmations++;
      if (confirmations === 1) throw new Error('response lost');
      return Response.json({ ok: true, result: { ok: true, notification: 'withdrawn' } });
    }
    reads++;
    return Response.json({ ok: true, result: complete
      ? { status: 'failed', result_version: version, result: { exitCode: 1 } }
      : { status: 'running' } });
  });

  const job = await startDetached({ command: 'verify', idempotencyKey: 'verify-once' });
  assert.equal(await job.consume(() => assert.fail('still running')), null);
  complete = true;
  assert.equal((await job.read()).result_version, version);
  await assert.rejects(job.consume(() => { throw new Error('handler failed'); }), /handler failed/);
  assert.equal(confirmations, 0);
  let handled = 0;
  const handler = async (result, receipt) => {
    handled++;
    assert.equal(result.exitCode, 1);
    assert.deepEqual(receipt, { operationId: 'op-test', resultVersion: version, status: 'failed' });
  };
  const attempt = job.consume(handler);
  assert.equal(attempt, job.consume(handler));
  await assert.rejects(attempt, /response lost/);
  assert.equal((await job.consume(handler)).notification, 'withdrawn');
  assert.equal(handled, 1);
  assert.equal(reads, 4);
  assert.equal(confirmations, 2);
});

test('detached client is Rust-owned with a packaged CommonJS process entry', () => {
  const fs = require('node:fs');
  const path = require('node:path');
  const root = path.resolve(__dirname, '..');
  assert.equal(fs.existsSync(path.join(root, 'src/cli-adapters/detached-client.js')), false);
  const frozenSource = fs.readFileSync(path.join(root, 'tests/helpers/frozen-batch34/detached-client.js'), 'utf8')
    .replace('./router-transport', '../../scripts/multicc-router-mcp');
  assert.equal(require('node:crypto').createHash('sha256').update(frozenSource).digest('hex'),
    '72a6935099ad72d7454a2f3900f7c955e1737d2d2e7b57f72c45a0632208597e');
  const native = fs.readFileSync(path.join(root, 'native/addon/src/detached_client.rs'), 'utf8');
  for (const name of ['handledVersion', 'inFlight', 'acknowledge', 'detached_client_api']) {
    assert.ok(native.includes(name), name);
  }
  assert.equal(require('../src/native/detached-client-entry'), require('../src/native/binding').detachedClient);
});

test('detached start failure and transport contracts match the frozen caller', async t => {
  const previous = { base: process.env.MULTICC_BASE_URL, session: process.env.MULTICC_SESSION_ID };
  t.after(() => {
    for (const [key, value] of [['MULTICC_BASE_URL', previous.base], ['MULTICC_SESSION_ID', previous.session]]) {
      if (value === undefined) delete process.env[key]; else process.env[key] = value;
    }
  });
  const frozen = require('./helpers/frozen-batch34/detached-client');
  const current = require('../src/native/binding').detachedClient;
  let reply, requests;
  t.mock.method(globalThis, 'fetch', async (url, options) => {
    requests.push({ url: String(url), options });
    if (reply instanceof Error) throw reply;
    return reply;
  });
  async function transcript(api) {
    const results = [];
    requests = [];
    delete process.env.MULTICC_BASE_URL;
    const missing = api.startDetached({});
    assert.ok(missing instanceof Promise);
    await assert.rejects(missing, /MultiCC session environment is unavailable/);
    process.env.MULTICC_BASE_URL = 'https://example.invalid/prefix';
    process.env.MULTICC_SESSION_ID = 'a/b ?中';
    for (const [ok, body] of [
      [false, { error: 'denied' }], [false, {}], [true, { ok: false }],
      [true, { ok: true, operationId: '' }],
    ]) {
      reply = { ok, status: 409, json: async () => body };
      try { await api.startDetached({ command: 'x' }); assert.fail('must reject'); }
      catch (error) { results.push([error.name, error.message]); }
    }
    const transport = new Error('transport');
    reply = transport;
    await assert.rejects(api.startDetached({}), error => error === transport);
    const decoding = new Error('invalid json');
    reply = { json: async () => { throw decoding; } };
    await assert.rejects(api.startDetached({}), error => error === decoding);
    const cyclic = {}; cyclic.self = cyclic;
    await assert.rejects(api.startDetached(cyclic), TypeError);
    return { results, requests };
  }
  assert.deepEqual(await transcript(current), await transcript(frozen));
});

test('stdio MCP completes initialize handshake under Codex sanitized env_vars allowlist', { timeout: 10000 }, async t => {
  const { codexAdapter } = require('../src/native/binding');
  const routerArgs = codexAdapter.routerMcpConfigArgs(process.execPath, require.resolve('../src/native/detached-client-entry'));
  const envVarsArg = routerArgs.find(arg => arg.startsWith('mcp_servers.multicc_router.env_vars='));
  assert.ok(envVarsArg, 'expected mcp_servers.multicc_router.env_vars');
  const allowlist = JSON.parse(envVarsArg.slice('mcp_servers.multicc_router.env_vars='.length));
  const fullEnv = {
    ...process.env,
    MULTICC_BASE_URL: 'http://127.0.0.1:1',
    MULTICC_SESSION_ID: 'sess-codex-env',
    MULTICC_TURN_ID: 'turn-codex-env',
    MULTICC_ROUTER_CAPABILITY: 'cap-codex-env',
  };
  const sanitizedEnv = { PATH: process.env.PATH, HOME: process.env.HOME };
  for (const key of allowlist) {
    if (fullEnv[key] !== undefined) sanitizedEnv[key] = fullEnv[key];
  }
  const child = spawn(process.execPath, [require.resolve('../src/native/detached-client-entry')], {
    env: sanitizedEnv,
    stdio: ['pipe', 'pipe', 'pipe'],
  });
  let stderr = '';
  child.stderr.on('data', chunk => { stderr += chunk; });
  t.after(() => {
    if (child.exitCode === null && child.signalCode === null) child.kill('SIGTERM');
  });
  const reply = await new Promise((resolve, reject) => {
    const lines = readline.createInterface({ input: child.stdout, crlfDelay: Infinity });
    child.once('exit', (code, signal) => reject(new Error(`MCP exited before initialize (${signal || code}): ${stderr}`)));
    lines.once('line', line => resolve(JSON.parse(line)));
    child.stdin.write(`${JSON.stringify({
      jsonrpc: '2.0',
      id: 1,
      method: 'initialize',
      params: { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: 'codex-test', version: '1.0' } },
    })}\n`);
  });
  assert.equal(reply.id, 1);
  assert.ok(reply.result?.serverInfo?.name, 'expected MCP initialize serverInfo');
  child.stdin.end();
});

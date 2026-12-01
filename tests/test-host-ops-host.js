'use strict';

// 宿主端口（host port）：POST /api/__host/host-ops。
//
// 宿主与系统操作 40 条公开路由已由 Rust 前门独占
// （native/gateway/src/app/host_ops_routes.rs，规则在
// native/core/src/host_ops_routes.rs，集成测试在
// native/gateway/tests/host_ops_routes.rs，差分在
// docs/rust-migration/differential/host-ops-routes.js）。路径匹配、参数解码、
// Express 自动 OPTIONS 并集、会话准入守卫都在 Rust。本文件只断言宿主端口自己：
// op 表与 40 条一一对应、十个退休模块真的注册在捕获应用上、回环闸门、未知 op、
// 错误信封，以及“本机判定是前门给的事实”（不是宿主端口自己的回环连接）。
//
// 完全 hermetic：不起端口、不碰 data 根、不执行任何重启 / 更新 / 系统调用 ——
// 重启与更新路由用只记录调用的替身，处理器只被调用一次。

const test = require('node:test');
const assert = require('node:assert/strict');

const { createHostOpsHost, HOST_PATH, OPS } = require('../src/native/binding').hostOpsHost;

function fakeExpress() {
  const express = () => ({});
  express.json = () => () => {};
  return express;
}

function recordingRoute(routes) {
  return {
    mountRoutes(app) {
      for (const [method, route] of routes) app[method](route, (req, res) => {
        calls.push([`${method.toUpperCase()} ${route}`, req.body]);
        res.json({ ok: true });
      });
    },
  };
}
const calls = [];

function build(overrides = {}, factory = createHostOpsHost) {
  const writes = [];
  const host = factory({
    express: fakeExpress(),
    serverRestart: recordingRoute([['post', '/api/restart'], ['post', '/api/desktop-shutdown']]),
    update: recordingRoute([['get', '/api/update/status'], ['post', '/api/update']]),
    hostWrite: {
      readEnvFile: () => ({}),
      writeEnvFile: updates => writes.push(updates),
      push: { applyEnvUpdates() {}, cfg: {} },
      tunnel: { getStatus() {}, applyConfig() {}, restartNow() {}, setFunnel() {}, funnelStatus() {} },
      getAccessToken: () => 'secret-token-canary',
      setAccessToken() {},
      getAllowRemote: () => false,
      // 真实 isLocalRequest 在宿主端口里永远误判；这里故意给一个永远拒绝的，
      // 证明处理器改读前门给的 `local` 事实。
      isLocalRequest: () => false,
      macosPower: { isAvailable: () => false, setLidSleepPrevention() {} }, batteryGuard: {},
      taskAttributionMode: { get: () => 'suggest', set() {} },
      log() {}, reportFailure() {},
    },
    skillSync: { getStatus: () => ({ ok: true }), runNow: () => ({ ok: true }) },
    envDoctor: { start() {}, get() {}, cancel() {} },
    doctor: { start() {}, list() {}, get() {}, cancel() {} },
    ...overrides,
  });
  return { host, writes };
}

function mount(host, isLocal = () => true) {
  let handler = null;
  host.mountRoute({ post: (route, fn) => { assert.equal(route, HOST_PATH); handler = fn; } }, { isLocal });
  return handler;
}

async function call(handler, body, req = {}) {
  let status = 200;
  let payload;
  await new Promise((resolve) => {
    const res = {
      status(code) { status = code; return res; },
      json(value) { payload = value; resolve(); return res; },
    };
    handler({ body, ...req }, res);
  });
  return { status, payload };
}

test('the 33 captured HTTP handlers and seven native doctor service calls cover the retired routes', () => {
  assert.equal(Object.keys(OPS).length, 33);
  const { host } = build();
  assert.equal(new Set(Object.values(OPS).map(spec => `${spec.method} ${spec.path}`)).size, 33);
  for (const [op, spec] of Object.entries(OPS)) {
    assert.equal(typeof host.handlers.get(`${spec.method} ${spec.path}`), 'function', `${op} has no handler`);
  }
  assert.equal(typeof host.mountRoute, 'function');
});

test('the seven doctor operations each forward one argument to the selected service', async () => {
  const seen = [];
  const service = name => Object.fromEntries(['start', 'list', 'get', 'cancel'].map(method => [
    method, input => { seen.push([name, method, input]); return name; },
  ]));
  const handler = mount(build({ doctor: service('session'), envDoctor: service('env') }).host);
  for (const [op, name, method, input] of [
    ['env-doctor-start', 'env', 'start', { error: 'diagnose' }],
    ['env-doctor-run', 'env', 'get', 'e1'],
    ['env-doctor-cancel', 'env', 'cancel', 'e1'],
    ['session-doctor-start', 'session', 'start', { sessionId: 's1', autofix: false }],
    ['session-doctor-list', 'session', 'list', 's1'],
    ['doctor-run', 'session', 'get', 'd1'],
    ['doctor-cancel', 'session', 'cancel', 'd1'],
  ]) {
    const { payload } = await call(handler, { op, input });
    assert.deepEqual(seen.splice(0), [[name, method, input]]);
    assert.deepEqual(payload, { ok: true, value: { result: name } });
  }
});

test('non-loopback callers get the same 404 as an unknown path', async () => {
  const { host } = build();
  const handler = mount(host, () => false);
  const result = await call(handler, { op: 'restart' });
  assert.equal(result.status, 404);
  assert.deepEqual(result.payload, { error: 'not found' });
});

test('an unknown op is a 400 and never reaches a handler', async () => {
  const { host } = build();
  const handler = mount(host);
  const result = await call(handler, { op: 'format-disk' });
  assert.equal(result.status, 400);
  assert.deepEqual(result.payload, { error: 'unknown host operation' });
  assert.equal((await call(handler, null)).status, 400);
});

test('restart and update run the injected launcher exactly once and nothing else', async () => {
  calls.length = 0;
  const { host } = build();
  const handler = mount(host);
  const restart = await call(handler, { op: 'restart', body: {}, local: true });
  assert.equal(restart.status, 200);
  assert.equal(restart.payload.ok, true);
  assert.deepEqual(calls.map(c => c[0]), ['POST /api/restart']);
  await call(handler, { op: 'update', body: {}, local: true });
  assert.deepEqual(calls.map(c => c[0]), ['POST /api/restart', 'POST /api/update']);
});

test('host-write trusts the front door local fact, not the host port socket', async () => {
  const { host, writes } = build();
  const handler = mount(host);
  // 任务归属路由原样保留退休时的缺陷：它调 requireLocal(deps, req) 少传了 res，
  // 远端请求在写 403 时抛 TypeError -> 500（safeErrorHandler 信封）。差分逐字节
  // 对齐这一点；这里只证明远端从不写 .env。
  const origError = console.error;
  console.error = () => {};
  let remote;
  try { remote = await call(handler, { op: 'settings-task-attribution', body: { mode: 'auto' }, local: false }); } finally { console.error = origError; }
  assert.equal(remote.payload.value.threw, true);
  assert.equal(remote.payload.value.status, 500);
  assert.equal(writes.length, 0);
  const denied = await call(handler, { op: 'settings-access-token', body: { token: 'x-new-token' }, local: false });
  assert.equal(denied.payload.value.status, 403);
  assert.equal(writes.length, 0);
  const local = await call(handler, { op: 'settings-task-attribution', body: { mode: 'auto' }, local: true });
  assert.equal(local.payload.value.status, 200);
  assert.equal(local.payload.value.body.ok, true);
  assert.equal(writes.length, 1);
});

test('a handler that throws becomes a sanitized envelope, never its message', async () => {
  const { host } = build({
    skillSync: { getStatus() { throw new Error('/Users/someone/secret-path boom'); }, runNow: () => ({}) },
  });
  const handler = mount(host);
  const origError = console.error;
  console.error = () => {};
  let result;
  try { result = await call(handler, { op: 'skill-sync-status', local: true }); } finally { console.error = origError; }
  const value = result.payload.value;
  assert.equal(value.threw, true);
  assert.equal(value.status, 500);
  assert.ok(!JSON.stringify(value).includes('secret-path'));
});

// Frozen oracle contains the retired implementation, never imports this API.
const frozenHost = require('./helpers/legacy-host-ops-host');
const nativeHost = require('../src/native/binding').hostOpsHost;

test('native capture API agrees with frozen response and rejection boundaries', async () => {
  const marker = new Error('same rejection identity');
  const scenarios = [
    (_q, r) => r.json(),
    (_q, r) => r.end(),
    (_q, r) => r.end(null),
    (_q, r) => r.status(201).set('X-A', 1).setHeader('X-A', 2).type('html').send('ok'),
    (_q, r) => r.type('text/plain').send('\ud800'),
    (_q, r, next) => { r.json({ first: true }); next(marker); r.status(202).json({ second: true }); },
    (_q, _r, next) => next(),
    (_q, _r, next) => next(marker),
    () => { throw marker; },
    async () => { throw marker; },
    (_q, r) => r.send(Buffer.from('binary')),
    async (_q, r) => { await Promise.resolve(); r.json({ async: true }); throw marker; },
  ];
  const outcome = async (api, handler) => {
    try { return { value: await api.runHandler(handler, {}) }; }
    catch (error) { return { error: error.message, same: error === marker }; }
  };
  for (const handler of scenarios) {
    assert.deepEqual(await outcome(nativeHost, handler), await outcome(frozenHost, handler));
  }
  assert.deepEqual(nativeHost.OPS, frozenHost.OPS);
  for (const error of [
    undefined, null, false, 0, '', 'failure', {},
    { status: 400, safe: true, message: 'safe', code: 'CUSTOM' },
    { status: 499, safe: true, message: '' },
    { status: 500, safe: true, message: 'private' },
    { status: 599, code: { nested: true } },
    { status: '401', safe: true, message: 'private' },
    { status: 399 }, { status: 600 }, { status: 401.5 },
  ]) assert.deepEqual(nativeHost.thrownEnvelope(error), frozenHost.thrownEnvelope(error));
});

test('native capture keeps variadic registration, overwrites and ignored middleware', () => {
  const handler = () => {};
  for (const api of [frozenHost, nativeHost]) {
    const handlers = new Map();
    const app = api.createCaptureApp(handlers);
    for (const method of ['get', 'put', 'post', 'patch', 'delete']) {
      assert.equal(app[method]('/route', () => {}, () => {}, handler), undefined);
      assert.equal(handlers.get(method.toUpperCase() + ' /route'), handler);
      app[method]('/route');
      assert.equal(handlers.get(method.toUpperCase() + ' /route'), undefined);
    }
    app.use('/ignored', handler);
    assert.equal(handlers.size, 5);
  }
});

test('native host dispatch preserves request identity, UTF-16 JSON and failure envelopes', async () => {
  const results = [];
  const originalError = console.error;
  console.error = () => {};
  try {
    for (const api of [frozenHost, nativeHost]) {
      const { host } = build({}, api.createHostOpsHost);
      const handler = mount(host);
      const seen = [];
      host.handlers.set('POST /api/tunnel/restart/:provider', (req, res) => {
        seen.push({
          method: req.method, path: req.path, originalUrl: req.originalUrl,
          params: req.params, query: req.query, body: req.body, headers: req.headers,
          local: req.local, socket: req.socket, id: req.id, protocol: req.protocol,
          header: req.get('X-A'),
        });
        res.end();
      });
      const request = {
        op: 'tunnel-restart', provider: 'a/b', local: 'true', requestId: 'r1',
        originalUrl: '/encoded', query: ['q'], headers: { 'x-a': 'header' }, body: null,
      };
      const output = [await call(handler, request)];
      host.handlers.set('GET /api/update/status', (_q, r) => r.json({ log: '\ud800' }));
      output.push(await call(handler, { op: 'update-status' }));
      host.handlers.set('POST /api/restart', async () => {
        throw Object.assign(new Error('allowed'), { status: 422, safe: true, code: 'TEST' });
      });
      output.push(await call(handler, { op: 'restart' }));
      host.handlers.delete('POST /api/update');
      for (const body of [{ op: 'update' }, { op: '__proto__' }, [], null]) output.push(await call(handler, body));
      results.push({ seen, output });
    }
  } finally { console.error = originalError; }
  assert.deepEqual(results[1], results[0]);
  assert.equal(results[1].output[1].payload.value.body, '{"log":"\\ud800"}');
});

test('retired host source is absent and the frozen oracle cannot delegate to its replacement', () => {
  const fs = require('node:fs');
  const path = require('node:path');
  assert.equal(fs.existsSync(path.join(__dirname, '../src/routes/host-ops-host.js')), false);
  const frozen = fs.readFileSync(path.join(__dirname, 'helpers/legacy-host-ops-host/index.js'), 'utf8');
  assert.doesNotMatch(frozen, /\.hostOpsHost|hostOpsHostApi/);
});

test('native construction and mount failures retain synchronous TypeErrors', () => {
  const valid = {
    express: fakeExpress(), serverRestart: { mountRoutes() {} }, update: { mountRoutes() {} },
    hostWrite: {}, skillSync: { getStatus() {}, runNow() {} }, envDoctor: {}, doctor: {},
  };
  const failure = (api, deps) => {
    try { api.createHostOpsHost(deps); return null; }
    catch (error) { return [error.constructor.name, error.message]; }
  };
  for (const [key, value] of [
    ['express', null], ['serverRestart', {}], ['update', null],
    ['hostWrite', null], ['skillSync', false], ['envDoctor', null], ['doctor', false],
  ]) {
    assert.deepEqual(failure(nativeHost, { ...valid, [key]: value }),
      failure(frozenHost, { ...valid, [key]: value }));
  }
  for (const factory of [frozenHost.createHostOpsHost, nativeHost.createHostOpsHost]) {
    assert.throws(() => build({}, factory).host.mountRoute(null),
      { name: 'TypeError', message: '[host-ops-host] Express app is required' });
  }
});

test('native doctor rejection keeps the sanitized envelope and original input reference', async () => {
  const input = { id: 'same-object' };
  const originalError = console.error;
  console.error = () => {};
  try {
    const replies = [];
    for (const factory of [frozenHost.createHostOpsHost, nativeHost.createHostOpsHost]) {
      let received;
      const { host } = build({
        doctor: { async start(value) {
          received = value;
          throw Object.assign(new Error('safe failure'), { status: 409, safe: true });
        } },
      }, factory);
      replies.push(await call(mount(host), { op: 'session-doctor-start', input }));
      assert.equal(received, input);
    }
    assert.deepEqual(replies[1], replies[0]);
    assert.equal(replies[1].payload.value.status, 409);
  } finally { console.error = originalError; }
});

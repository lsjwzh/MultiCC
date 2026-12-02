'use strict';

const assert = require('assert');
const { EventEmitter } = require('events');
const fs = require('fs');
const os = require('os');
const path = require('path');
const test = require('node:test');

const {
  createAuthSecurity,
  normalizeRedirect,
  timingSafeEqualText,
} = require('../src/native/binding').authSecurity;
const { resolveNetworkPolicy, selectListenPort } = require('../src/native/binding').getNetworkPolicy();
const {
  createExactSecretStreamRedactor, createLogger, createMetrics, redact, redactProviderRouteCapability,
} = require('../src/native/binding').observability;
const { atomicWriteJson, secureRuntimeData } = require('../src/native/binding').runtimeSecurity;
const { createPaths } = require('../src/native/binding').appPaths;
const { installWsBackpressure } = require('./helpers/legacy-ws-backpressure');
const { requestIdMiddleware, cleanIncomingId, makeRequestId } = require('../src/native/binding').httpErrors;

test('authenticated installs auto-bind to IPv4 LAN while explicit policy stays fail-closed', () => {
  assert.deepStrictEqual(resolveNetworkPolicy({}), {
    host: '127.0.0.1', port: 3000, development: false, allowRemote: false, accessToken: '', lanOnly: false,
  });
  assert.deepStrictEqual(resolveNetworkPolicy({ ACCESS_TOKEN: 'short' }), {
    host: '127.0.0.1', port: 3000, development: false, allowRemote: false, accessToken: 'short', lanOnly: false,
  });
  assert.deepStrictEqual(resolveNetworkPolicy({ ACCESS_TOKEN: 'installed-secret' }), {
    host: '0.0.0.0', port: 3000, development: false, allowRemote: true, accessToken: 'installed-secret', lanOnly: true,
  });
  assert.deepStrictEqual(resolveNetworkPolicy({ ACCESS_TOKEN: 'installed-secret', MULTICC_ALLOW_REMOTE: '0' }), {
    host: '127.0.0.1', port: 3000, development: false, allowRemote: false, accessToken: 'installed-secret', lanOnly: false,
  });
  assert.deepStrictEqual(resolveNetworkPolicy({ ACCESS_TOKEN: 'installed-secret', HOST: '127.0.0.1' }), {
    host: '127.0.0.1', port: 3000, development: false, allowRemote: false, accessToken: 'installed-secret', lanOnly: false,
  });
  assert.throws(() => resolveNetworkPolicy({ HOST: '0.0.0.0' }), /MULTICC_ALLOW_REMOTE/);
  assert.deepStrictEqual(resolveNetworkPolicy({ HOST: '0.0.0.0', MULTICC_ALLOW_REMOTE: '1' }), {
    host: '0.0.0.0', port: 3000, development: false, allowRemote: true, accessToken: '', lanOnly: false,
  });
  assert.deepStrictEqual(resolveNetworkPolicy({
    HOST: '0.0.0.0', PORT: '4312', MULTICC_ALLOW_REMOTE: 'true', ACCESS_TOKEN: 'secret',
  }), {
    host: '0.0.0.0', port: 4312, development: false, allowRemote: true, accessToken: 'secret', lanOnly: false,
  });
  assert.equal(resolveNetworkPolicy({ HOST: '::1', NODE_ENV: 'development' }).development, true);
});

test('production keeps the requested port while development may select a fallback', async () => {
  let calls = 0;
  const finder = async (port, host) => { calls++; assert.equal(host, '127.0.0.1'); return port + 1; };
  assert.equal(await selectListenPort({ port: 3000, host: '127.0.0.1', development: false }, finder), 3000);
  assert.equal(calls, 0);
  assert.equal(await selectListenPort({ port: 3000, host: '127.0.0.1', development: true }, finder), 3001);
  assert.equal(calls, 1);
});

const frozenNetworkPolicy = require('./helpers/frozen-file-batch22/network-policy');
const networkPolicyApi = () => require('../src/native/binding').getNetworkPolicy();
function networkOutcome(api, name, make) {
  const events = [];
  const sentinel = new RangeError('network sentinel');
  try { return { value: api[name](...make(events, sentinel)), events }; }
  catch (error) { return { error: error.name, message: error.message, identity: error === sentinel, events }; }
}

test('network policy frozen boundary preserves coercion and JSON getter failures', () => {
  const current = networkPolicyApi();
  assert.deepStrictEqual(Object.keys(current), Object.keys(frozenNetworkPolicy));
  for (const key of Object.keys(current)) {
    assert.equal(current[key].name, frozenNetworkPolicy[key].name);
    assert.equal(current[key].length, frozenNetworkPolicy[key].length);
  }
  for (const name of ['envEnabled', 'isLoopbackHost']) {
    for (const value of [undefined, null, false, true, 0, -0, NaN, Infinity, 1n, Symbol('x'), '', 'TRUE', '::1', '\ud800', [], {}]) {
      const make = () => [value];
      assert.deepStrictEqual(networkOutcome(current, name, make), networkOutcome(frozenNetworkPolicy, name, make));
    }
    for (const make of [
      events => [{ toString() { events.push('toString'); return 'localhost'; } }],
      (events, sentinel) => [{ [Symbol.toPrimitive](hint) { events.push(hint); throw sentinel; } }],
    ]) assert.deepStrictEqual(networkOutcome(current, name, make), networkOutcome(frozenNetworkPolicy, name, make));
  }
  for (const make of [
    () => [{}], () => [null], () => [[]], () => [1n], () => [() => {}],
    () => [{ PORT: '4312', NODE_ENV: 'development', HOST: '::1' }],
    events => [{ get PORT() { events.push('port'); return '5001'; }, get HOST() { events.push('host'); return '127.0.0.1'; } }],
    events => [{ toJSON(key) { events.push(['toJSON', key]); return { HOST: 'localhost' }; } }],
    (events, sentinel) => [{ get PORT() { events.push('port'); throw sentinel; } }],
    () => { const value = {}; value.self = value; return [value]; },
  ]) assert.deepStrictEqual(networkOutcome(current, 'resolveNetworkPolicy', make), networkOutcome(frozenNetworkPolicy, 'resolveNetworkPolicy', make));
  const previous = process.env;
  try {
    process.env = { ...previous, HOST: 'localhost', PORT: '4399', NODE_ENV: 'development', ACCESS_TOKEN: '', MULTICC_ALLOW_REMOTE: '' };
    assert.deepStrictEqual(current.resolveNetworkPolicy(), frozenNetworkPolicy.resolveNetworkPolicy());
  } finally { process.env = previous; }
});

test('network port selection keeps sync reads, async rejection and thenable identity', async () => {
  async function capture(api, mode) {
    const events = [];
    const sentinel = new RangeError('finder sentinel');
    const result = { answer: 'same identity' };
    const policy = new Proxy({ port: 4321, host: 'localhost', development: mode !== 'production' }, {
      get(target, key) { events.push(String(key)); if (mode === 'getter' && key === 'development') throw sentinel; return target[key]; },
    });
    const finder = mode === 'noncallable' ? null : function (port, host) {
      events.push(['find', port, host, this === undefined]);
      if (mode === 'throw') throw sentinel;
      return mode === 'thenable' ? { get then() { events.push('then'); return resolve => { events.push('resolve'); resolve(result); }; } } : result;
    };
    const promise = api.selectListenPort(mode === 'null' ? null : policy, finder);
    assert.ok(promise instanceof Promise);
    events.push('returned');
    try { const value = await promise; return { value, identity: value === result, events }; }
    catch (error) { return { error: error.name, message: error.message, identity: error === sentinel, events }; }
  }
  for (const mode of ['production', 'development', 'getter', 'throw', 'thenable', 'noncallable', 'null']) {
    assert.deepStrictEqual(await capture(networkPolicyApi(), mode), await capture(frozenNetworkPolicy, mode), mode);
  }
});

test('port finder reads options now and invokes the live native port in a microtask', async () => {
  const native = require('../src/native/binding').getNative();
  const original = native.networkPolicyFindAvailablePort;
  async function capture(api) {
    const events = [];
    const start = {}, host = {}, tries = {};
    native.networkPolicyFindAvailablePort = () => { throw new Error('stale port'); };
    const promise = api.findAvailablePort(start, host, { get maxTries() { events.push('maxTries'); return tries; } });
    events.push('returned');
    native.networkPolicyFindAvailablePort = function (a, b, c) {
      events.push(['probe', a === start, b === host, c === tries, this === native]); return 48123;
    };
    const value = await promise;
    return { value, events };
  }
  try {
    assert.deepStrictEqual(await capture(networkPolicyApi()), await capture(frozenNetworkPolicy));
    for (const api of [networkPolicyApi(), frozenNetworkPolicy]) {
      assert.throws(() => api.findAvailablePort(1, 'localhost', null), TypeError);
      const sentinel = new RangeError('option sentinel');
      assert.throws(() => api.findAvailablePort(1, 'localhost', { get maxTries() { throw sentinel; } }), error => error === sentinel);
      native.networkPolicyFindAvailablePort = (_start, _host, tries) => tries;
      assert.equal(await api.findAvailablePort(1, 'localhost'), 100);
      assert.equal(await api.findAvailablePort(1, 'localhost', { maxTries: null }), null);
      native.networkPolicyFindAvailablePort = () => { throw sentinel; };
      await assert.rejects(api.selectListenPort({ development: true, port: 1, host: 'localhost' }), error => error === sentinel);
    }
  } finally { native.networkPolicyFindAvailablePort = original; }
});

test('real port binding failure remains a rejection and an ephemeral probe releases its socket', async () => {
  const net = require('node:net');
  const server = net.createServer();
  await new Promise((resolve, reject) => { server.once('error', reject); server.listen(0, '127.0.0.1', resolve); });
  try {
    for (const api of [networkPolicyApi(), frozenNetworkPolicy]) {
      const port = server.address().port;
      const pending = api.findAvailablePort(port, '127.0.0.1', { maxTries: 1 });
      assert.ok(pending instanceof Promise);
      await assert.rejects(pending, { message: `No available port from ${port} on 127.0.0.1` });
      assert.equal(await api.findAvailablePort(0, '127.0.0.1', { maxTries: 1 }), 0);
      await assert.rejects(api.findAvailablePort(Symbol('port'), '127.0.0.1'), /f64/);
    }
  } finally { await new Promise(resolve => server.close(resolve)); }
});

test('auth cookie is timing-safe, versioned, and expires server-side', () => {
  let clock = 1_700_000_000_000;
  let nonce = 0;
  const auth = createAuthSecurity({
    getSecret: () => 'correct horse battery staple',
    now: () => clock,
    randomBytes: size => Buffer.alloc(size, ++nonce),
    cookieTtlMs: 10_000,
  });
  const cookie = auth.createCookie();
  assert.equal(auth.verifyCookie(cookie), true);
  assert.equal(auth.verifyCookie(cookie.slice(0, -1) + (cookie.endsWith('A') ? 'B' : 'A')), false);
  clock += 10_001;
  assert.equal(auth.verifyCookie(cookie), false);
  assert.equal(timingSafeEqualText('same', 'same'), true);
  assert.equal(timingSafeEqualText('short', 'longer'), false);
});

test('redirect accepts only same-site relative paths', () => {
  assert.equal(normalizeRedirect('/manage?focus=aux#x'), '/manage?focus=aux#x');
  for (const unsafe of ['https://evil.test/', '//evil.test/', '/\\evil.test/', 'javascript:alert(1)', '\n/evil']) {
    assert.equal(normalizeRedirect(unsafe), '/');
  }
});

test('WebSocket tickets are short-lived, path-bound, and single-use', () => {
  let clock = 10_000;
  let nonce = 0;
  const auth = createAuthSecurity({
    getSecret: () => 'secret',
    now: () => clock,
    randomBytes: size => Buffer.alloc(size, ++nonce),
    ticketTtlMs: 1_000,
  });
  const first = auth.issueWsTicket('/ws/chat', { correlationId: 'corr-1' });
  assert.deepStrictEqual(auth.consumeWsTicket(first.ticket, '/ws/chat'), {
    correlationId: 'corr-1', path: '/ws/chat', expiresAt: 11_000,
  });
  assert.equal(auth.consumeWsTicket(first.ticket, '/ws/chat'), null);
  const wrongScope = auth.issueWsTicket('/ws/chat');
  assert.equal(auth.consumeWsTicket(wrongScope.ticket, '/ws/voice'), null);
  assert.equal(auth.consumeWsTicket(wrongScope.ticket, '/ws/chat'), null);
  const expired = auth.issueWsTicket('/ws/chat');
  clock += 1_001;
  assert.equal(auth.consumeWsTicket(expired.ticket, '/ws/chat'), null);
});

test('runtime JSON writes are atomic and private', () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-security-'));
  const paths = createPaths({ dataDir: root });
  secureRuntimeData(paths);
  atomicWriteJson(paths.providersFile, { providers: [{ token: 'secret' }] });
  assert.deepStrictEqual(JSON.parse(fs.readFileSync(paths.providersFile, 'utf8')), { providers: [{ token: 'secret' }] });
  assert.equal(fs.statSync(root).mode & 0o777, 0o700);
  assert.equal(fs.statSync(paths.chatHistoryDir).mode & 0o777, 0o700);
  assert.equal(fs.statSync(paths.providersFile).mode & 0o777, 0o600);
  fs.rmSync(root, { recursive: true, force: true });
});

test('structured logger and metrics redact secrets', () => {
  const lines = [];
  const sink = { log: line => lines.push(line), warn: line => lines.push(line), error: line => lines.push(line) };
  const logger = createLogger({ sink, now: () => new Date('2025-01-01T00:00:00Z') });
  logger.info('provider_call', { accessToken: 'top-secret', detail: 'Authorization: Bearer abc123 token=xyz' });
  const record = JSON.parse(lines[0]);
  assert.equal(record.accessToken, '[REDACTED]');
  assert.doesNotMatch(record.detail, /abc123|xyz/);
  assert.equal(redact('https://x.test/?token=secret'), 'https://x.test/?token=[REDACTED]');
  const routeCapability = 'pr1.c2Vzc2lvbi0x.cHJveHktcm91dGUtc2VjcmV0';
  assert.equal(redact(`[cpr] sess=${routeCapability} status=200`),
    '[cpr] sess=[REDACTED_PROVIDER_ROUTE] status=200');
  const embeddedRoute = redact(`_${routeCapability}_`);
  assert.match(embeddedRoute, /REDACTED_PROVIDER_ROUTE/);
  assert.equal(embeddedRoute.includes(routeCapability), false,
    'identifier characters around a capability cannot defeat DLP');
  assert.equal(redact('route=proxy-route-secret-1'),
    'route=[REDACTED_PROVIDER_ROUTE]', 'the decoded capability token is secret too');
  const providerFrame = {
    type: 'user', input_tokens: 17,
    message: { content: [{ type: 'tool_result', content: `env=${routeCapability}` }] },
  };
  const safeFrame = redactProviderRouteCapability(providerFrame);
  assert.doesNotMatch(JSON.stringify(safeFrame), /pr1\./);
  assert.equal(safeFrame.input_tokens, 17,
    'capability-only scrubbing must not erase ordinary token usage fields');
  assert.match(safeFrame.message.content[0].content, /REDACTED_PROVIDER_ROUTE/);
  assert.match(providerFrame.message.content[0].content, /pr1\./,
    'the scrubber must not mutate a provider-owned input object');
  const capabilityKeyFrame = { [routeCapability]: 'secret-key-name' };
  const safeCapabilityKeyFrame = redactProviderRouteCapability(capabilityKeyFrame);
  assert.doesNotMatch(Object.keys(safeCapabilityKeyFrame)[0], /pr1\./,
    'a complete capability used as an object key must not cross a structured boundary');
  assert.equal(Object.keys(capabilityKeyFrame)[0], routeCapability);
  assert.doesNotMatch(Object.keys(redact(capabilityKeyFrame))[0], /pr1\./,
    'the structured logger path must apply key DLP too');
  const metrics = createMetrics();
  metrics.inc('multicc_persistence_failures_total');
  metrics.set('multicc_ws_clients', 3);
  assert.match(metrics.render(), /multicc_persistence_failures_total 1/);
  assert.match(metrics.render(), /multicc_ws_clients 3/);
});

test('provider route capability redaction is invariant to every possible chunk boundary', () => {
  const capability = 'pr1.c2Vzc2lvbi0x.cHJveHktcm91dGUtc2VjcmV0';
  for (let split = 0; split <= capability.length; split += 1) {
    const redactor = createExactSecretStreamRedactor([capability]);
    const output = redactor.push(capability.slice(0, split))
      + redactor.push(capability.slice(split));
    assert.doesNotMatch(output, /pr1\./);
    assert.match(output, /REDACTED_PROVIDER_ROUTE/);
  }
  const bytewise = createExactSecretStreamRedactor([capability]);
  const output = [...capability].map(char => bytewise.push(char)).join('');
  assert.equal(output, '[REDACTED_PROVIDER_ROUTE]');
  const ordinary = createExactSecretStreamRedactor([capability]);
  assert.equal(ordinary.push('answer ends in p'), 'answer ends in ');
  assert.equal(ordinary.flush(), 'p', 'an explicit stream boundary preserves a harmless held prefix');
});

test('request IDs reject unsafe headers without coercion and preserve correlation fallback', () => {
  const forbiddenCoercion = { toString() { throw new Error('must not coerce header'); } };
  const values = [undefined, null, false, 0, 1n, Symbol('id'), [], ['valid'], forbiddenCoercion,
    new String('valid'), '', 'a'.repeat(128), 'a'.repeat(129), 'ABC_123:part-1.2',
    'a\n', 'a\r', 'a\u2028', 'a\u2029', 'a\0', 'a b', '中', '\ud800', '😀'];
  for (const value of values) {
    const expected = typeof value === 'string' && /^[A-Za-z0-9._:-]{1,128}$/.test(value) ? value : null;
    assert.strictEqual(cleanIncomingId(value), expected);
  }
  for (const request of values) for (const correlation of ['trace-1', '', undefined, ['trace-1']]) {
    const req = { headers: { 'x-request-id': request, 'x-correlation-id': correlation } };
    const res = { locals: {}, setHeader() {} };
    let called = 0;
    requestIdMiddleware(req, res, () => called++);
    const expectedId = cleanIncomingId(request);
    if (expectedId) assert.strictEqual(req.id, expectedId);
    else assert.match(req.id, /^[0-9a-f]{8}$/);
    assert.strictEqual(req.correlationId, cleanIncomingId(correlation) || req.id);
    assert.strictEqual(res.locals.requestId, req.id);
    assert.strictEqual(called, 1);
  }
  assert.match(makeRequestId(), /^[0-9a-f]{8}$/);
});

test('request middleware propagates request and correlation IDs', () => {
  const events = [];
  const req = {
    headers: { 'x-request-id': 'request-123', 'x-correlation-id': 'correlation-456' },
    method: 'GET', path: '/healthz',
    app: { locals: { observability: { logger: { info: (event, fields) => events.push({ event, fields }) } } } },
  };
  const res = new EventEmitter();
  res.locals = {};
  res.statusCode = 200;
  const headers = {};
  res.setHeader = (name, value) => { headers[name] = value; };
  let next = false;
  requestIdMiddleware(req, res, () => { next = true; });
  res.emit('finish');
  assert.equal(next, true);
  assert.equal(req.id, 'request-123');
  assert.equal(req.correlationId, 'correlation-456');
  assert.equal(headers['X-Correlation-Id'], 'correlation-456');
  assert.equal(events[0].event, 'http_request');
  assert.equal(events[0].fields.correlationId, 'correlation-456');
});

class FakeWs extends EventEmitter {
  constructor() {
    super();
    this.bufferedAmount = 0;
    this.sent = [];
    this.closed = null;
  }
  send(data, _options, callback) {
    this.sent.push(String(data));
    if (callback) callback();
  }
  close(code, reason) {
    this.closed = { code, reason };
    this.emit('close');
  }
  terminate() { this.closed = { terminated: true }; }
}

test('WebSocket backpressure coalesces snapshots and disconnects on bounded overflow', () => {
  const metrics = new Map();
  const onMetric = (name, value = 1, op) => metrics.set(name, op === 'set' ? value : (metrics.get(name) || 0) + value);
  const slow = new FakeWs();
  slow.bufferedAmount = 100;
  const transport = installWsBackpressure(slow, {
    limits: { highWaterBytes: 10, maxQueueBytes: 1000, maxQueueMessages: 3, retryMs: 1000 },
    onMetric,
  });
  slow.send(JSON.stringify({ type: 'snapshot', dirId: 'd', value: 1 }));
  slow.send(JSON.stringify({ type: 'snapshot', dirId: 'd', value: 2 }));
  assert.equal(transport.stats().queueMessages, 1);
  assert.equal(metrics.get('multicc_ws_messages_coalesced_total'), 1);
  slow.bufferedAmount = 0;
  transport.flush();
  assert.match(slow.sent[0], /"value":2/);

  const overflow = new FakeWs();
  overflow.bufferedAmount = 100;
  installWsBackpressure(overflow, {
    limits: { highWaterBytes: 10, maxQueueBytes: 1000, maxQueueMessages: 1, retryMs: 1000 },
    onMetric,
  });
  overflow.send('first');
  overflow.send('second');
  assert.equal(overflow.closed.code, 1013);
  assert.ok(metrics.get('multicc_ws_queue_overflows_total') >= 1);
  assert.ok(metrics.get('multicc_ws_backpressure_disconnects_total') >= 1);
});

test('metric methods retain live Map keys, JS addition and render-only overrides', () => {
  const { createMetrics } = require('../src/native/binding').observability;
  const { get, inc, render, set } = createMetrics();
  const key = new String('counter');
  inc(key, '2');
  assert.equal(get(key), '02');
  assert.equal(get('counter'), 0);
  set('other', '3');
  assert.equal(render({ other: 4 }), 'counter 02\nother 4\n');
  assert.equal(get('other'), 3);
  assert.throws(() => inc('bad name'), TypeError);
});

test('log redaction observes own properties at the time their entries are read', () => {
  const { redact } = require('../src/native/binding').observability;
  const parent = { get later() { throw new Error('inherited field must not enter log'); } };
  const changing = { __proto__: parent, get first() { delete this.later; return 1; }, later: 2 };
  assert.deepEqual(redact(changing), { first: 1 });
  let reads = 0;
  const recursive = { get child() { return reads++ === 0 ? recursive : 7; } };
  assert.deepEqual(redact(recursive), { child: { child: 7 } });
});

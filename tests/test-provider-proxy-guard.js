'use strict';

const assert = require('node:assert/strict');
const test = require('node:test');
const { EventEmitter } = require('node:events');
const { observeProxyRequest } = require('../src/native/binding').proxyOutcome;
const { createProviderAttemptRuntime } = require('../src/native/binding').providerAttemptRuntime;
const {
  classifyProviderProxyRoute,
  createProviderProxyAdmission,
  createProviderProxyGuard,
} = require('../src/native/binding').providerProxyGuard;

function responseHarness() {
  const state = { status: null, headers: null, body: '' };
  return {
    state,
    res: {
      writeHead(status, headers) { state.status = status; state.headers = headers; },
      end(body) { state.body = String(body || ''); },
    },
  };
}

test('attempt proxy guard authorizes the exact URL route before CPR sees a request', () => {
  const calls = [];
  let nextCalls = 0;
  const guard = createProviderProxyGuard({
    protocol: 'claude',
    authorizeProxyRequest: input => { calls.push(input); return { ok: true }; },
  });
  guard({ method: 'POST', url: '/provider-a/pr1.session.token/v1/messages?beta=1' }, {}, () => { nextCalls += 1; });
  assert.equal(nextCalls, 1);
  assert.deepEqual(calls, [{
    protocol: 'claude', providerId: 'provider-a', sessionId: 'pr1.session.token',
    role: 'main', method: 'POST',
  }]);
});

test('attempt proxy guard rejects stale capabilities without echoing route metadata', () => {
  let nextCalls = 0;
  const guard = createProviderProxyGuard({
    protocol: 'codex', authorizeProxyRequest: () => ({ ok: false, code: 'stale-secret' }),
  });
  const { state, res } = responseHarness();
  guard({ method: 'POST', url: '/provider-a/pr1.session.secret/main/responses' }, res, () => { nextCalls += 1; });
  assert.equal(nextCalls, 0);
  assert.equal(state.status, 409);
  assert.equal(state.headers['content-type'], 'application/json');
  assert.equal(state.body.includes('stale-secret'), false);
  assert.equal(state.body.includes('pr1.session.secret'), false);
});

test('Claude connectivity probes are answered locally only after attempt authorization', () => {
  for (const suffix of ['', '/', '/api/hello', '/api/hello?source=cli']) {
    for (const authorized of [true, false]) {
      let decisions = 0;
      let forwarded = 0;
      const guard = createProviderProxyGuard({
        protocol: 'claude',
        authorizeProxyRequest: input => {
          decisions += 1;
          assert.equal(input.method, 'HEAD');
          return { ok: authorized };
        },
      });
      const { res, state } = responseHarness();
      guard({ method: 'HEAD', url: `/provider-a/pr1.session.token${suffix}` }, res,
        () => { forwarded += 1; });
      assert.equal(decisions, 1);
      assert.equal(forwarded, 0, 'a probe must never produce upstream error or usage evidence');
      assert.equal(authorized ? res.statusCode : state.status, authorized ? 200 : 409);
      if (authorized) assert.equal(state.body, '');
    }
  }
});

test('the connectivity exception does not swallow model requests or host routes', () => {
  let forwarded = 0;
  const guard = createProviderProxyGuard({
    protocol: 'claude', authorizeProxyRequest: () => ({ ok: true }),
  });
  for (const [method, url] of [
    ['POST', '/provider-a/pr1.session.token/v1/messages'],
    ['HEAD', '/provider-a/pr1.session.token/v1/messages'],
    ['GET', '/provider-a/pr1.session.token/api/hello'],
    ['POST', '/provider-a/pr1.session.token/api/hello'],
    ['HEAD', '/provider-a/pr1.session.token/api/hello/extra'],
    ['HEAD', '/provider-a/remote/api/hello'],
  ]) guard({ method, url }, {}, () => { forwarded += 1; });
  assert.equal(forwarded, 6);
  createProviderProxyGuard({ protocol: 'codex', authorizeProxyRequest: () => ({ ok: true }) })(
    { method: 'HEAD', url: '/provider-a/pr1.session.token/main/api/hello' }, {},
    () => { forwarded += 1; },
  );
  assert.equal(forwarded, 7);
});

test('host-scoped Codex and Claude routes stay outside attempt ownership', () => {
  let authorized = 0;
  let nextCalls = 0;
  const authorizeProxyRequest = () => { authorized += 1; return { ok: false }; };
  const codex = createProviderProxyGuard({ protocol: 'codex', authorizeProxyRequest });
  const claude = createProviderProxyGuard({ protocol: 'claude', authorizeProxyRequest });
  codex({ method: 'POST', url: '/official-provider/responses' }, {}, () => { nextCalls += 1; });
  // aux / remote / speedtest are host requests; 'probe' is the model probe's
  // route (a CLI child spawned by the provider route, with no turn attempt to
  // prove) — same trust domain, so it must not be gated on attempt ownership.
  for (const bucket of ['aux', 'remote', 'speedtest', 'probe']) {
    claude({ method: 'POST', url: `/provider-a/${bucket}/v1/messages` }, {}, () => { nextCalls += 1; });
  }
  assert.equal(authorized, 0);
  assert.equal(nextCalls, 5);
});

test('unknown Claude route buckets remain fail-closed as attempt routes', () => {
  assert.equal(classifyProviderProxyRoute('claude', [
    'provider-a', 'unknown-bucket', 'v1', 'messages',
  ]).scope, 'attempt');
  let authorized = 0;
  const guard = createProviderProxyGuard({
    protocol: 'claude',
    authorizeProxyRequest: () => { authorized += 1; return { ok: false }; },
  });
  const { state, res } = responseHarness();
  guard({ method: 'POST', url: '/provider-a/unknown-bucket/v1/messages' }, res, () => {});
  assert.equal(authorized, 1);
  assert.equal(state.status, 409);
});

test('host-scoped Claude admission never re-authorizes relay or speedtest provider lookup', async () => {
  let mounted;
  let authorized = 0;
  let providerReads = 0;
  const app = { use(_pathname, handler) { mounted = handler; } };
  const admission = createProviderProxyAdmission({
    protocol: 'claude', app,
    authorizeProxyRequest: () => { authorized += 1; return { ok: false }; },
    getProvider: () => { providerReads += 1; return {}; },
  });
  admission.app.use('/claude-proxy', () => admission.getProvider('claude', 'provider-a'));
  for (const bucket of ['remote', 'speedtest', 'probe']) {
    await mounted({ method: 'POST', url: `/provider-a/${bucket}/v1/messages` }, {}, error => { throw error; });
  }
  assert.equal(authorized, 0);
  assert.equal(providerReads, 3);
});

test('attempt-scoped Codex Official routes require the exact active capability', () => {
  const calls = [];
  let nextCalls = 0;
  const guard = createProviderProxyGuard({
    protocol: 'codex',
    authorizeProxyRequest: input => { calls.push(input); return { ok: true }; },
  });
  guard({
    method: 'POST',
    url: '/official-provider/pr1.session.capability/main/responses',
  }, {}, () => { nextCalls += 1; });
  assert.equal(nextCalls, 1);
  assert.deepEqual(calls, [{
    protocol: 'codex', providerId: 'official-provider',
    sessionId: 'pr1.session.capability', role: 'main', method: 'POST',
  }]);
});

test('final admission rechecks after async Claude body parsing and blocks upstream lookup', async () => {
  let mounted;
  let releaseBody;
  let authorized = true;
  let providerReads = 0;
  const app = { use(_pathname, handler) { mounted = handler; } };
  const admission = createProviderProxyAdmission({
    protocol: 'claude',
    app,
    authorizeProxyRequest: () => ({ ok: authorized }),
    getProvider: () => { providerReads += 1; return { id: 'provider-a' }; },
  });
  admission.app.use('/claude-proxy', async () => {
    await new Promise(resolve => { releaseBody = resolve; });
    admission.getProvider('claude', 'provider-a');
  });
  const { state, res } = responseHarness();
  const pending = mounted({
    method: 'POST', url: '/provider-a/pr1.session.token/v1/messages',
  }, res, error => { throw error; });
  authorized = false;
  releaseBody();
  await pending;
  assert.equal(providerReads, 0);
  assert.equal(state.status, 409);
});

test('async final admission waits for the quota decision before provider lookup', async () => {
  let mounted, resolveDecision, reads = 0;
  const app = { use(_pathname, handler) { mounted = handler; } };
  const admission = createProviderProxyAdmission({
    protocol: 'claude', app,
    authorizeProxyRequest: () => ({ ok: true }),
    authorizeProxyRequestAsync: () => new Promise(resolve => { resolveDecision = resolve; }),
    getProvider: () => { reads += 1; return { id: 'provider-a' }; },
  });
  admission.app.use('/claude-proxy', async () => admission.getProviderAsync('claude', 'provider-a'));
  const { state, res } = responseHarness();
  const pending = mounted({ method: 'POST', url: '/provider-a/pr1.session.token/v1/messages' }, res, error => { throw error; });
  assert.equal(reads, 0);
  resolveDecision({ ok: false, code: 'quota_guard:5h:99pct' });
  await pending;
  assert.equal(reads, 0);
  assert.equal(state.status, 409);
});

test('final admission authorizes the Provider decoded from a Claude sub route', async () => {
  let mounted;
  const decisions = [];
  let providerReads = 0;
  const app = { use(_pathname, handler) { mounted = handler; } };
  const admission = createProviderProxyAdmission({
    protocol: 'claude',
    app,
    authorizeProxyRequest: input => {
      decisions.push(input);
      return { ok: input.providerId !== 'provider-unauthorized' };
    },
    getProvider: () => { providerReads += 1; return {}; },
  });
  admission.app.use('/claude-proxy', async () => {
    admission.getProvider('claude', 'provider-unauthorized');
  });
  const { state, res } = responseHarness();
  await mounted({
    method: 'POST', url: '/provider-main/pr1.session.token/v1/messages',
  }, res, error => { throw error; });
  assert.equal(providerReads, 0);
  assert.equal(state.status, 409);
  assert.equal(decisions[0].role, 'sub');
  assert.equal(decisions[0].providerId, 'provider-unauthorized');
});

test('a guard rejection is reported with the route the caller asked for, and a failing reporter never changes it', () => {
  const rejected = [];
  const guard = createProviderProxyGuard({
    protocol: 'codex',
    authorizeProxyRequest: () => ({ ok: false, code: 'attempt_retired' }),
    // The reporter is a diagnostic: it throws on the second call to prove the
    // 409 is owned by the guard and not by the observer.
    onRejected: event => {
      rejected.push(event);
      if (rejected.length > 1) throw new Error('reporter exploded');
    },
  });
  const first = responseHarness();
  guard({ method: 'POST', url: '/provider-a/pr1.session.token/main/responses' }, first.res, () => {});
  assert.deepEqual(rejected, [{
    protocol: 'codex', stage: 'http_guard', method: 'POST',
    providerId: 'provider-a', sessionId: 'pr1.session.token', role: 'main',
    reason: 'attempt_retired',
  }]);
  assert.equal(first.state.status, 409);

  guard({ method: 'POST', url: '/provider-a/pr1.session.token/main/responses' }, first.res, () => {});
  assert.equal(rejected.length, 2);
  assert.equal(first.state.status, 409, 'a reporter that throws cannot change the rejection');
});

test('a replay reaching the final admission is reported against the identity it requested', async () => {
  let mounted;
  const rejected = [];
  const app = { use(_pathname, handler) { mounted = handler; } };
  const admission = createProviderProxyAdmission({
    protocol: 'claude', app,
    authorizeProxyRequest: () => ({ ok: false, code: 'attempt_retired' }),
    getProvider: () => { throw new Error('a rejected route must never reach the provider lookup'); },
    onRejected: event => rejected.push(event),
  });
  admission.app.use('/claude-proxy', async () => admission.getProvider('claude', 'provider-b'));
  const { state, res } = responseHarness();
  await mounted({ method: 'POST', url: '/provider-a/pr1.session.token/v1/messages' }, res, () => {});
  assert.equal(state.status, 409);
  // The session came from the context, the provider from the lookup argument —
  // the caller's own request, not whatever this session resolved last.
  assert.deepEqual(rejected, [{
    protocol: 'claude', stage: 'getProvider',
    providerId: 'provider-b', sessionId: 'pr1.session.token', role: 'sub',
    reason: 'attempt_retired',
  }]);
});

test('an exception after proxy request activity always closes the producer exactly once', async () => {
  let mounted;
  const activities = [];
  const app = { use(_pathname, handler) { mounted = handler; } };
  const admission = createProviderProxyAdmission({
    protocol: 'claude', app,
    authorizeProxyRequest: () => ({ ok: true }),
    getProvider: () => ({}),
    onActivity: event => activities.push(event),
  });
  admission.app.use('/claude-proxy', async () => {
    admission.onActivity({
      sessionId: 'pr1.session.token', role: 'main', providerId: 'provider-a', phase: 'request',
    });
    const error = new Error('invalid upstream header');
    error.code = 'ERR_INVALID_CHAR';
    throw error;
  });
  let forwardedError = null;
  await mounted({ method: 'POST', url: '/provider-a/pr1.session.token/v1/messages' }, {}, error => {
    forwardedError = error;
  });
  assert.equal(forwardedError.code, 'ERR_INVALID_CHAR');
  assert.deepEqual(activities.map(event => event.phase), ['request', 'end']);
  assert.equal(activities[1].status, 'error');
  assert.equal(activities[1].errorCode, 'ERR_INVALID_CHAR');
});

test('handler rejection never duplicates an end already emitted by CPR', async () => {
  let mounted;
  const activities = [];
  const app = { use(_pathname, handler) { mounted = handler; } };
  const admission = createProviderProxyAdmission({
    protocol: 'claude', app,
    authorizeProxyRequest: () => ({ ok: true }),
    getProvider: () => ({}),
    onActivity: event => activities.push(event),
  });
  admission.app.use('/claude-proxy', async () => {
    admission.onActivity({ sessionId: 'pr1.session.token', role: 'sub', providerId: 'provider-b', phase: 'request' });
    admission.onActivity({ sessionId: 'pr1.session.token', role: 'sub', providerId: 'provider-b', phase: 'end' });
    throw new Error('late handler failure');
  });
  await mounted({ method: 'POST', url: '/provider-a/pr1.session.token/v1/messages' }, {}, () => {});
  assert.deepEqual(activities.map(event => event.phase), ['request', 'end']);
});

test('request outcomes derive disconnect direction from HTTP lifecycle, not error codes', () => {
  for (const protocol of ['claude', 'codex']) {
    const req = new EventEmitter();
    Object.assign(req, { method: 'POST', url: protocol === 'claude' ? '/v1/messages' : '/responses' });
    const res = new EventEmitter();
    const observed = observeProxyRequest(protocol, req, res);
    const raw = { status: 'error', statusCode: 200, errorCode: 'CLIENT_ABORTED' };
    assert.equal(observed.outcome(raw).termination, 'upstream_failure', 'a string is not transport evidence');
    res.emit('close');
    const outcome = observed.outcome({ ...raw, errorCode: 'ANY_VENDOR_CODE' });
    assert.equal(outcome.requestKind, 'inference');
    assert.equal(outcome.termination, 'downstream_disconnect');
    assert.equal(observed.outcome({ ...raw, statusCode: 429 }).termination, 'upstream_http_error');
    assert.equal(observed.outcome({ status: 'success', statusCode: 200 }).termination, 'completed');
    assert.equal(observed.outcome(raw).requestId, outcome.requestId);
  }
});

test('concurrent request outcomes keep their own purpose and transport observations', async () => {
  let mounted;
  const observed = [];
  const pending = [];
  const admission = createProviderProxyAdmission({
    protocol: 'claude', app: { use(_path, handler) { mounted = handler; } },
    authorizeProxyRequest: () => ({ ok: true }), getProvider: () => ({}),
    onUsageEvent: event => observed.push(event),
  });
  admission.app.use('/claude-proxy', async (_req, res) => {
    await new Promise(resolve => pending.push(resolve));
    admission.onUsageEvent({ status: 'error', statusCode: res.testStatus, errorCode: 'SAME_CODE' });
  });
  const firstReq = Object.assign(new EventEmitter(), { method: 'HEAD', url: '/p/s/api/hello' });
  const secondReq = Object.assign(new EventEmitter(), { method: 'POST', url: '/p/s/v1/messages' });
  const firstRes = Object.assign(new EventEmitter(), { testStatus: 404 });
  const secondRes = Object.assign(new EventEmitter(), { testStatus: 200 });
  const first = mounted(firstReq, firstRes, error => { throw error; });
  const second = mounted(secondReq, secondRes, error => { throw error; });
  secondRes.emit('close');
  pending[1]();
  await second;
  pending[0]();
  await first;
  assert.deepEqual(observed.map(e => [e.proxyOutcome.requestKind, e.proxyOutcome.termination]), [
    ['inference', 'downstream_disconnect'], ['probe', 'upstream_http_error'],
  ]);
  assert.notEqual(observed[0].proxyOutcome.requestId, observed[1].proxyOutcome.requestId);
});

test('socket events outside async context retain admission identity without consuming usage attribution', async () => {
  const runtime = createProviderAttemptRuntime();
  const attempt = runtime.beginAttempt({ sessionId: 's1', turnId: 't1', cli: 'claude',
    providerId: 'p1', providerName: 'P1', model: 'm1', protocol: 'anthropic', providerRevision: 'r1', attemptNo: 1 });
  const capability = runtime.proxySessionId(attempt);
  const outcomes = [];
  let handler;
  const admission = createProviderProxyAdmission({ protocol: 'claude',
    app: { use(_path, fn) { handler = fn; } },
    authorizeProxyRequest: runtime.authorizeProxyRequest, getProvider: () => ({}),
    onOutcome: event => { outcomes.push(event); runtime.observeProxyOutcome(event); },
  });
  admission.app.use('/claude-proxy', (req, res) => {
    admission.getProvider('claude', 'p1');
    admission.onActivity({ sessionId: capability, providerId: 'p1', role: 'main', phase: 'request' });
    // Real IncomingMessage/ServerResponse events originate outside the ALS
    // scope used to invoke the adapter. The host closure must own this failure.
    res.once('close', () => admission.onUsageEvent({ status: 'error', errorCode: 'UNRECOGNIZED_CODE' }));
  });
  const req = Object.assign(new EventEmitter(), { method: 'POST', url: `/p1/${capability}/v1/messages` });
  const res = Object.assign(new EventEmitter(), { statusCode: 200 });
  handler(req, res, error => { throw error; });
  await new Promise(resolve => setImmediate(resolve));
  res.emit('close');
  assert.equal(outcomes.length, 1);
  assert.equal(outcomes[0].sessionId, 's1');
  assert.equal(outcomes[0].routeAttemptId, attempt.routeAttemptId);
  assert.equal(outcomes[0].proxyOutcome.termination, 'downstream_disconnect');
  assert.ok(runtime.proxyFailure(attempt));
  assert.equal(runtime.proxyFailure(attempt, { resultDurable: true, completion: { version: 1, state: 'completed', settled: true } }), null);
});

test('an upstream 429 carries its structured rejection to the attempt outcome', async () => {
  const runtime = createProviderAttemptRuntime();
  const attempt = runtime.beginAttempt({ sessionId: 's2', turnId: 't2', cli: 'claude',
    providerId: 'p2', providerName: 'P2', model: 'm2', protocol: 'anthropic', providerRevision: 'r2', attemptNo: 1 });
  const capability = runtime.proxySessionId(attempt);
  const outcomes = [];
  let handler;
  const admission = createProviderProxyAdmission({ protocol: 'claude',
    app: { use(_path, fn) { handler = fn; } },
    authorizeProxyRequest: runtime.authorizeProxyRequest, getProvider: () => ({}),
    onOutcome: event => { outcomes.push(event); runtime.observeProxyOutcome(event); },
  });
  const rejection = {
    kind: 'entitlement', scope: 'model', window: null, resetMs: null,
    code: 'usage_credits_required', model: 'fable-1', source: 'text',
  };
  admission.app.use('/claude-proxy', (req, res) => {
    admission.getProvider('claude', 'p2');
    admission.onActivity({ sessionId: capability, providerId: 'p2', role: 'main', phase: 'request' });
    admission.onUsageEvent({ status: 'error', statusCode: 429, errorCode: 'UPSTREAM_HTTP_ERROR', rejection });
    res.statusCode = 429;
  });
  const req = Object.assign(new EventEmitter(), { method: 'POST', url: `/p2/${capability}/v1/messages` });
  const res = Object.assign(new EventEmitter(), { statusCode: 200 });
  await handler(req, res, error => { throw error; });
  assert.equal(outcomes.length, 1);
  assert.deepEqual(outcomes[0].rejection, rejection);
  assert.equal(runtime.proxyFailure(attempt).rejection.kind, 'entitlement');

  // A usage event without a rejection adds no field at all — the outcome shape
  // stays exactly what it was before structured verdicts existed.
  const clean = createProviderAttemptRuntime();
  const next = clean.beginAttempt({ sessionId: 's3', turnId: 't3', cli: 'claude',
    providerId: 'p3', providerName: 'P3', model: 'm3', protocol: 'anthropic', providerRevision: 'r3', attemptNo: 1 });
  const nextCapability = clean.proxySessionId(next);
  let nextHandler;
  const cleanOutcomes = [];
  const cleanAdmission = createProviderProxyAdmission({ protocol: 'claude',
    app: { use(_path, fn) { nextHandler = fn; } },
    authorizeProxyRequest: clean.authorizeProxyRequest, getProvider: () => ({}),
    onOutcome: event => { cleanOutcomes.push(event); clean.observeProxyOutcome(event); },
  });
  cleanAdmission.app.use('/claude-proxy', () => {
    cleanAdmission.getProvider('claude', 'p3');
    cleanAdmission.onActivity({ sessionId: nextCapability, providerId: 'p3', role: 'main', phase: 'request' });
    cleanAdmission.onUsageEvent({ status: 'error', statusCode: 429, errorCode: 'UPSTREAM_HTTP_ERROR' });
  });
  await nextHandler(
    Object.assign(new EventEmitter(), { method: 'POST', url: `/p3/${nextCapability}/v1/messages` }),
    Object.assign(new EventEmitter(), { statusCode: 200 }),
    error => { throw error; },
  );
  assert.equal('rejection' in cleanOutcomes[0], false);
  assert.equal('rejection' in clean.proxyFailure(next), false);
});

const currentOutcome = require('../src/native/binding').proxyOutcome;
const legacyOutcome = require('./helpers/legacy-proxy-outcome');

test('代理观测端口能在 addon 尚未可用时加载', () => {
  const { execFileSync } = require('node:child_process');
  const path = require('node:path');
  execFileSync(process.execPath, ['-e', `
    const assert = require('node:assert/strict');
    const { proxyOutcome } = require(${JSON.stringify(require.resolve('../src/native/binding'))});
    assert.deepEqual(Object.entries(proxyOutcome).map(([name, fn]) => [name, fn.length]), [
      ['proxyRequestKind', 2], ['normalizeProxyOutcome', 1], ['observeProxyRequest', 3],
    ]);
    assert.throws(() => proxyOutcome.proxyRequestKind('codex', {}), /rust_backend_unavailable/);
  `], { env: { ...process.env, MULTICC_RUST_ADDON: path.join(__dirname, 'unavailable-proxy-outcome.node') } });
});

test('proxy request classification and normalization match 49fc8188, including repeated getters', () => {
  for (const protocol of ['claude', 'codex', null]) {
    for (const method of ['HEAD', 'post', 'POST', 'GET', null]) {
      for (const url of ['/v1/messages/', '/responses?x', '/v1/messages\n', '/responses///?', null]) {
        const req = { method, url, originalUrl: '/v1/messages' };
        assert.equal(currentOutcome.proxyRequestKind(protocol, req), legacyOutcome.proxyRequestKind(protocol, req));
      }
    }
  }
  function normalize(api, input, failAt) {
    const reads = [], marker = {};
    const value = new Proxy(input, { get(obj, key) {
      reads.push(key);
      if (reads.length === failAt) throw marker;
      return obj[key];
    } });
    try {
      const out = api.normalizeProxyOutcome(value);
      return [reads, out, Object.keys(out), Object.isFrozen(out)];
    } catch (err) { return [reads, err === marker, err.name, err.message]; }
  }
  for (const requestId of ['x-1', 'a'.repeat(80), 'a'.repeat(81), 'bad\n', 1]) {
    for (const termination of ['upstream_http_error', 'upstream_failure', 'bogus']) {
      for (const httpStatus of [undefined, 399, 400, 500.1, 599, 600, '502']) {
        const input = { version: 1, requestId, requestKind: 'inference', termination, httpStatus };
        for (const failAt of [0, 3, 7, 9]) {
          assert.deepEqual(normalize(currentOutcome, input, failAt), normalize(legacyOutcome, input, failAt));
        }
      }
    }
  }
});

test('proxy termination preserves reentrant close, thrown identity and once-only terminal delivery', () => {
  function run(api, claimClose) {
    const req = new EventEmitter(), res = new EventEmitter();
    const seen = [], sentinel = {};
    let observation;
    observation = api.observeProxyRequest('codex', req, res, (out, event) => {
      seen.push([out.termination, event.errorCode, Object.isFrozen(out)]);
      observation.settle({ statusCode: 429 });
      throw sentinel;
    }, () => claimClose);
    const out = observation.settle({ get status() { req.emit('aborted'); return 'ERROR'; } });
    assert.throws(() => observation.settle({ get statusCode() { throw sentinel; } }), e => e === sentinel);
    const next = observation.settle({ statusCode: '599', get status() { throw sentinel; } });
    assert.equal(next.requestId, out.requestId);
    return [seen, out.termination, next.termination, next.httpStatus];
  }
  for (const claim of [true, 1, false]) assert.deepEqual(run(currentOutcome, claim), run(legacyOutcome, claim));
});

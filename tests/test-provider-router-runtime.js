'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const http = require('node:http');
const os = require('node:os');
const path = require('node:path');
const express = require('express');
const { validateUsageObserved } = require('../src/native/binding').usageObserved;
const { createProviderAttemptRuntime } = require('../src/native/binding').providerAttemptRuntime;
const { REQUIRED_CAPABILITIES } = require('../src/native/binding').providerRouterPort;
const {
  createHostEmbeddingPaths,
  createProviderRouterRuntime,
  resolveMode,
} = require('../src/native/binding').providerRouterRuntime;

function capabilitySet(overrides = {}) {
  return {
    ...Object.fromEntries(Object.keys(REQUIRED_CAPABILITIES).map(name => [name, '1.0.0'])),
    ...overrides,
  };
}

function fakeProviders(calls = []) {
  const provider = {
    id: 'p1', appType: 'codex', name: 'Provider One', model: 'm1',
    modelOptions: ['m1'], baseUrl: 'https://example.test/v1?token=summary-secret',
    authToken: 'provider-secret', aliasMap: { opus: { model: 'm1', name: 'One' } },
  };
  return {
    CODEX_HOMES_DIR: '/multicc/codex-homes',
    getProvider(appType, id) {
      calls.push({ method: 'getProvider', appType, id });
      return id === 'p1' ? provider : null;
    },
    getProviderSummary(appType, id) {
      calls.push({ method: 'getProviderSummary', appType, id });
      return id === 'p1' ? provider : null;
    },
    resolveSpawnEnv(binding) {
      calls.push({ method: 'legacyResolveSpawnEnv', binding });
      return {
        env: binding.cli === 'codex' && binding.provider
          ? { CODEX_HOME: `/multicc/codex-homes/${binding.provider}` }
          : {},
        providerName: binding.provider ? 'Provider One' : null,
        providerModel: null,
        providerModels: [],
        skipDefaultModel: false,
        aliasOnly: false,
      };
    },
    buildChildEnv(base, binding, extra) {
      calls.push({ method: 'legacyBuildChildEnv', binding });
      return { env: { ...base, ...extra }, skipDefaultModel: false };
    },
    resolveSessionWireModel(model) {
      calls.push({ method: 'legacyResolveSessionWireModel', model });
      return `legacy:${model}`;
    },
  };
}

function fakeRouter(calls = [], overrides = {}) {
  return {
    API_VERSION: overrides.API_VERSION || '1.2.0',
    CAPABILITIES: overrides.CAPABILITIES || capabilitySet(),
    resolveSpawnEnv(input) {
      calls.push({ method: 'cprResolveSpawnEnv', input });
      return {
        env: input.cli === 'codex' && input.providerId
          ? { CODEX_HOME: path.join(input.codexHomesDir, input.providerId) }
          : {},
        providerName: input.providerId ? 'Provider One' : null,
        providerModel: null,
        providerModels: [],
        skipDefaultModel: false,
        aliasOnly: false,
      };
    },
    buildChildEnv(base, input, extra) {
      calls.push({ method: 'cprBuildChildEnv', input });
      return { env: { ...base, ...extra, ...this.resolveSpawnEnv(input).env } };
    },
    resolveSessionWireModel(model) {
      calls.push({ method: 'cprResolveSessionWireModel', model });
      return `cpr:${model}`;
    },
    normalizeUsageEvent(input) {
      calls.push({ method: 'cprNormalizeUsageEvent' });
      return input;
    },
    mountClaudeProxy(app, options) {
      calls.push({ method: 'mountClaudeProxy', options });
      return 'claude-mounted';
    },
    mountCodexProxy(app, options) {
      calls.push({ method: 'mountCodexProxy', options });
      return 'codex-mounted';
    },
  };
}

// These fake-router tests exercise the host contract with an injected router;
// Rust has its own real-transport suite (tests/test-rust-cpr.js).
const HOST = Object.freeze({ dataRoot: '/multicc/data', codexHomesDir: '/multicc/codex-homes', env: {} });

function listenLocal(handler) {
  return new Promise((resolve, reject) => {
    const server = http.createServer(handler);
    server.once('error', reject);
    server.listen(0, '127.0.0.1', () => resolve({
      server,
      port: server.address().port,
      url: `http://127.0.0.1:${server.address().port}`,
    }));
  });
}

function closeLocal(server) {
  return new Promise((resolve, reject) => {
    server.close(error => (error ? reject(error) : resolve()));
    if (typeof server.closeAllConnections === 'function') server.closeAllConnections();
  });
}

function postJson({ port, pathname, body, headers = {}, method = 'POST' }) {
  return new Promise((resolve, reject) => {
    const payload = Buffer.from(method === 'HEAD' ? '' : JSON.stringify(body));
    const request = http.request({
      hostname: '127.0.0.1',
      port,
      path: pathname,
      method,
      headers: {
        'content-type': 'application/json',
        'content-length': String(payload.length),
        ...headers,
      },
    }, response => {
      const chunks = [];
      response.on('data', chunk => chunks.push(chunk));
      response.on('end', () => resolve({
        status: response.statusCode,
        headers: response.headers,
        body: Buffer.concat(chunks).toString('utf8'),
      }));
    });
    request.on('error', reject);
    request.end(payload);
  });
}

function integrationProviders(upstreamUrl) {
  const values = {
    claude: {
      'claude-local': {
        id: 'claude-local',
        appType: 'claude',
        name: 'Local Claude',
        model: 'claude-wire-model',
        settingsConfig: {
          env: {
            ANTHROPIC_BASE_URL: `${upstreamUrl}/anthropic`,
            ANTHROPIC_AUTH_TOKEN: 'claude-upstream-secret',
          },
        },
      },
    },
    codex: {
      'codex-local': {
        id: 'codex-local',
        appType: 'codex',
        name: 'Local Codex',
        model: 'codex-wire-model',
        settingsConfig: {
          auth: { OPENAI_API_KEY: 'codex-upstream-secret' },
          config: [
            'model_provider = "local"',
            'model = "codex-wire-model"',
            '[model_providers.local]',
            'name = "Local Codex"',
            `base_url = "${upstreamUrl}/openai/v1"`,
            'wire_api = "responses"',
            'requires_openai_auth = true',
            '',
          ].join('\n'),
        },
      },
    },
  };
  return {
    CODEX_HOMES_DIR: '/unused-legacy-codex-homes',
    getProvider(appType, id) { return values[appType] && values[appType][id] || null; },
    getProviderSummary(appType, id) { return this.getProvider(appType, id); },
    resolveSpawnEnv() { return { env: {}, skipDefaultModel: false, aliasOnly: false }; },
    buildChildEnv(base, _binding, extra) { return { env: { ...base, ...extra }, skipDefaultModel: false }; },
    resolveSessionWireModel(model) { return model; },
  };
}

test('runtime defaults to legacy and an explicit CPR 0.2 router is never advertised as production cpr', () => {
  assert.equal(resolveMode({}), 'legacy');
  const providers = fakeProviders();
  const oldRouter = fakeRouter([], { API_VERSION: '0.2.0' });
  const legacy = createProviderRouterRuntime({
    providers,
    router: oldRouter,
    ...HOST,
  });
  assert.equal(legacy.mode, 'legacy');

  assert.throws(
    () => createProviderRouterRuntime({ mode: 'cpr', providers, router: oldRouter, ...HOST }),
    error => error.code === 'CPR_LEGACY_ONLY' && /0\.2\.0/.test(error.message),
  );
  assert.throws(
    () => createProviderRouterRuntime({ mode: 'shadow', providers, router: oldRouter, ...HOST }),
    error => error.code === 'CPR_LEGACY_ONLY',
  );
});

test('installed CPR 0.3+ cpr mode proxies Claude and Codex through explicit host paths', async () => {
  const temp = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-cpr-mode-integration-'));
  const dataRoot = path.join(temp, 'multicc-data');
  const codexHomesDir = path.join(temp, 'multicc-codex-homes');
  const forbiddenDefaultHome = path.join(temp, 'default-cpr-home-must-not-exist');
  const oldCprHome = process.env.CPR_HOME;
  process.env.CPR_HOME = forbiddenDefaultHome;

  const upstreamRequests = [];
  let upstream;
  let proxy;
  let codexMount;
  try {
    upstream = await listenLocal((request, response) => {
      const chunks = [];
      request.on('data', chunk => chunks.push(chunk));
      request.on('end', () => {
        const body = Buffer.concat(chunks).toString('utf8');
        upstreamRequests.push({ url: request.url, headers: request.headers, body });
        if (request.url === '/anthropic/v1/messages' && JSON.parse(body).model !== 'invalid-wire-model') {
          response.writeHead(200, { 'content-type': 'application/json' });
          response.end(JSON.stringify({
            id: 'msg_local',
            type: 'message',
            content: [{ type: 'text', text: 'CLAUDE_LOCAL_OK' }],
            usage: {
              input_tokens: 3,
              output_tokens: 2,
              cache_read_input_tokens: 1,
              cache_creation_input_tokens: 0,
            },
          }));
          return;
        }
        if (request.url === '/openai/v1/responses') {
          response.writeHead(200, { 'content-type': 'application/json' });
          response.end(JSON.stringify({
            id: 'resp_local',
            status: 'completed',
            output: [{ type: 'message', content: [{ type: 'output_text', text: 'CODEX_LOCAL_OK' }] }],
            usage: {
              input_tokens: 7,
              input_tokens_details: { cached_tokens: 2 },
              output_tokens: 4,
            },
          }));
          return;
        }
        response.writeHead(404, { 'content-type': 'application/json' });
        response.end(JSON.stringify({ error: 'unexpected local upstream path' }));
      });
    });

    const router = require('cli-provider-router');
    const packageVersion = require('cli-provider-router/package.json').version;
    assert.equal(packageVersion, '0.5.2');
    assert.match(String(router.API_VERSION), /^1\./);

    const providers = integrationProviders(upstream.url);
    const usageObserved = [];
    const activityObserved = [];
    const proxyOutcomes = [];
    const attempts = createProviderAttemptRuntime();
    const bindings = Object.fromEntries(['claude', 'codex'].map(cli => [cli, attempts.beginAttempt({
      sessionId: `session-${cli}`, turnId: `turn-${cli}`, cli, providerId: `${cli}-local`,
      providerName: `Local ${cli}`, protocol: cli, model: `${cli}-wire-model`,
      providerRevision: 'test-revision', attemptNo: 1,
    })]));
    const authorizeProxyRequest = input => ({ ok: true, attempt: bindings[input.protocol] });
    const onProxyOutcome = event => { proxyOutcomes.push(event); attempts.observeProxyOutcome(event); };
    const runtime = createProviderRouterRuntime({
      mode: 'cpr',
      providers,
      router,
      dataRoot,
      codexHomesDir,
    });
    assert.equal(runtime.embeddingPaths.cprPaths.home, path.join(dataRoot, '.provider-router-host'));
    assert.equal(runtime.embeddingPaths.codexHomesDir, codexHomesDir);

    const app = express();
    runtime.mountProtocolProxies(app, {
      protocols: ['claude'],
      authorizeProxyRequest, onProxyOutcome,
      onUsageObserved: event => usageObserved.push(event),
      onActivity: event => activityObserved.push(event),
    });
    app.use(express.json());
    codexMount = runtime.mountProtocolProxies(app, {
      protocols: ['codex'],
      authorizeProxyRequest, onProxyOutcome,
      onUsageObserved: event => usageObserved.push(event),
      onActivity: event => activityObserved.push(event),
    });
    assert.equal(typeof codexMount.codex.close, 'function');
    proxy = await listenLocal(app);

    // This startup probe previously reached the upstream's 404 fallback and
    // poisoned the attempt even though all subsequent model requests succeeded.
    const hello = await postJson({
      port: proxy.port, method: 'HEAD',
      pathname: '/claude-proxy/claude-local/session-claude/api/hello',
    });
    assert.equal(hello.status, 200);
    assert.equal(hello.body, '');
    assert.equal(upstreamRequests.length, 0);
    assert.deepEqual(usageObserved, []);
    assert.deepEqual(activityObserved, []);
    assert.deepEqual(proxyOutcomes, []);

    const claudeResponse = await postJson({
      port: proxy.port,
      pathname: '/claude-proxy/claude-local/session-claude/v1/messages',
      headers: {
        authorization: 'Bearer virtual-claude-token',
        'x-api-key': 'virtual-claude-key',
      },
      body: { model: 'claude-wire-model', messages: [], stream: false },
    });
    const codexResponse = await postJson({
      port: proxy.port,
      pathname: '/codex-proxy/codex-local/session-codex/main/responses',
      headers: { authorization: 'Bearer virtual-codex-token' },
      body: { model: 'codex-wire-model', input: [], stream: false },
    });
    const claudeSubResponse = await postJson({
      port: proxy.port,
      pathname: '/claude-proxy/claude-local/session-claude/v1/messages',
      headers: {
        authorization: 'Bearer virtual-claude-token',
        'x-api-key': 'virtual-claude-key',
      },
      body: { model: 'cpr:claude-local:claude-sub-wire-model', messages: [], stream: false },
    });
    const codexSubResponse = await postJson({
      port: proxy.port,
      pathname: '/codex-proxy/codex-local/session-codex/worker/responses',
      headers: { authorization: 'Bearer virtual-codex-token' },
      body: { model: 'codex-sub-wire-model', input: [], stream: false },
    });
    await new Promise(resolve => setImmediate(resolve));

    assert.equal(claudeResponse.status, 200);
    assert.equal(JSON.parse(claudeResponse.body).content[0].text, 'CLAUDE_LOCAL_OK');
    assert.equal(codexResponse.status, 200);
    assert.equal(JSON.parse(codexResponse.body).output[0].content[0].text, 'CODEX_LOCAL_OK');
    assert.equal(claudeSubResponse.status, 200);
    assert.equal(codexSubResponse.status, 200);

    assert.equal(upstreamRequests.length, 4);
    const claudeUpstream = upstreamRequests.find(entry => entry.url === '/anthropic/v1/messages'
      && JSON.parse(entry.body).model === 'claude-wire-model');
    const claudeSubUpstream = upstreamRequests.find(entry => entry.url === '/anthropic/v1/messages'
      && JSON.parse(entry.body).model === 'claude-sub-wire-model');
    const codexUpstream = upstreamRequests.find(entry => entry.url === '/openai/v1/responses'
      && JSON.parse(entry.body).model === 'codex-wire-model');
    const codexSubUpstream = upstreamRequests.find(entry => entry.url === '/openai/v1/responses'
      && JSON.parse(entry.body).model === 'codex-sub-wire-model');
    assert.ok(claudeUpstream);
    assert.ok(claudeSubUpstream);
    assert.ok(codexUpstream);
    assert.ok(codexSubUpstream);
    assert.equal(claudeUpstream.headers.authorization, 'Bearer claude-upstream-secret');
    assert.equal(claudeUpstream.headers['x-api-key'], undefined);
    assert.equal(JSON.parse(claudeUpstream.body).model, 'claude-wire-model');
    assert.equal(codexUpstream.headers.authorization, 'Bearer codex-upstream-secret');
    assert.equal(JSON.parse(codexUpstream.body).model, 'codex-wire-model');

    assert.equal(usageObserved.length, 4);
    const claudeUsage = usageObserved.find(event => event.protocol === 'anthropic-messages'
      && event.roleKind === 'main');
    const claudeSubUsage = usageObserved.find(event => event.protocol === 'anthropic-messages'
      && event.roleKind === 'sub');
    const codexUsage = usageObserved.find(event => event.protocol === 'openai-responses'
      && event.roleKind === 'main');
    const codexSubUsage = usageObserved.find(event => event.protocol === 'openai-responses'
      && event.roleKind === 'sub');
    assert.deepEqual({
      sessionId: claudeUsage.sessionId,
      providerId: claudeUsage.providerId,
      roleKind: claudeUsage.roleKind,
      routeName: claudeUsage.routeName,
      model: claudeUsage.model,
      tokens: claudeUsage.tokens,
    }, {
      sessionId: 'session-claude',
      providerId: 'claude-local',
      roleKind: 'main',
      routeName: 'main',
      model: 'claude-wire-model',
      tokens: { input: 3, output: 2, cacheRead: 1, cacheWrite: 0, total: 5 },
    });
    assert.deepEqual({
      sessionId: claudeSubUsage.sessionId,
      providerId: claudeSubUsage.providerId,
      roleKind: claudeSubUsage.roleKind,
      agentRole: claudeSubUsage.agentRole,
      routeName: claudeSubUsage.routeName,
      model: claudeSubUsage.model,
      tokens: claudeSubUsage.tokens,
    }, {
      sessionId: 'session-claude',
      providerId: 'claude-local',
      roleKind: 'sub',
      agentRole: 'default',
      routeName: 'default',
      model: 'claude-sub-wire-model',
      tokens: { input: 3, output: 2, cacheRead: 1, cacheWrite: 0, total: 5 },
    });
    assert.deepEqual({
      sessionId: codexUsage.sessionId,
      providerId: codexUsage.providerId,
      roleKind: codexUsage.roleKind,
      routeName: codexUsage.routeName,
      model: codexUsage.model,
      tokens: codexUsage.tokens,
    }, {
      sessionId: 'session-codex',
      providerId: 'codex-local',
      roleKind: 'main',
      routeName: 'main',
      model: 'codex-wire-model',
      tokens: { input: 5, output: 4, cacheRead: 2, cacheWrite: 0, total: 9 },
    });
    assert.deepEqual({
      sessionId: codexSubUsage.sessionId,
      providerId: codexSubUsage.providerId,
      roleKind: codexSubUsage.roleKind,
      agentRole: codexSubUsage.agentRole,
      routeName: codexSubUsage.routeName,
      model: codexSubUsage.model,
      tokens: codexSubUsage.tokens,
    }, {
      sessionId: 'session-codex',
      providerId: 'codex-local',
      roleKind: 'sub',
      agentRole: 'worker',
      routeName: 'worker',
      model: 'codex-sub-wire-model',
      tokens: { input: 5, output: 4, cacheRead: 2, cacheWrite: 0, total: 9 },
    });
    for (const expected of [
      { sessionId: 'session-claude', role: 'main' },
      { sessionId: 'session-claude', role: 'sub' },
      { sessionId: 'session-codex', role: 'main' },
      { sessionId: 'session-codex', role: 'sub' },
    ]) {
      const events = activityObserved.filter(event => event.sessionId === expected.sessionId
        && event.role === expected.role);
      assert.equal(events.some(event => event.phase === 'request'), true);
      assert.equal(events.some(event => event.phase === 'end'), true);
    }

    assert.equal(proxyOutcomes.length, 4, 'one independently reported outcome per physical request');
    assert.equal(new Set(usageObserved.map(e => e.proxyOutcome.requestId)).size, 4);
    for (const event of usageObserved) {
      assert.equal(event.proxyOutcome.requestKind, 'inference');
      assert.equal(event.proxyOutcome.termination, 'completed');
      assert.deepEqual(validateUsageObserved(event).proxyOutcome, event.proxyOutcome);
    }
    for (const [pathname, model, requestKind] of [
      ['/v1/messages/count_tokens', 'claude-wire-model', 'auxiliary'],
      ['/v1/messages', 'invalid-wire-model', 'inference'],
    ]) {
      const failed = await postJson({ port: proxy.port,
        pathname: `/claude-proxy/claude-local/session-claude${pathname}`,
        body: { model, messages: [], stream: false },
      });
      assert.equal(failed.status, 404);
      const outcome = usageObserved.at(-1).proxyOutcome;
      assert.equal(outcome.requestKind, requestKind);
      assert.equal(outcome.termination, 'upstream_http_error');
      assert.equal(outcome.httpStatus, 404, 'real upstream HTTP failures remain observable');
      const failure = attempts.proxyFailure(bindings.claude);
      if (requestKind === 'auxiliary') assert.equal(failure, null, 'auxiliary 404 cannot fail the model turn');
      else assert.equal(failure.httpStatus, 404, 'model 404 must still fail the turn');
    }

    assert.equal(fs.existsSync(forbiddenDefaultHome), false);
    assert.equal(fs.existsSync(runtime.embeddingPaths.cprPaths.runDir), true);
    assert.equal(fs.existsSync(codexHomesDir), true);
    assert.equal(path.dirname(codexHomesDir), temp);
  } finally {
    if (proxy) await closeLocal(proxy.server);
    if (codexMount?.codex?.close) await codexMount.codex.close();
    if (upstream) await closeLocal(upstream.server);
    if (oldCprHome === undefined) delete process.env.CPR_HOME;
    else process.env.CPR_HOME = oldCprHome;
    fs.rmSync(temp, { recursive: true, force: true });
  }
});

test('installed CPR 0.3+ negotiates the production API and required capabilities', (t) => {
  const router = require('cli-provider-router');
  const packageVersion = require('cli-provider-router/package.json').version;
  const routerApiVersion = String(router.API_VERSION || '');
  const routerApiMajor = Number.parseInt(routerApiVersion.split('.')[0], 10);
  const isLegacyRouter = /^0\.2(?:\.|$)/.test(packageVersion) || routerApiMajor === 0;
  if (isLegacyRouter) {
    assert.throws(
      () => createProviderRouterRuntime({ mode: 'cpr', providers: fakeProviders(), router, ...HOST }),
      error => error.code === 'CPR_LEGACY_ONLY',
    );
    if (process.env.MULTICC_REQUIRE_CPR_V1 === '1') {
      assert.fail(`installed CPR ${packageVersion} (API ${routerApiVersion || 'missing'}) does not satisfy the production CPR v1 gate`);
    }
    t.skip(`installed CPR ${packageVersion} (API ${routerApiVersion || 'missing'}) is explicitly blocked; rerun with MULTICC_REQUIRE_CPR_V1=1 after upgrading`);
    return;
  }

  assert.match(packageVersion, /^0\.(?:[3-9]|\d{2,})\./);
  assert.equal(routerApiMajor, 1, `CPR ${packageVersion} must expose API major 1, received ${routerApiVersion || 'missing'}`);
  const runtime = createProviderRouterRuntime({
    mode: 'cpr', providers: fakeProviders(), router, ...HOST,
  });
  assert.equal(runtime.mode, 'cpr');
  // CPR advertises backward-compatible minor bumps (API now 1.4.0, providerStore
  // capability 1.1) as it grows: 1.1.0 added the dangling-subagent fail-open,
  // 1.2.0 added the metadata-only onActivity liveness callback, 1.3.0 added the
  // local request hooks (both a new `activityEvents`-style capability —
  // `requestHooks`, not in REQUIRED_CAPABILITIES so it is not negotiated here —
  // and a `protocolProxy` bump), 1.4.0 added the optional `upstreamAgent` egress
  // hook (also not negotiated; see routerSupports). The port gate only requires
  // API major 1 and the required capability majors (asserted above via routerApiMajor), so the
  // runtime stays compatible; we pin the exact advertised values so a future
  // MAJOR bump — which would be breaking — still trips this test.
  assert.equal(runtime.routerApiVersion, '1.4.0');
  assert.deepEqual(runtime.routerCapabilities, {
    providerStore: '1.1',
    spawnEnvironment: '1.0',
    protocolProxy: '1.1',
    agentRouting: '1.0',
    normalizedUsage: '1.0',
  });
  // Optional capabilities are visible through routerSupports even though the
  // port does not negotiate them: the dedicated-egress wiring fails closed on it.
  assert.equal(runtime.routerSupports('upstreamAgent'), true);
  assert.equal(runtime.routerSupports('noSuchCapability'), false);
});

test('legacy CPR 0.2 proxy usage enters the standardized UsageObserved callback', () => {
  const calls = [];
  const router = fakeRouter(calls, { API_VERSION: '0.2.0' });
  delete router.normalizeUsageEvent;
  const runtime = createProviderRouterRuntime({ providers: fakeProviders(), router, now: () => 1_750_000_000_000, ...HOST });
  const observed = [];
  runtime.mountProtocolProxies({ use() {} }, {
    protocols: ['claude'],
    onUsageObserved: event => observed.push(event),
  });
  const mounted = calls.find(call => call.method === 'mountClaudeProxy').options;
  assert.equal(mounted.onUsageEvent, undefined);
  assert.equal(typeof mounted.onUsage, 'function');
  mounted.onUsage({
    sessionId: 's1', role: 'sub', providerId: 'p1', providerName: 'Provider One', model: 'm1',
    usage: { inputTokens: 5, outputTokens: 2, cacheRead: 1, cacheWrite: 0 },
  });
  assert.equal(observed.length, 1);
  assert.match(observed[0].eventId, /^uo_[a-f0-9]{32}$/);
  assert.equal(observed[0].coverage, 'observed');
  assert.equal(observed[0].source, 'exact');
  assert.equal(observed[0].roleKind, 'sub');
  assert.equal(observed[0].agentRole, 'default');
  assert.equal(observed[0].routeName, 'default');
  assert.deepEqual(observed[0].tokens, { input: 5, output: 2, cacheRead: 1, cacheWrite: 0, total: 7 });
});

test('cpr runtime fails closed on API major, capability and host path mismatches', () => {
  const providers = fakeProviders();
  assert.throws(
    () => createProviderRouterRuntime({ mode: 'cpr', providers, router: fakeRouter([], { API_VERSION: '2.0.0' }), ...HOST }),
    error => error.code === 'CPR_API_MAJOR_MISMATCH',
  );
  const missing = capabilitySet();
  delete missing.protocolProxy;
  assert.throws(
    () => createProviderRouterRuntime({ mode: 'cpr', providers, router: fakeRouter([], { CAPABILITIES: missing }), ...HOST }),
    error => error.code === 'CPR_CAPABILITY_MISSING',
  );
  assert.throws(
    () => createProviderRouterRuntime({ mode: 'cpr', providers, router: fakeRouter(), dataRoot: 'relative', codexHomesDir: HOST.codexHomesDir }),
    error => error.code === 'CPR_HOST_PATHS_REQUIRED',
  );
});

test('host embedding uses explicit MultiCC paths without reading CPR_HOME or creating it', () => {
  const temp = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-router-paths-'));
  const defaultCprHome = path.join(temp, 'must-not-exist');
  const old = process.env.CPR_HOME;
  process.env.CPR_HOME = defaultCprHome;
  try {
    const embedding = createHostEmbeddingPaths({
      dataRoot: temp,
      codexHomesDir: path.join(temp, 'multicc-codex-homes'),
    });
    assert.equal(embedding.cprPaths.home, path.join(temp, '.provider-router-host'));
    assert.equal(embedding.codexHomesDir, path.join(temp, 'multicc-codex-homes'));
    assert.equal(fs.existsSync(embedding.cprPaths.home), false);
    assert.equal(fs.existsSync(defaultCprHome), false);
  } finally {
    if (old === undefined) delete process.env.CPR_HOME;
    else process.env.CPR_HOME = old;
    fs.rmSync(temp, { recursive: true, force: true });
  }
});

test('cpr receives a narrow binding, explicit CODEX_HOME and no takeover surface', () => {
  const calls = [];
  let takeoverTouched = false;
  const router = new Proxy(fakeRouter(calls), {
    get(target, property, receiver) {
      if (/takeover|restore/i.test(String(property))) {
        takeoverTouched = true;
        throw new Error('management API must not be reached');
      }
      return Reflect.get(target, property, receiver);
    },
  });
  const runtime = createProviderRouterRuntime({ mode: 'cpr', providers: fakeProviders(), router, ...HOST });
  const result = runtime.resolveSpawnEnv({
    id: 's1', cli: 'codex', provider: 'p1', model: 'm1',
    label: 'must-not-cross', authToken: 'must-not-cross', worktreePath: '/secret',
  });
  assert.equal(result.env.CODEX_HOME, '/multicc/codex-homes/p1');
  const input = calls.find(call => call.method === 'cprResolveSpawnEnv').input;
  assert.equal('sessionId' in input, false);
  assert.equal('label' in input, false);
  assert.equal('authToken' in input, false);
  assert.equal(input.codexHomesDir, '/multicc/codex-homes');
  assert.equal(takeoverTouched, false);
  assert.equal(runtime.takeover, undefined);
  assert.equal(runtime.restore, undefined);
  assert.equal(Object.keys(runtime).some(key => /takeover|restore/i.test(key)), false);
});

test('shadow compares only summary/model/spawn, returns legacy, redacts diffs and never double-mounts', () => {
  const providerCalls = [];
  const routerCalls = [];
  const reports = [];
  const runtime = createProviderRouterRuntime({
    mode: 'shadow',
    providers: fakeProviders(providerCalls),
    router: fakeRouter(routerCalls),
    onShadowDiff: report => reports.push(report),
    ...HOST,
  });
  const session = { id: 'shadow-1', cli: 'codex', provider: 'p1', authToken: 'session-secret' };
  assert.equal(runtime.resolveSpawnEnv(session).env.CODEX_HOME, '/multicc/codex-homes/p1');
  assert.equal(runtime.resolveSessionWireModel('m1'), 'legacy:m1');
  assert.equal(runtime.getProviderSummary('codex', 'p1').name, 'Provider One');
  runtime.buildChildEnv({ KEEP: '1' }, session, { EXTRA: '1' });

  const event = runtime.normalizeUsageObserved({
    occurredAt: 1_750_000_000_000,
    sessionId: 'shadow-1', providerId: 'p1', roleKind: 'main', routeName: 'main',
    source: 'exact', coverage: 'observed', status: 'success', protocol: 'openai-responses',
    tokens: { input: 1, output: 2 },
  });
  assert.equal(event.tokens.total, 3);
  runtime.mountProtocolProxies({ use() {} }, { protocols: ['claude'] });

  assert.deepEqual(reports.map(report => report.operation), [
    'resolveSpawn', 'resolveWireModel', 'providerSummary',
  ]);
  assert.equal(JSON.stringify(reports).includes('summary-secret'), false);
  assert.equal(JSON.stringify(reports).includes('provider-secret'), false);
  assert.equal(routerCalls.some(call => call.method === 'cprBuildChildEnv'), false);
  assert.equal(routerCalls.some(call => call.method === 'cprNormalizeUsageEvent'), false);
  assert.equal(routerCalls.filter(call => call.method === 'mountClaudeProxy').length, 1);
  assert.equal(routerCalls.some(call => call.method === 'mountCodexProxy'), false);
  const mount = routerCalls.find(call => call.method === 'mountClaudeProxy');
  assert.equal(mount.options.paths.home, '/multicc/data/.provider-router-host');
  assert.equal(mount.options.cprHome, '/multicc/data/.provider-router-host');
});

test('server is a thin runtime consumer and keeps CC-Switch import read-only', () => {
  const server = fs.readFileSync(path.join(__dirname, '..', 'server.js'), 'utf8');
  const providerRoutes = fs.readFileSync(
    path.join(__dirname, '..', 'native', 'addon', 'src', 'provider_management.rs'),
    'utf8',
  );
  const providersHost = fs.readFileSync(
    path.join(__dirname, '..', 'native', 'addon', 'src', 'providers_host_routes.rs'),
    'utf8',
  ) + fs.readFileSync(path.join(__dirname, '..', 'native', 'addon', 'src', 'providers_host_routes', 'mutations.rs'), 'utf8');
  assert.equal(/require\(['"]cli-provider-router['"]\)/.test(server), false);
  assert.match(server, /providerRouterRuntime\.mountProtocolProxies/);
  assert.match(server, /onShadowDiff: getNative\(\)\.createProviderShadowRecorder\(metrics, logger\)/);
  assert.match(server, /onTransportRotate: getNative\(\)\.hostProviderDispatcherRotation\(\{ metrics, logger \}\)/);
  const { hostProviderDispatcherRotation } = require('../src/native/binding').getNative();
  const events = [];
  const rotate = hostProviderDispatcherRotation({
    metrics: { inc: name => events.push(name) },
    logger: { warn: (name, event) => events.push([name, event]) },
  });
  const rotation = { provider: 'provider-a' };
  rotate(rotation);
  assert.deepEqual(events, ['multicc_provider_dispatcher_rotations_total', ['provider_dispatcher_rotated', rotation]]);
  // Shutdown of the mounted Codex protocol proxy is owned by the Rust server
  // host (startup.rs closeCodex), reached through the codexProxyMounts port.
  const serverHost = fs.readFileSync(
    path.join(__dirname, '..', 'native', 'addon', 'src', 'server_host', 'startup.rs'),
    'utf8',
  );
  assert.match(serverHost, /\("closeCodex", \|p, _\| \{[\s\S]{0,160}c"codexProxyMounts"\)\?\.get\(c"codex"\)\?[\s\S]{0,200}close\.call\(mount, &\[\]\)/);
  // 出口是线路级选项：Claude 与 Codex 两条协议代理必须共用同一个解析器。
  assert.match(server, /codexProxy:\s*\{\s*resolveUpstreamAgent:\s*claudeEgressResolver\.resolveUpstreamAgent\s*\}/);
  assert.equal(server.includes('installProviderFetchPolicy'), false);
  assert.match(server, /getNative\(\)\.hostReportProviderRouter\(\{ runtime: providerRouterRuntime, logger \}\)/);
  const { hostReportProviderRouter } = require('../src/native/binding').getNative();
  const capabilities = { relay: true };
  for (const raw of [undefined, capabilities]) {
    const runtime = { mode: 'legacy', apiVersion: '1', routerApiVersion: '2', routerCapabilities: raw };
    const trace = [];
    const logger = { info(event, value) { trace.push([this, event, value]); } };
    hostReportProviderRouter({ runtime, logger });
    assert.deepEqual(trace, [[logger, 'provider_router_runtime', {
      mode: 'legacy', portApiVersion: '1', routerApiVersion: '2', capabilities: raw || {},
    }]]);
    if (raw) assert.equal(trace[0][2].capabilities, raw);
  }
  assert.match(server, /createProviderRoutes\(/);
  // The provider CRUD/probe/reassign/relay routes are owned by the Rust front
  // door; Node mounts only the host port plus the streamed speed test.
  assert.equal(/mountCatalogRoutes/.test(server), false);
  assert.match(server, /mountTokenUsageHostRoute\(app, \{ tracker: roleTokenTracker/);
  assert.match(server, /providerRoutes\.mountManagementRoutes\(app\)/);
  assert.ok(server.indexOf('mountTokenUsageHostRoute(app, {')
    < server.indexOf('providerRoutes.mountManagementRoutes(app)'));
  assert.match(providersHost, /call\(providers\(s\)\?, c"importFromCcSwitch", &\[\]\)/);
  assert.match(providersHost, /call\(ports\(s\)\?, c"detachProviderReferences", &\[options\]\)/);
  assert.match(providersHost, /call\(\s*providers\(s\)\?,\s*c"deleteProvider",/);
  assert.equal(/res\.status\(409\)/.test(providerRoutes), false);
  for (const source of [server, providerRoutes, providersHost]) {
    assert.equal(/providerRouterRuntime\.[A-Za-z]*(?:takeover|restore)/i.test(source), false);
  }
});


test('Pi keeps local configuration outside CPR unknown-CLI materialization', () => {
  for (const mode of ['legacy', 'shadow', 'cpr']) {
    const calls = [];
    const runtime = createProviderRouterRuntime({ mode, providers: fakeProviders(calls), router: fakeRouter(calls), ...HOST });
    const session = { id: 'pi-session', cli: 'pi', model: 'provider/model' };
    assert.deepEqual(runtime.resolveSpawnEnv(session).env, {});
    assert.deepEqual(runtime.buildChildEnv({ PI_CODING_AGENT_DIR: '/pi-config' }, session, { EXTRA: 'yes' }).env,
      { PI_CODING_AGENT_DIR: '/pi-config', EXTRA: 'yes' });
    assert.equal(calls.some(call => call.method === 'cprResolveSpawnEnv' || call.method === 'cprBuildChildEnv'), false);
    assert.equal(calls.filter(call => call.method === 'legacyResolveSpawnEnv').length, 1);
  }
});

test('managed child env declares the proxy for codex and pins the loopback bypass', () => {
  const snapshot = {
    HTTP_PROXY: 'http://127.0.0.1:7897', HTTPS_PROXY: 'http://127.0.0.1:7897',
    NO_PROXY: 'localhost,127.0.0.1,::1,[::1]',
  };
  const runtime = createProviderRouterRuntime({
    mode: 'legacy', providers: fakeProviders(), childProxyEnv: () => snapshot, ...HOST,
  });
  // No proxy vars anywhere + a discovered proxy → declare it so reqwest's env
  // path (which honors NO_PROXY) wins over the macOS system proxy it reads.
  const child = runtime.buildChildEnv({ PATH: '/bin' }, { id: 's1', cli: 'codex', provider: 'p1' });
  assert.strictEqual(child.env.http_proxy, 'http://127.0.0.1:7897');
  assert.strictEqual(child.env.HTTPS_PROXY, 'http://127.0.0.1:7897');
  assert.ok(child.env.no_proxy.includes('127.0.0.1'));
  assert.strictEqual(child.env.no_proxy, child.env.NO_PROXY);
  const term = runtime.resolveSpawnEnv({ id: 's1t', cli: 'codex', provider: 'p1' });
  assert.strictEqual(term.env.https_proxy, 'http://127.0.0.1:7897');
  // Non-codex children keep the previous behavior entirely.
  const claude = runtime.buildChildEnv({ PATH: '/bin' }, { id: 's2', cli: 'claude', provider: 'p1' });
  assert.strictEqual(claude.env.http_proxy, undefined);
  assert.strictEqual(claude.env.no_proxy, undefined);
  // No discovered proxy → nothing to declare.
  const cold = createProviderRouterRuntime({
    mode: 'legacy', providers: fakeProviders(), childProxyEnv: () => null, ...HOST,
  });
  const untouched = cold.buildChildEnv({ PATH: '/bin' }, { id: 's3', cli: 'codex', provider: 'p1' });
  assert.strictEqual(untouched.env.http_proxy, undefined);
  assert.strictEqual(untouched.env.no_proxy, undefined);
  // Shell-exported proxy vars win; only the loopback bypass is merged in.
  const inherited = runtime.buildChildEnv({ HTTP_PROXY: 'http://shell:1' }, { id: 's4', cli: 'codex', provider: 'p1' });
  assert.strictEqual(inherited.env.HTTP_PROXY, 'http://shell:1');
  assert.strictEqual(inherited.env.https_proxy, undefined);
  assert.ok(inherited.env.no_proxy.includes('127.0.0.1'));
});

// The local loopback proxy hop (127.0.0.1 /claude-proxy|/codex-proxy) is the
// only place a system proxy could hijack a managed child's model traffic, so
// the set of lanes allowed onto it must stay explicit. Non-managed lanes
// (kimi/dsh/zcode/opencode/grok/qoder/...) dial their provider's external
// endpoint directly and must never receive a loopback endpoint from us.
test('managed loopback routing stays bound to the claude/codex lane families', () => {
  const fs = require('node:fs');
  const path = require('node:path');
  const { SUPPORTED_CHAT_CLIS } = require('../src/native/binding').cliSwitchState;
  const managed = ['claude', 'claude-exp', 'codex', 'codex-exp'];
  for (const cli of managed) assert.ok(SUPPORTED_CHAT_CLIS.includes(cli), cli);
  const source = fs.readFileSync(path.join(__dirname, '../native/addon/src/turn_engine/process_runner.rs'), 'utf8');
  for (const [cli, operation] of [['claude', 'applyClaudeProxyEnv'], ['codex', 'codexProxyConfigRequired']]) {
    const gate = 'if rec.get(c"cli")?.is_string("' + cli + '")? || rec.get(c"cli")?.is_string("' + cli + '-exp")? {';
    const start = source.indexOf(gate);
    const end = source.indexOf('\n    }', start);
    assert.ok(start >= 0 && end > start, cli);
    const call = 'c"' + operation + '"';
    assert.ok(source.slice(start, end).includes(call), operation);
    assert.equal(source.split(call).length - 1, 1, operation);
  }
  // Behavioural spot check on the dsh lane (pure env, no filesystem): its
  // endpoint stays the provider's external URL and no loopback leaks in.
  // kimi/grok builders write real session homes on disk, so they stay
  // source-gated above instead of being driven here.
  const providers = require('../src/native/binding').providersHost;
  const dsh = providers.buildDshRoute({
    name: 'dsh-relay',
    settingsConfig: JSON.stringify({ env: { ANTHROPIC_AUTH_TOKEN: 'k', ANTHROPIC_BASE_URL: 'https://api.example.com' } }),
  }, { id: 'sess', model: 'glm-4.6' });
  assert.equal(dsh.env.DEEPSEEK_BASE_URL, 'https://api.example.com');
  assert.equal('ANTHROPIC_BASE_URL' in dsh.env, false);
  assert.equal(JSON.stringify(dsh.env).includes('127.0.0.1'), false);
});

// agy 的账号是 `$HOME/.gemini` 的一份拷贝，切换账号必须落到每一次 spawn：
// 终端走 resolveSpawnEnv，chat 子进程走 buildChildEnv，两条都得带上 HOME。
test('a pinned agy account rides on both spawn paths and never leaks without one', () => {
  const temp = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-agy-pin-'));
  const oldHome = process.env.HOME;
  process.env.HOME = temp;
  try {
    const runtime = createProviderRouterRuntime({ providers: fakeProviders(), ...HOST });
    const id = '0123456789abcdef';
    const secondId = 'fedcba9876543210';
    // 直接按 Rust 的磁盘布局造状态：账号存储只有 native/core 一份。
    const root = path.join(temp, '.multicc', 'official-accounts', 'agy');
    const accountDir = path.join(root, `${id}.home`);
    const secondDir = path.join(root, `${secondId}.home`);
    fs.mkdirSync(root, { recursive: true });
    fs.writeFileSync(path.join(root, `${id}.json`), JSON.stringify({ id, label: '工作', createdAt: 1, source: 'create' }));
    fs.mkdirSync(accountDir, { recursive: true });
    fs.writeFileSync(path.join(root, `${secondId}.json`), JSON.stringify({ id: secondId, label: '备用', createdAt: 2, source: 'create' }));
    fs.mkdirSync(secondDir, { recursive: true });

    assert.equal('HOME' in runtime.resolveSpawnEnv({ id: 's1', cli: 'agy' }).env, false,
      'no pin means the machine login — the adapter leaves HOME untouched');
    assert.equal('HOME' in runtime.buildChildEnv({ KEEP: '1' }, { id: 's1', cli: 'agy' }).env, false);

    // Per-session binding picks its own account even without a global active pin.
    const boundSession = { id: 's-bound', cli: 'agy', cliAccounts: { agy: secondId } };
    assert.equal(runtime.createBinding(boundSession).accountId, secondId);
    assert.equal(runtime.resolveSpawnEnv(boundSession).env.HOME, secondDir);
    assert.equal(runtime.buildChildEnv({ KEEP: '1' }, boundSession).env.HOME, secondDir);

    fs.writeFileSync(path.join(root, 'active.json'), JSON.stringify({ id }));
    const term = runtime.resolveSpawnEnv({ id: 's1', cli: 'agy' });
    assert.equal(term.env.HOME, accountDir);
    const chat = runtime.buildChildEnv({ KEEP: '1' }, { id: 's1', cli: 'agy' });
    assert.equal(chat.env.HOME, accountDir);
    assert.equal(chat.env.KEEP, '1', 'the pin merges over, it does not replace the env');

    // Explicit binding overrides global active; explicit null override falls back to global active.
    assert.equal(runtime.resolveSpawnEnv(boundSession).env.HOME, secondDir);
    assert.equal(runtime.buildChildEnv({ KEEP: '1' }, boundSession).env.HOME, secondDir);
    assert.equal(runtime.resolveSpawnEnv(boundSession, { accountId: null }).env.HOME, accountDir);

    // A missing bound account fails closed instead of silently billing the global or local login.
    const missingSession = { id: 's-missing', cli: 'agy', cliAccounts: { agy: 'ffffffffffffffff' } };
    assert.throws(() => runtime.resolveSpawnEnv(missingSession), error => error.code === 'AGY_ACCOUNT_MISSING');
    assert.throws(() => runtime.buildChildEnv({}, missingSession), error => error.code === 'AGY_ACCOUNT_MISSING');

    assert.equal('HOME' in runtime.resolveSpawnEnv({ id: 's2', cli: 'claude' }).env, false,
      'other lanes never get the agy pin');
  } finally {
    process.env.HOME = oldHome;
    fs.rmSync(temp, { recursive: true, force: true });
  }
});

test('shadow recorder preserves metric order, limits paths and selects safe log fields', () => {
  const counts = [];
  const events = [];
  const record = require('../src/native/binding').getNative().createProviderShadowRecorder(
    { inc: key => counts.push(key) },
    { info: (...args) => events.push(['info', ...args]), warn: (...args) => events.push(['warn', ...args]) },
  );
  const differences = Array.from({ length: 105 }, (_, index) => ({ path: index, value: 'omit-value' }));
  const binding = { sessionId: 's', providerId: 'p', privateField: 'omit-binding' };
  record({ operation: 'resolveSpawn', equal: false, differences, binding });
  record({ equal: true });
  record({ equal: false, error: { code: 'FAILED', message: 'omit-message' } });
  assert.deepEqual(counts, [
    'multicc_provider_router_shadow_comparisons_total', 'multicc_provider_router_shadow_differences_total',
    'multicc_provider_router_shadow_comparisons_total',
    'multicc_provider_router_shadow_comparisons_total', 'multicc_provider_router_shadow_errors_total',
  ]);
  const expectedPaths = Array.from({ length: 100 }, (_, index) => String(index + 1));
  assert.deepEqual(events, [
    ['warn', 'provider_router_shadow_difference', {
      operation: 'resolveSpawn', equal: false, differenceCount: 104, differencePaths: expectedPaths,
      binding: { sessionId: 's', cli: undefined, providerId: 'p', roleKind: undefined, agentRole: undefined, routeName: undefined }, error: null,
    }],
    ['info', 'provider_router_shadow_comparison', {
      operation: 'unknown', equal: true, differenceCount: 0, differencePaths: [], binding: null, error: null,
    }],
    ['warn', 'provider_router_shadow_error', {
      operation: 'unknown', equal: false, differenceCount: 0, differencePaths: [], binding: null,
      error: { code: 'FAILED', message: 'CPR shadow evaluation failed' },
    }],
  ]);
});

test('shadow recorder forwards the original synchronous exception after earlier metrics', () => {
  const counts = [];
  const thrown = {};
  const record = require('../src/native/binding').getNative().createProviderShadowRecorder(
    { inc: key => counts.push(key) }, { warn: () => assert.fail('unexpected warning') },
  );
  assert.throws(() => record({ equal: false, get differences() { throw thrown; } }), error => error === thrown);
  assert.deepEqual(counts, ['multicc_provider_router_shadow_comparisons_total', 'multicc_provider_router_shadow_differences_total']);
});

test('第22批所有原有导出可用，冻结基线与迁移前十个源文件逐字节一致', () => {
  const { createHash } = require('node:crypto');
  const fixture = './helpers/frozen-runtime-batch22';
  const manifest = require(fixture + '/manifest.json');
  const { load } = require(fixture + '/load');
  const binding = require('../src/native/binding');
  const ports = { routerRuntime: 'providerRouterRuntime', routerPort: 'providerRouterPort',
    oauthRecovery: 'providerOAuthRecovery', proxyGuard: 'providerProxyGuard', stallWatch: 'providerStallWatch',
    keyAccounts: 'cliKeyAccounts', rustCpr: 'rustCpr', sessionPolicy: 'sessionPolicy', cliSwitch: 'cliSwitch', sessionProbe: 'sessionProbe' };
  assert.equal(Object.keys(manifest.sources).length, 10);
  for (const [file, hash] of Object.entries(manifest.sources)) {
    assert.equal(createHash('sha256').update(fs.readFileSync(path.join(__dirname, fixture, file))).digest('hex'), hash);
    const name = manifest.apis[file], actual = binding[ports[name]], original = load(name);
    for (const [key, value] of Object.entries(original)) {
      assert.equal(typeof actual[key], typeof value, name + '.' + key);
      if (typeof value === 'function') assert.equal(actual[key].length, value.length, name + '.' + key);
    }
  }
});

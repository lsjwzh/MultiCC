'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const { EventEmitter } = require('node:events');
const { createCodexProxyTrace } = require('../src/native/binding').codexProxyTrace;
const {
  REQUIRED_CAPABILITIES,
  createProviderRouterPort,
} = require('../src/native/binding').providerRouterPort;
const { createProviderBinding } = require('../src/native/binding').providerBinding;

const HOST_PATHS = Object.freeze({
  cprPaths: Object.freeze({
    home: '/host/explicit/cpr-home',
    dataDir: '/host/explicit/cpr-home/data',
    capturesDir: '/host/explicit/cpr-home/captures',
    codexHomesDir: '/router/default/must-not-be-used',
  }),
  codexHomesDir: '/host/explicit/multicc-codex-homes',
});

function capabilities(overrides = {}) {
  return Object.fromEntries(
    Object.keys(REQUIRED_CAPABILITIES).map(name => [name, '1.0']).concat(Object.entries(overrides)),
  );
}

function fakeStore() {
  const provider = {
    id: 'provider-1', appType: 'codex', name: 'Provider One',
    baseUrl: 'https://user:password@example.test/v1?token=query-secret',
    model: 'model-1', models: 'model-1', authToken: 'store-secret-token',
    settingsConfig: JSON.stringify({ auth: { OPENAI_API_KEY: 'nested-secret' } }),
  };
  return {
    getProvider: () => provider,
    getProviderSummary: () => provider,
  };
}

function fakeRouter(options = {}) {
  const calls = options.calls || [];
  const router = {
    API_VERSION: options.version || '1.4.2',
    CAPABILITIES: options.capabilities || {
      ...capabilities(),
      ccSwitchTakeover: '1.0',
      directCliTakeover: '1.0',
      takeoverLifecycle: '1.0',
    },
    resolveSpawnEnv(input) {
      calls.push({ method: 'resolveSpawnEnv', input });
      return {
        env: {
          CODEX_HOME: path.join(input.codexHomesDir, input.providerId || 'default'),
          ANTHROPIC_AUTH_TOKEN: 'cpr-shadow-secret',
        },
        providerName: 'CPR Provider',
      };
    },
    buildChildEnv(base, input, extra) {
      calls.push({ method: 'buildChildEnv', input });
      return {
        env: {
          ...base,
          ...extra,
          CODEX_HOME: path.join(input.codexHomesDir, input.providerId || 'default'),
          ANTHROPIC_AUTH_TOKEN: 'cpr-shadow-secret',
        },
      };
    },
    resolveSessionWireModel(model) { return `cpr:${model}`; },
    normalizeUsageEvent(event) { return event; },
    mountClaudeProxy(app, mountOptions) { calls.push({ method: 'mountClaudeProxy', mountOptions }); return 'cpr-claude'; },
    mountCodexProxy(app, mountOptions) { calls.push({ method: 'mountCodexProxy', mountOptions }); return 'cpr-codex'; },
  };
  return router;
}

function fakeLegacy(calls = []) {
  return {
    resolveSpawnEnv(binding) {
      calls.push({ method: 'resolveSpawnEnv', binding });
      return { env: { CODEX_HOME: '/legacy/codex-home', ANTHROPIC_AUTH_TOKEN: 'legacy-shadow-secret' } };
    },
    buildChildEnv(base, binding, extra) {
      calls.push({ method: 'buildChildEnv', binding });
      return { env: { ...base, ...extra, CODEX_HOME: '/legacy/codex-home', ANTHROPIC_AUTH_TOKEN: 'legacy-shadow-secret' } };
    },
    resolveSessionWireModel(model) { return `legacy:${model}`; },
    getProvider: () => fakeStore().getProvider(),
    getProviderSummary: () => fakeStore().getProviderSummary(),
    normalizeUsageEvent: event => event,
    mountClaudeProxy(app, mountOptions) { calls.push({ method: 'mountClaudeProxy', mountOptions }); return 'legacy-claude'; },
    mountCodexProxy(app, mountOptions) { calls.push({ method: 'mountCodexProxy', mountOptions }); return 'legacy-codex'; },
  };
}

function createCprPort(router, overrides = {}) {
  return createProviderRouterPort({
    mode: 'cpr',
    router,
    providerStore: fakeStore(),
    embeddingPaths: HOST_PATHS,
    ...overrides,
  });
}

test('CPR API major and required capabilities fail closed', () => {
  assert.throws(
    () => createCprPort(fakeRouter({ version: '2.0.0' })),
    error => error.code === 'CPR_API_MAJOR_MISMATCH',
  );

  const missing = capabilities();
  delete missing.normalizedUsage;
  assert.throws(
    () => createCprPort(fakeRouter({ capabilities: missing })),
    error => error.code === 'CPR_CAPABILITY_MISSING',
  );

  assert.throws(
    () => createCprPort(fakeRouter({ capabilities: capabilities({ protocolProxy: '2.0' }) })),
    error => error.code === 'CPR_CAPABILITY_INCOMPATIBLE',
  );
  assert.throws(
    () => createCprPort(fakeRouter({ capabilities: capabilities() }), { embeddingPaths: null }),
    error => error.code === 'CPR_PATHS_REQUIRED',
  );
});

test('0.2 compatibility is accepted only by legacy mode', () => {
  const oldRouter = fakeRouter({ version: '0.2.0' });
  const legacy = fakeLegacy();
  const port = createProviderRouterPort({ mode: 'legacy', legacy, router: oldRouter });
  assert.equal(port.mode, 'legacy');
  assert.throws(
    () => createCprPort(oldRouter),
    error => error.code === 'CPR_LEGACY_ONLY',
  );
  assert.throws(
    () => createProviderRouterPort({
      mode: 'shadow', legacy, router: oldRouter,
      providerStore: fakeStore(), embeddingPaths: HOST_PATHS,
    }),
    error => error.code === 'CPR_LEGACY_ONLY',
  );
});

test('CPR receives only narrow binding fields and explicit host CODEX_HOME paths', () => {
  const calls = [];
  const router = fakeRouter({ calls });
  const port = createCprPort(router);
  const binding = createProviderBinding({
    sessionId: 'session-1', cli: 'codex', providerId: 'provider-1', model: 'model-1',
  });
  const result = port.resolveSpawn(binding);
  assert.equal(result.env.CODEX_HOME, '/host/explicit/multicc-codex-homes/provider-1');
  const input = calls[0].input;
  assert.deepEqual(Object.keys(input).sort(), [
    'cli', 'codexHomesDir', 'cprHome', 'model', 'paths', 'providerId', 'store',
  ]);
  assert.equal(input.paths.home, '/host/explicit/cpr-home');
  assert.equal(input.codexHomesDir, '/host/explicit/multicc-codex-homes');
  assert.equal('sessionId' in input, false);
  assert.equal('authToken' in input, false);
  assert.equal('label' in input, false);
});

test('shadow returns legacy behavior and emits only redacted diffs', () => {
  const reports = [];
  const legacyCalls = [];
  const port = createProviderRouterPort({
    mode: 'shadow',
    legacy: fakeLegacy(legacyCalls),
    router: fakeRouter(),
    providerStore: fakeStore(),
    embeddingPaths: HOST_PATHS,
    onShadowDiff: report => reports.push(report),
  });
  const binding = createProviderBinding({
    sessionId: 'session-shadow', cli: 'codex', providerId: 'provider-1',
  });
  const result = port.resolveSpawn(binding);
  assert.equal(result.env.CODEX_HOME, '/legacy/codex-home');
  assert.equal(legacyCalls[0].binding.id, 'session-shadow');
  assert.equal('worktreePath' in legacyCalls[0].binding, false);
  assert.equal(reports.length, 1);
  assert.equal(reports[0].equal, false);
  const serialized = JSON.stringify(reports[0]);
  for (const secret of ['legacy-shadow-secret', 'cpr-shadow-secret', 'store-secret-token', 'nested-secret']) {
    assert.equal(serialized.includes(secret), false, `shadow diagnostics leaked ${secret}`);
  }
  assert.match(serialized, /REDACTED/);
});

test('shadow backend errors never expose the raw CPR error message', () => {
  const reports = [];
  const router = fakeRouter();
  router.resolveSpawnEnv = () => {
    const error = new Error('upstream rejected token=cpr-error-secret');
    error.code = 'UPSTREAM_REJECTED';
    throw error;
  };
  const port = createProviderRouterPort({
    mode: 'shadow', legacy: fakeLegacy(), router,
    providerStore: fakeStore(), embeddingPaths: HOST_PATHS,
    onShadowDiff: report => reports.push(report),
  });
  port.resolveSpawn(createProviderBinding({
    sessionId: 'session-error', cli: 'codex', providerId: 'provider-1',
  }));
  const serialized = JSON.stringify(reports[0]);
  assert.equal(serialized.includes('cpr-error-secret'), false);
  assert.equal(reports[0].error.message, 'CPR shadow evaluation failed');
  assert.equal(reports[0].error.code, 'UPSTREAM_REJECTED');
});

test('provider summaries and port surface do not expose credentials or takeover', () => {
  let takeoverTouched = false;
  const router = new Proxy(fakeRouter(), {
    get(target, property, receiver) {
      if (/takeover/i.test(String(property))) {
        takeoverTouched = true;
        throw new Error('takeover must be unreachable');
      }
      return Reflect.get(target, property, receiver);
    },
  });
  const port = createCprPort(router);
  const summary = port.providerSummary('codex', 'provider-1');
  const serialized = JSON.stringify(summary);
  for (const secret of ['password', 'query-secret', 'store-secret-token', 'nested-secret']) {
    assert.equal(serialized.includes(secret), false, `provider summary leaked ${secret}`);
  }
  assert.equal(summary.hasToken, true);
  assert.equal(summary.modelOptions[0], 'model-1');
  assert.equal(takeoverTouched, false);
  assert.equal(port.ccSwitchTakeover, undefined);
  assert.equal(port.directCliTakeover, undefined);
  assert.equal(port.takeover, undefined);
  assert.equal(Object.keys(port).some(key => /takeover|restore/i.test(key)), false);
  assert.equal(Object.keys(port.routerCapabilities).some(key => /takeover|restore/i.test(key)), false);

  port.resolveSpawn(createProviderBinding({
    sessionId: 'session-2', cli: 'codex', providerId: 'provider-1',
  }));
  assert.equal(takeoverTouched, false);
});

test('shadow mounts only legacy protocol proxies, never CPR management APIs', () => {
  const legacyCalls = [];
  const routerCalls = [];
  const port = createProviderRouterPort({
    mode: 'shadow', legacy: fakeLegacy(legacyCalls), router: fakeRouter({ calls: routerCalls }),
    providerStore: fakeStore(), embeddingPaths: HOST_PATHS,
  });
  const mounted = port.mountProtocolProxies({ use() {} });
  assert.deepEqual(mounted, { claude: 'legacy-claude', codex: 'legacy-codex' });
  assert.deepEqual(legacyCalls.map(call => call.method), ['mountClaudeProxy', 'mountCodexProxy']);
  assert.equal(legacyCalls[0].mountOptions.paths.home, '/host/explicit/cpr-home');
  assert.equal(legacyCalls[0].mountOptions.cprHome, '/host/explicit/cpr-home');
  assert.equal(legacyCalls[0].mountOptions.captureDir, '/host/explicit/cpr-home/captures');
  assert.deepEqual(routerCalls, []);
});

test('shadow never compares write/event operations and can mount one protocol at a time', () => {
  const reports = [];
  const legacyCalls = [];
  const routerCalls = [];
  const port = createProviderRouterPort({
    mode: 'shadow', legacy: fakeLegacy(legacyCalls), router: fakeRouter({ calls: routerCalls }),
    providerStore: fakeStore(), embeddingPaths: HOST_PATHS,
    onShadowDiff: report => reports.push(report),
  });
  const binding = createProviderBinding({ sessionId: 's1', cli: 'claude', providerId: 'provider-1' });
  port.buildChildEnv({}, binding, {});
  port.normalizeUsage({
    occurredAt: 1_750_000_000_000, sessionId: 's1', providerId: 'provider-1',
    roleKind: 'main', routeName: 'main', source: 'exact', coverage: 'observed',
    status: 'success', protocol: 'anthropic-messages', tokens: { input: 1, output: 1 },
  }, binding);
  const mounted = port.mountProtocolProxies({ use() {} }, { protocols: ['claude'] });
  assert.deepEqual(mounted, { claude: 'legacy-claude' });
  assert.deepEqual(reports, []);
  assert.deepEqual(routerCalls, []);
  assert.equal(legacyCalls.filter(call => call.method === 'buildChildEnv').length, 1);
  assert.equal(legacyCalls.filter(call => call.method === 'mountClaudeProxy').length, 1);
  assert.equal(legacyCalls.filter(call => call.method === 'mountCodexProxy').length, 0);
});

test('attempt-scoped Official OAuth relay mounts before the generic CPR Codex proxy', () => {
  const order = [];
  const router = fakeRouter({ calls: [] });
  router.mountCodexProxy = (app, mountOptions) => {
    order.push({ kind: 'cpr', mountOptions });
    return 'cpr-codex';
  };
  const app = {
    use() {},
    post(route) { order.push({ kind: 'official', route }); },
  };
  const port = createCprPort(router);
  const mounted = port.mountProtocolProxies(app, {
    protocols: ['codex'],
    codexProxyPath: '/custom-codex',
  });
  assert.deepEqual(mounted, { codex: 'cpr-codex' });
  assert.deepEqual(order.map(item => item.kind), ['official', 'official', 'cpr']);
  assert.equal(order[0].route, '/custom-codex/:providerId/:sessionId/:role/responses');
  assert.equal(order[1].route, '/custom-codex/:providerId/responses');
  assert.equal(order[2].mountOptions.codexProxyPath, '/custom-codex');
});

test('protocol mounts preserve request activity for liveness and TaskRun drain fencing', () => {
  const calls = [];
  const port = createCprPort(fakeRouter({ calls }));
  const onActivity = () => {};
  port.mountProtocolProxies({ use() {} }, {
    protocols: ['claude'],
    onActivity,
  });
  const mounted = calls.find(call => call.method === 'mountClaudeProxy').mountOptions;
  assert.equal(mounted.onActivity, onActivity);
});

test('Codex mount preserves CPR transport observability and close lifecycle', () => {
  const calls = [];
  const controller = { close() {} };
  const router = fakeRouter({ calls });
  router.mountCodexProxy = (_app, mountOptions) => {
    calls.push({ method: 'mountCodexProxy', mountOptions });
    return controller;
  };
  const onTransportRotate = () => {};
  const mounted = createCprPort(router).mountProtocolProxies({ use() {}, post() {} }, {
    protocols: ['codex'], onTransportRotate,
  });
  assert.equal(mounted.codex, controller);
  assert.equal(calls[0].mountOptions.onTransportRotate, onTransportRotate);
});

test('protocol mounts install attempt preflight ahead of the CPR handler', () => {
  const calls = [];
  const uses = [];
  const authorizeProxyRequest = () => ({ ok: true });
  const port = createCprPort(fakeRouter({ calls }));
  port.mountProtocolProxies({
    use(pathname, handler) { uses.push({ pathname, handler }); },
  }, {
    protocols: ['claude'], claudeProxyPath: '/custom-claude/', authorizeProxyRequest,
  });
  assert.equal(uses.length, 1);
  assert.equal(uses[0].pathname, '/custom-claude');
  assert.equal(typeof uses[0].handler, 'function');
  const mountOptions = calls.find(call => call.method === 'mountClaudeProxy').mountOptions;
  assert.equal(mountOptions.authorizeProxyRequest, undefined);
  assert.equal(mountOptions.captureEnabled, false,
    'attempt capabilities must never reach CPR diagnostic capture files');
  assert.equal(typeof mountOptions.getProvider, 'function');
});

// The correction that used to run before the proxy now runs inside it, at the
// dial point, so the upstream that rejects the history is the one the repair
// reacts to. `mountOptions.codexProxy` is how a host replaces it for one mount.
function relayHandlers(app) {
  return app.handlers
    .filter(item => item.route.endsWith('/:providerId/:sessionId/:role/responses'))
    .map(item => item.handler);
}

function relayApp() {
  const handlers = [];
  return {
    handlers,
    use() {},
    post(route, handler) { handlers.push({ route, handler }); },
  };
}

async function relayBody(handler, body) {
  const req = {
    params: { providerId: 'provider-1', sessionId: 'session-1', role: 'main' },
    headers: {},
    body: structuredClone(body),
  };
  let forwarded = null;
  await handler(req, {}, () => { forwarded = req.body; });
  return forwarded;
}

const UNRESOLVED_HISTORY = Object.freeze({
  previous_response_id: 'resp_foreign',
  input: [
    { type: 'message', id: 'msg_keep', role: 'user', content: [{ type: 'input_text', text: 'hi' }] },
    { type: 'item_reference', id: 'msg_foreign' },
  ],
});

test('a router with request hooks owns the Codex history pass at the dial point', async () => {
  const calls = [];
  const app = relayApp();
  const port = createCprPort(fakeRouter({ calls, capabilities: { ...capabilities(), requestHooks: '1.0' } }));
  port.mountProtocolProxies(app, { protocols: ['claude', 'codex'] });
  const codexMount = calls.find(call => call.method === 'mountCodexProxy').mountOptions;
  assert.equal(typeof codexMount.onRequest, 'function');
  assert.equal(typeof codexMount.onUpstreamRejected, 'function');
  // Responses history correction is Codex-only; the Claude mount stays plain.
  assert.equal(calls.find(call => call.method === 'mountClaudeProxy').mountOptions.onRequest, undefined);
  // The relay stands down instead of normalizing a second time: it is mounted
  // before the router, so leaving both on would correct the same body twice.
  assert.deepEqual(await relayBody(relayHandlers(app)[0], UNRESOLVED_HISTORY), UNRESOLVED_HISTORY);
});

test('a router without request hooks keeps the relay pre-proxy normalization', async () => {
  const calls = [];
  const app = relayApp();
  const port = createCprPort(fakeRouter({ calls }));
  port.mountProtocolProxies(app, { protocols: ['codex'] });
  const codexMount = calls.find(call => call.method === 'mountCodexProxy').mountOptions;
  assert.equal(codexMount.onRequest, undefined);
  assert.equal(codexMount.onUpstreamRejected, undefined);
  const forwarded = await relayBody(relayHandlers(app)[0], UNRESOLVED_HISTORY);
  assert.equal(forwarded.previous_response_id, undefined);
  assert.deepEqual(forwarded.input, [
    { type: 'message', id: 'msg_keep', role: 'user', content: [{ type: 'input_text', text: 'hi' }] },
  ]);
});

class FakeResponse extends EventEmitter {
  constructor() {
    super();
    this.statusCode = 200;
    this.writableFinished = true;
    this.locals = {};
    this.headers = {};
  }
  getHeader(name) { return this.headers[name]; }
  status(code) { this.statusCode = code; return this; }
  json(body) { this.body = body; return this; }
}

// A CLI-reported 404 on the prefix used to be unattributable: the guard, the
// official relay and the router's generic proxy share it, and an answer that
// never touched this process looks identical. The trace must bracket the whole
// mount — before the guard, after every route — so each answer names a stage.
test('the codex prefix trace brackets guard, proxy routes and misses', () => {
  const uses = [];
  const port = createCprPort(fakeRouter({ calls: [] }));
  const trace = createCodexProxyTrace();
  port.mountProtocolProxies({
    use(prefix, handler) { uses.push({ prefix, handler }); },
    post() {},
  }, {
    protocols: ['codex'],
    authorizeProxyRequest: () => ({ ok: false, code: 'attempt_not_active' }),
    codexProxyTrace: trace,
  });
  assert.deepEqual(uses.map(item => item.prefix), ['/codex-proxy', '/codex-proxy', '/codex-proxy']);
  const [opened, guard, closed] = uses.map(item => item.handler);

  // The guard answers a retired attempt: the entry names the guard, not "proxy".
  const guarded = new FakeResponse();
  opened({ method: 'POST', originalUrl: '/codex-proxy/provider-1/session-1/main/responses' }, guarded, () => {});
  guard({ method: 'POST', url: '/codex-proxy/provider-1/session-1/main/responses' }, guarded, () => {});
  assert.equal(guarded.statusCode, 409);
  guarded.emit('finish');
  assert.equal(trace.snapshot(1)[0].stage, 'guard');

  // No mounted route accepts the request: Express still answers, and the trace
  // records the miss instead of leaving an anonymous 404 behind.
  const miss = new FakeResponse();
  opened({ method: 'GET', originalUrl: '/codex-proxy/provider-1/not-a-route' }, miss, () => {});
  let expressSawIt = false;
  closed({ method: 'GET', url: '/codex-proxy/provider-1/not-a-route' }, miss, () => { expressSawIt = true; });
  assert.equal(expressSawIt, true, 'the trace never answers the request itself');
  miss.statusCode = 404;
  miss.emit('finish');
  const [recorded] = trace.snapshot(1);
  assert.equal(recorded.stage, 'unmatched');
  assert.equal(recorded.status, 404);
});

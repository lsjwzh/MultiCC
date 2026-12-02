'use strict';

// 公开 provider 路由现由 Rust 前门独占。Node 仅保留宿主事实与副作用端口。
// 本文件约束宿主调用契约：
// that host contract op by op: the loopback gate, the unknown-op answer, and
// the exact input/output shapes the front door was written against.

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');

const { createProviderRoutes } = require('../src/native/binding').providerManagement;
const { HOST_PATH } = require('../src/native/binding').providersHostRoutes;

test('provider limit cache override keeps environment number and fallback semantics', () => {
  const { hostProviderLimitStaleMs } = require('../src/native/binding').getNative();
  for (const input of [undefined, '', '0', 'invalid']) {
    assert.equal(hostProviderLimitStaleMs(input), undefined);
  }
  assert.equal(hostProviderLimitStaleMs('600000'), 600000);
  assert.equal(hostProviderLimitStaleMs('-1'), -1);
});

function createApp() {
  const routes = [];
  const handlers = new Map();
  const app = { routes, handlers };
  for (const method of ['get', 'post', 'patch', 'delete', 'put']) {
    app[method] = (routePath, handler) => {
      const key = `${method.toUpperCase()} ${routePath}`;
      routes.push(key);
      handlers.set(key, handler);
    };
  }
  return app;
}

function createResponse() {
  return {
    statusCode: 200,
    body: undefined,
    jsonCalls: 0,
    status(code) { this.statusCode = code; return this; },
    json(body) { this.jsonCalls++; this.body = body; return this; },
  };
}

async function invoke(app, method, routePath, request = {}) {
  const handler = app.handlers.get(`${method} ${routePath}`);
  assert.equal(typeof handler, 'function', `missing route ${method} ${routePath}`);
  const response = createResponse();
  await handler({ body: {}, query: {}, params: {}, ...request }, response);
  return response;
}

function host(app, body) {
  return invoke(app, 'POST', HOST_PATH, { body });
}

function createHarness(overrides = {}) {
  const { providers: providerOverrides = {}, ...dependencyOverrides } = overrides;
  const writes = [];
  const calls = [];
  const deleted = [];
  const relayShares = [];
  const logs = [];
  const defaultsFile = '/runtime/provider-defaults.json';
  const providers = {
    WIRE_DEFAULT_MODEL: 'claude-wire-default',
    // These three mirror the retired JS tables for the lanes this file touches
    // (`-exp` folds onto its base lane, dsh speaks Anthropic only, and
    // opencode/zcode/kimi/grok span both stored pools). They are fakes on
    // purpose: the native validator must answer without calling them at all.
    appTypeForCli(cli) {
      if (cli === 'codex' || cli === 'codex-exp') return 'codex';
      if (cli === 'claude' || cli === 'claude-exp' || cli === 'opencode' || cli === 'dsh') return 'claude';
      return null;
    },
    appTypesForCli(cli) {
      if (['opencode', 'zcode', 'kimi', 'grok'].includes(cli)) return ['claude', 'codex'];
      const type = this.appTypeForCli(cli);
      return type ? [type] : [];
    },
    providerSupportsCli(provider, cli) {
      if (!provider) return false;
      const text = String(cli);
      if (['opencode', 'zcode', 'kimi', 'grok'].includes(text)) return true;
      if (provider.virtual) return true;
      return provider.appType === ((text === 'codex' || text === 'codex-exp') ? 'codex' : 'claude');
    },
    getCcSwitchStatus: () => ({ available: true, dbFound: true, dbPath: '/private/cc-switch.db' }),
    listProviders(appType) {
      calls.push({ method: 'listProviders', appType });
      return [{ id: `${appType || 'all'}-one`, appType: appType || 'claude', name: 'One' }];
    },
    getProviderUsageStats: () => ({ stats: [{ providerId: 'claude-one', totalTokens: 3 }], windows: {} }),
    importFromCcSwitch: () => ({ imported: 2, updated: 1, total: 3 }),
    createProvider(input) {
      calls.push({ method: 'createProvider', input });
      return { id: 'created-id', appType: input.appType, name: input.name };
    },
    updateProvider(appType, id, input) {
      calls.push({ method: 'updateProvider', appType, id, input });
    },
    deleteProvider(appType, id) {
      deleted.push({ appType, id });
      return true;
    },
    getProvider(appType, id) {
      return { id, appType, name: `${id} name`, settingsConfig: { env: {} } };
    },
    probeRelayModels: async (env, candidates, command) => ({
      tested: [{ model: candidates[0], ok: true, sample: 'probe ok' }],
      accepted: [candidates[0]],
      command,
      baseUrl: env.ANTHROPIC_BASE_URL,
      envKeys: Object.keys(env),
    }),
    // The probe runs against the loopback route, never the entry's own endpoint
    // (see core.claudeProbeRouteEnv); null models "nothing to probe".
    claudeProbeRouteEnv: (appType, id, port) => ({
      ANTHROPIC_BASE_URL: `http://127.0.0.1:${port}/claude-proxy/${id}/probe`,
      ANTHROPIC_AUTH_TOKEN: 'cpr-probe',
    }),
    resolveCodexDirectHttp: () => ({ canDirect: false, reason: 'OAuth provider cannot be tested' }),
    ...providerOverrides,
  };
  const summaries = new Map([
    ['claude:claude-one', { id: 'claude-one', appType: 'claude', name: 'Claude One' }],
    ['codex:codex-one', { id: 'codex-one', appType: 'codex', name: 'Codex One' }],
  ]);
  const providerRelayShares = {
    create(input) {
      if (!input.token || String(input.token).length < 8) {
        const error = new Error('relay token is required'); error.code = 'RELAY_TOKEN_INVALID'; throw error;
      }
      calls.push({ method: 'createRelayShare', input });
      const share = {
        id: 'abcdefghijklmnop', appType: input.appType, providerId: input.providerId,
        providerName: input.providerName, label: input.label || null,
        publicBaseUrl: input.publicBaseUrl, relayBaseUrl: input.relayBaseUrl,
        tokenFingerprint: '0123456789ab', status: 'active', createdAt: 100,
        revokedAt: null, accessCount: 0, lastUsedAt: null,
      };
      relayShares.push(share);
      return { share, credential: `mcr1.${share.id}.${input.token}` };
    },
    list(filter = {}) {
      return relayShares.filter(share => (!filter.appType || share.appType === filter.appType)
        && (!filter.providerId || share.providerId === filter.providerId));
    },
    getCredential(id) {
      const share = relayShares.find(item => item.id === id);
      if (!share) return { ok: false, code: 'not_found' };
      if (share.status === 'revoked') return { ok: false, code: 'revoked' };
      if (share.legacy) return { ok: false, code: 'not_recoverable' };
      return { ok: true, share, credential: `mcr1.${share.id}.${share.secret || 'manual-secret'}` };
    },
    revoke(id) {
      const share = relayShares.find(item => item.id === id);
      if (!share) return null;
      share.status = 'revoked'; share.revokedAt = 101;
      return share;
    },
    revokeProvider(appType, providerId) {
      calls.push({ method: 'revokeRelayProvider', appType, providerId });
      return 0;
    },
  };
  const deps = {
    fs: {
      readFileSync(file) {
        assert.equal(file, defaultsFile);
        return JSON.stringify({ claude: 'claude-one', codex: null });
      },
    },
    providerDefaultsFile: defaultsFile,
    atomicWriteJson(file, value) {
      writes.push({ file, value: JSON.parse(JSON.stringify(value)) });
    },
    providers,
    providerRouterRuntime: {
      getProviderSummary(appType, id) {
        if (appType == null) {
          return summaries.get(`claude:${id}`) || summaries.get(`codex:${id}`) || null;
        }
        return summaries.get(`${appType}:${id}`) || null;
      },
    },
    findProviderReferences: () => [],
    persistedSessions: new Map(),
    providerRelayShares,
    getAuxConfig: () => ({ protocol: 'anthropic', providerId: null }),
    claudeCmd: '/usr/local/bin/claude',
    getPort: () => 4321,
    getClaudeOfficialViaProxy: () => false,
    logger: { error(...args) { logs.push(args); }, warn() {} },
    now: () => 100,
    // The host port is loopback-only; tests that care about the gate swap this.
    isLocalRequest: () => true,
    ...dependencyOverrides,
  };
  deps.providerDefaultsOwner = require('./helpers/provider-defaults-owner').fixtureDefaultsOwner(deps);
  const app = createApp();
  const runtime = createProviderRoutes(deps);
  runtime.mountManagementRoutes(app);
  return { app, runtime, deps, providers, writes, calls, deleted, relayShares, logs };
}

test('the Node surface is only the provider/subagent host ports', () => {
  const harness = createHarness();
  assert.deepEqual(harness.app.routes, [
    'POST /api/__host/providers',
    'POST /api/__host/subagent-defaults',
  ]);
  // The 16 migrated routes are gone from Node, not merely shadowed.
  for (const gone of ['GET /api/providers', 'GET /api/providers/stats', 'POST /api/providers/import',
    'POST /api/providers', 'PATCH /api/providers/:appType/:id', 'DELETE /api/providers/:appType/:id',
    'POST /api/providers/:appType/:id/probe', 'GET /api/provider-defaults', 'PUT /api/provider-defaults']) {
    assert.equal(harness.app.handlers.has(gone), false, gone);
  }
});

test('native provider line checks keep lane rules and observable coercion order', () => {
  const { runtime } = createHarness();
  for (const cli of ['qoder', 'codebuddy', 'agy', 'pi', 'commandcode', 'dsh', 'grok']) {
    assert.deepEqual(runtime.validProviderId(cli, `${cli}-native:anything`), { ok: true, value: `${cli}-native:anything` });
    assert.deepEqual(runtime.validProviderId('claude', `${cli}-native:anything`), { ok: false });
  }
  assert.deepEqual(runtime.validProviderId('opencode', 'opencode-native:open-code_1'), { ok: true, value: 'opencode-native:open-code_1' });
  assert.deepEqual(runtime.validProviderId('opencode', 'opencode-native:-bad'), { ok: false });
  let count = 0;
  const id = { toString() { count++; return 'qoder-native:qoder'; } };
  assert.deepEqual(runtime.validProviderId('qoder', id), { ok: true, value: 'qoder-native:qoder' });
  // The retired code stringified twice (lane classification, then the value it
  // returned); the kernel stringifies once and reuses that text. Pinned so a
  // regression that stops coercing -- or coerces per branch again -- shows up.
  assert.equal(count, 1);
});

test('native provider line validation keeps the retired answers without asking the host for rules', () => {
  const legacy = require('./helpers/legacy-provider-validation').validProviderId;
  const fixtures = [
    ['claude', null], ['claude', ''], ['claude', 'claude-one'], ['codex-exp', 'missing'],
    ['qoder', 'qoder-native:'], ['claude', 'qoder-native:qoder'],
    ['opencode', 'opencode-native:GO_1'], ['opencode', 'opencode-native:-bad'],
    ['opencode', `opencode-native:${'x'.repeat(65)}`], ['zcode', 'opencode-native:x'],
    ['qoder', { toString: () => 'qoder-native:qoder' }],
  ];
  for (const [cli, id] of fixtures) {
    const actual = createHarness();
    const expected = createHarness();
    // The three rule callbacks are what the ⑤ rules used to ask the host for.
    // The native validator owns those rules now: reaching them is a contract bug.
    const ruleCalls = [];
    for (const name of ['appTypeForCli', 'appTypesForCli', 'providerSupportsCli']) {
      const original = actual.providers[name];
      actual.providers[name] = function (...args) {
        ruleCalls.push([name, ...args]);
        return original.apply(this, args);
      };
    }
    function summaryTrace(harness) {
      const seen = [];
      const original = harness.deps.providerRouterRuntime.getProviderSummary;
      harness.deps.providerRouterRuntime.getProviderSummary = function (...args) {
        seen.push([args[0], args[1]]);
        return original.apply(this, args);
      };
      return seen;
    }
    const actualSummaries = summaryTrace(actual);
    const expectedSummaries = summaryTrace(expected);
    assert.deepEqual(actual.runtime.validProviderId(cli, id), legacy(expected.deps, cli, id), `${cli}: ${String(id)}`);
    assert.deepEqual(ruleCalls, [], `${cli}: ${String(id)}`);
    // The ⑤ fact lookup still happens exactly where the retired code made it.
    assert.deepEqual(actualSummaries, expectedSummaries, `${cli}: ${String(id)}`);
  }
});

test('the host port only answers loopback requests and rejects unknown operations', async () => {
  const harness = createHarness({ isLocalRequest: () => false });
  for (const body of [
    { op: 'catalog' },
    { op: 'deleteExec', appType: 'claude', id: 'claude-one', references: [] },
    { op: 'defaultsPersist', next: { claude: null } },
  ]) {
    const response = await host(harness.app, body);
    assert.equal(response.statusCode, 404, JSON.stringify(body));
    assert.deepEqual(response.body, { error: 'not found' });
  }
  assert.deepEqual(harness.deleted, []);
  assert.deepEqual(harness.writes, []);

  const open = createHarness();
  const unknown = await host(open.app, { op: 'nope' });
  assert.equal(unknown.statusCode, 400);
  assert.deepEqual(unknown.body, { error: 'unknown host operation' });
});

test('目录宿主只提供事实，公开筛选和投影由 Rust 完成', async () => {
  const refreshes = [];
  const harness = createHarness({
    relayModelCatalogRuntime: {
      async refreshDue(filter) { refreshes.push(filter); return { checked: 1 }; },
    },
  });
  const response = await host(harness.app, { op: 'catalog', appType: 'claude', cli: 'opencode' });
  assert.equal(response.statusCode, 200);
  assert.deepEqual(refreshes, [{ appType: 'claude', cli: 'opencode' }]);
  assert.deepEqual(response.body, {
    ok: true,
    ccSwitchStatus: { available: true, dbFound: true, dbPath: '/private/cc-switch.db' },
    providers: [{ id: 'claude-one', appType: 'claude', name: 'One' }],
    efforts: require('../src/native/binding').cliCapability.EFFORTS,
    subscriptions: {}, limits: null, limitBars: {}, virtualInputs: {}, nowMs: 100,
    stats: [{ providerId: 'claude-one', totalTokens: 3 }],
    defaults: { claude: 'claude-one', codex: null },
    limitCacheStaleMs: null,
  });
});

test('目录读取不自行刷新，宿主只执行 Rust 选定的账号刷新', async () => {
  const refreshed = [];
  const harness = createHarness({
    providers: { listProviders: () => [{ id: 'codex-official', appType: 'codex', isOfficial: true }] },
    codexAccountModelCatalogRuntime: { refreshProvider(id) { refreshed.push(id); return Promise.resolve(); } },
  });
  await host(harness.app, { op: 'catalog', appType: 'codex' });
  assert.deepEqual(refreshed, []);
  await host(harness.app, { op: 'catalogRefresh', providerIds: ['codex-official', null, 42] });
  assert.deepEqual(refreshed, ['codex-official']);
});

test('目录宿主提供原始额度快照与共享展示器结果', async () => {
  const { createProviderLimitCache } = require('./helpers/legacy-provider-limit-cache');
  const { createLimitRecorder } = require('../src/native/binding').limitRecorder;
  const os = require('node:os');
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-provider-host-'));
  const cache = createProviderLimitCache({ file: path.join(dir, 'provider-limit-cache.db'), now: () => 1000 });
  cache.record('claude', 'claude-one', {
    kind: 'window',
    summary: { kind: 'window', provider: 'glm', status: 'allowed', usedPercentage: 20, resetsAtMs: 3_601_000 },
    summaryText: '5h 80%',
    barText: '5h 80% {cd:123}',
    fetchedAt: 900,
  });
  const recorder = createLimitRecorder({
    cache,
    persistedSessions: new Map([['s1', { cli: 'claude', provider: 'claude-one' }]]),
    providers: {
      appTypeForCli: () => 'claude',
      listProviders() { return [{ id: 'claude-one', appType: 'claude', name: 'One' }]; },
      getProviderLimitTarget: () => null,
    },
  });
  const harness = createHarness({ providerLimitCache: cache, limitRecorder: recorder });
  const response = await host(harness.app, { op: 'catalog', appType: 'claude' });
  assert.equal(response.body.limitCacheStaleMs, 10 * 60 * 1000);
  assert.equal(response.body.providers.length, 1);
  assert.equal(response.body.providers[0].limit, undefined);
  const limit = response.body.limits['claude:claude-one'];
  const bar = response.body.limitBars['claude:claude-one'];
  assert.equal(limit.kind, 'window');
  assert.equal(limit.summaryText, '5h 80%');
  assert.equal(limit.summary.usedPercentage, 20);
  assert.equal(bar.text, '5h 80% {cd:3601000|5h} · 更新于 {ago:900}');
  assert.equal(require('../public/quota-bar-view').resolveQuotaBar(bar, { now: 1000 }).text,
    '5h 80% 1h · 更新于 刚刚');
  assert.equal(limit.barText, '5h 80% {cd:123}', '宿主返回存储事实；Rust 决定公开字段');
  cache.close();
  fs.rmSync(dir, { recursive: true, force: true });
});

test('目录宿主只返回虚拟线路输入，不计算最终状态', async () => {
  const virtual = { id: 'pool', appType: 'claude', name: 'Pool', virtual: true };
  const harness = createHarness({ providers: { listProviders: () => [virtual] } });
  const response = await host(harness.app, { op: 'catalog' });
  assert.equal(response.body.providers[0].id, 'pool');
  assert.equal(response.body.providers[0].virtualStatus, undefined);
  assert.equal(response.body.virtualInputs['claude:pool'].providerId, 'pool');
  assert.equal(response.body.virtualInputs['claude:pool'].appType, 'claude');
  assert.ok(Array.isArray(response.body.virtualInputs['claude:pool'].providers));
});

test('usageStats, import, create and update pass their ok/error shapes through', async () => {
  const harness = createHarness();
  let response = await host(harness.app, { op: 'usageStats' });
  assert.deepEqual(response.body, { ok: true, stats: { stats: [{ providerId: 'claude-one', totalTokens: 3 }], windows: {} } });

  response = await host(harness.app, { op: 'import' });
  assert.deepEqual(response.body, { ok: true, result: { imported: 2, updated: 1, total: 3 } });

  // The front door owns request normalisation (trim, egress parsing); the host
  // hands the already-normalised payload to createProvider verbatim.
  const payload = {
    appType: 'codex',
    name: 'Local Codex',
    baseUrl: 'https://relay.test/v1',
    authToken: 'test-token',
    model: 'gpt-test',
    models: ['gpt-test'],
    aliasMap: { fast: 'gpt-test' },
    egressIpAllowlist: ['203.0.113.7'],
  };
  response = await host(harness.app, { op: 'create', body: payload });
  assert.deepEqual(response.body, { ok: true, result: { id: 'created-id', appType: 'codex', name: 'Local Codex' } });
  assert.deepEqual(harness.calls.at(-1).input, payload);

  // No duplicate validation on the host side: the front door already rejected
  // malformed allowlists, so whatever reaches the host is passed through.
  response = await host(harness.app, { op: 'create', body: { appType: ' codex ', egressIpAllowlist: 'not-an-array' } });
  assert.equal(response.body.ok, true);
  assert.deepEqual(harness.calls.at(-1).input, { appType: ' codex ', egressIpAllowlist: 'not-an-array' });

  response = await host(harness.app, {
    op: 'update',
    appType: 'claude',
    id: 'claude-one',
    body: { name: 'Renamed', egressBinding: { pluginId: 'chrome-proxy-launcher', profileId: 'us-home' } },
  });
  assert.deepEqual(response.body, { ok: true });
  assert.equal(harness.calls.at(-1).method, 'updateProvider');
  assert.equal(harness.calls.at(-1).appType, 'claude');
  assert.deepEqual(harness.calls.at(-1).input.egressBinding,
    { pluginId: 'chrome-proxy-launcher', profileId: 'us-home' });
  assert.equal('egressIpAllowlist' in harness.calls.at(-1).input, false,
    'an absent allowlist stays absent, so the stored one is not cleared');
});

test('public errors redact secrets and absolute paths without changing the DTO fields', async () => {
  const secretError = new Error('/Users/alice/.config/providers.json Authorization: Bearer route-secret');
  secretError.code = 'CC_SWITCH_UNAVAILABLE';
  secretError.reason = 'database /Users/alice/.cc-switch/cc-switch.db token=route-secret';
  const harness = createHarness({
    providers: {
      getProviderUsageStats() { throw secretError; },
      importFromCcSwitch() { throw secretError; },
      createProvider() { throw secretError; },
      updateProvider() { throw secretError; },
    },
  });

  let response = await host(harness.app, { op: 'usageStats' });
  assert.deepEqual(response.body, { ok: false, error: { message: 'provider stats failed' } });

  response = await host(harness.app, { op: 'import' });
  assert.deepEqual(response.body, {
    ok: false,
    error: {
      message: 'provider import failed',
      code: 'CC_SWITCH_UNAVAILABLE',
      reason: 'provider import failed',
    },
  });

  response = await host(harness.app, { op: 'create', body: { appType: 'claude' } });
  assert.deepEqual(response.body, { ok: false, error: { message: 'provider create failed' } });

  response = await host(harness.app, { op: 'update', appType: 'claude', id: 'x', body: {} });
  assert.deepEqual(response.body, { ok: false, error: { message: 'provider update failed' } });

  assert.doesNotMatch(JSON.stringify([response.body]), /route-secret|\/Users\/alice/);
});

test('deleteFacts enumerates references and whether force deletion is possible', async () => {
  const references = [
    { kind: 'main', sessionId: 'session-one', sessionName: 'One' },
    { kind: 'default', cli: 'claude' },
  ];
  let referenceInput;
  const harness = createHarness({
    findProviderReferences(input) { referenceInput = input; return references; },
    applySessionPatch: () => ({ status: 200, body: {} }),
    clearAuxProvider: () => true,
  });
  const response = await host(harness.app, { op: 'deleteFacts', appType: 'claude', id: 'claude-one' });
  assert.deepEqual(response.body, { ok: true, references, forceable: true });
  assert.equal(referenceInput.sessions, harness.deps.persistedSessions);
  assert.deepEqual(referenceInput.defaults, { claude: 'claude-one', codex: null });
  assert.deepEqual(referenceInput.aux, { protocol: 'anthropic', providerId: null });

  const noRuntime = createHarness({ findProviderReferences: () => [] });
  const plain = await host(noRuntime.app, { op: 'deleteFacts', appType: 'claude', id: 'claude-one' });
  assert.deepEqual(plain.body, { ok: true, references: [], forceable: false });
});

test('deleteExec unwires every reference through the session PATCH path, then deletes', async () => {
  const sessions = new Map([
    ['s-main', { id: 's-main', label: 'Main', cli: 'claude', provider: 'claude-one' }],
    ['s-auto', { id: 's-auto', label: 'Auto', cli: 'claude', provider: 'claude-one', providerSelection: {
      version: 1, mode: 'auto', protocol: 'anthropic', maxAttempts: 3,
      candidates: [
        { providerId: 'claude-one', enabled: true },
        { providerId: 'claude-two', enabled: true },
        { providerId: 'claude-three', enabled: true },
      ],
    } }],
    ['s-sub', { id: 's-sub', label: 'Sub', cli: 'claude', provider: null, subagent: { providerId: 'claude-one', model: 'm' } }],
  ]);
  const patches = [];
  const auxCleared = [];
  const references = [
    { kind: 'main', sessionId: 's-main', sessionName: 'Main' },
    { kind: 'main', sessionId: 's-auto', sessionName: 'Auto' },
    { kind: 'auto_candidate', sessionId: 's-auto', sessionName: 'Auto' },
    { kind: 'subagent', sessionId: 's-sub', sessionName: 'Sub' },
    { kind: 'default', cli: 'claude' },
    { kind: 'aux', protocol: 'anthropic' },
  ];
  const harness = createHarness({
    persistedSessions: sessions,
    findProviderReferences: () => references,
    applySessionPatch(sessionId, body) {
      patches.push({ sessionId, body });
      return { status: 200, body: sessionId === 's-main' ? { deferred: true } : {} };
    },
    clearAuxProvider(id) { auxCleared.push(id); return true; },
  });
  const response = await host(harness.app, {
    op: 'deleteExec', appType: 'claude', id: 'claude-one', references,
  });
  assert.deepEqual(response.body.ok, true);
  assert.equal(response.body.deleteOk, true);
  assert.equal(response.body.detached.length, 5);
  assert.equal(response.body.detached.filter(item => item.deferred).length, 1);
  assert.deepEqual(response.body.failed, []);
  assert.deepEqual(patches.map(item => item.sessionId), ['s-main', 's-auto', 's-sub']);
  assert.deepEqual(patches[0].body, { provider: null });
  assert.deepEqual(patches[1].body.providerSelection.candidates.map(item => item.providerId), ['claude-two', 'claude-three']);
  assert.equal(patches[1].body.providerSelection.maxAttempts, 2);
  assert.deepEqual(patches[2].body, { subagent: null });
  assert.deepEqual(auxCleared, ['claude-one']);
  assert.deepEqual(harness.writes.at(-1).value, { claude: null, codex: null });
  assert.deepEqual(harness.deleted, [{ appType: 'claude', id: 'claude-one' }]);
});

test('deleteExec keeps the provider when a reference cannot be detached', async () => {
  const harness = createHarness({
    persistedSessions: new Map([['s1', { id: 's1', label: 'One', cli: 'claude', provider: 'claude-one' }]]),
    applySessionPatch: () => ({ status: 400, body: { error: 'invalid provider' } }),
    clearAuxProvider: () => false,
  });
  const response = await host(harness.app, {
    op: 'deleteExec',
    appType: 'claude',
    id: 'claude-one',
    references: [{ kind: 'main', sessionId: 's1', sessionName: 'One' }],
  });
  assert.equal(response.body.ok, true);
  assert.equal(response.body.deleteOk, false);
  assert.deepEqual(response.body.failed, [{ kind: 'session', sessionId: 's1', sessionName: 'One', error: 'invalid provider' }]);
  assert.deepEqual(harness.deleted, []);
});

test('deleteExec waits for an asynchronous session PATCH before reading status and deleting', async () => {
  const session = { id: 's1', label: 'One', cli: 'codex', provider: 'codex-one' };
  const references = [{ kind: 'main', sessionId: 's1', sessionName: 'One' }];
  let releasePatch;
  let markStarted;
  const started = new Promise(resolve => { markStarted = resolve; });
  const harness = createHarness({
    persistedSessions: new Map([['s1', session]]),
    findProviderReferences: () => session.provider ? references : [],
    applySessionPatch(sessionId, body) {
      assert.equal(sessionId, 's1');
      assert.deepEqual(body, { provider: null });
      return new Promise(resolve => {
        releasePatch = () => {
          session.provider = null;
          resolve({ status: 200, body: {} });
        };
        markStarted();
      });
    },
  });
  const response = host(harness.app, { op: 'deleteExec', appType: 'codex', id: 'codex-one', references });
  await started;
  assert.deepEqual(harness.deleted, []);
  releasePatch();
  const { body } = await response;
  assert.equal(body.deleteOk, true);
  assert.deepEqual(body.detached, [{ kind: 'session', sessionId: 's1', sessionName: 'One', deferred: false }]);
  assert.deepEqual(body.failed, []);
  assert.deepEqual(harness.deleted, [{ appType: 'codex', id: 'codex-one' }]);
});

test('deleteExec revokes all relay credentials scoped to the deleted provider', async () => {
  const harness = createHarness({ findProviderReferences: () => [] });
  const response = await host(harness.app, { op: 'deleteExec', appType: 'claude', id: 'claude-one', references: [] });
  assert.deepEqual(response.body, { ok: true, deleteOk: true, detached: [], failed: [] });
  assert.deepEqual(harness.deleted, [{ appType: 'claude', id: 'claude-one' }]);
  assert.deepEqual(harness.calls.at(-1), {
    method: 'revokeRelayProvider',
    appType: 'claude',
    providerId: 'claude-one',
  });
});

test('probeFacts answers whether the provider record exists', async () => {
  let harness = createHarness();
  let response = await host(harness.app, { op: 'probeFacts', appType: 'claude', id: 'claude-one' });
  assert.deepEqual(response.body, { ok: true, exists: true });

  harness = createHarness({ providers: { getProvider: () => null } });
  response = await host(harness.app, { op: 'probeFacts', appType: 'claude', id: 'ghost' });
  assert.deepEqual(response.body, { ok: true, exists: false });
});

test('probeExec runs the loopback route and sanitizes the probe output', async () => {
  const asked = [];
  const harness = createHarness({
    providers: {
      claudeProbeRouteEnv(appType, id, port) {
        asked.push({ appType, id, port });
        return {
          ANTHROPIC_BASE_URL: `http://127.0.0.1:${port}/claude-proxy/${id}/probe`,
          ANTHROPIC_AUTH_TOKEN: 'cpr-probe',
          ANTHROPIC_MODEL: 'relay-model',
        };
      },
    },
  });
  const response = await host(harness.app, {
    op: 'probeExec', appType: 'claude', id: 'claude-one', candidates: ['claude-opus-5'],
  });
  assert.deepEqual(asked, [{ appType: 'claude', id: 'claude-one', port: 4321 }]);
  assert.deepEqual(response.body, {
    ok: true,
    result: {
      tested: [{ model: 'claude-opus-5', ok: true, sample: 'probe ok' }],
      accepted: ['claude-opus-5'],
      command: '/usr/local/bin/claude',
      baseUrl: 'http://127.0.0.1:4321/claude-proxy/claude-one/probe',
      envKeys: ['ANTHROPIC_BASE_URL', 'ANTHROPIC_AUTH_TOKEN', 'ANTHROPIC_MODEL'],
    },
  });

  const secret = createHarness({
    providers: {
      probeRelayModels: async () => ({
        tested: [{
          model: 'safe-model',
          ok: false,
          reason: 'token=probe-secret',
          sample: '/Users/alice/private/probe.log',
        }],
        accepted: [],
        error: 'Authorization: Bearer probe-secret',
      }),
    },
  });
  const sanitized = await host(secret.app, {
    op: 'probeExec', appType: 'claude', id: 'relay', candidates: ['safe-model'],
  });
  assert.deepEqual(sanitized.body.result, {
    tested: [{
      model: 'safe-model',
      ok: false,
      reason: 'provider probe failed',
      sample: 'provider probe output hidden',
    }],
    accepted: [],
    error: 'provider probe failed',
  });
  assert.doesNotMatch(JSON.stringify(sanitized.body), /probe-secret|\/Users\/alice/);
});

test('provider probe collects both streams, handles spawn failure and reaps a slow child', async t => {
  const { spawn } = require('node:child_process');
  const { tmpdir } = require('node:os');
  const { bindingIo, getNative } = require('../src/native/binding');
  const output = await bindingIo.probeProviderChild(process.execPath, ['-e', 'process.stdout.write("out"); process.stderr.write("err");'], process.env);
  assert.match(output, /out/);
  assert.match(output, /err/);
  const dir = fs.mkdtempSync(path.join(tmpdir(), 'multicc-provider-probe-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const missing = path.join(dir, 'missing-probe-child');
  assert.equal(await bindingIo.probeProviderChild(missing, [], process.env), null);

  let child;
  const short = getNative().hostBindingIo({
    spawn(...args) { child = spawn(...args); return child; },
    setTimeout(callback, timeout) {
      assert.equal(timeout, 25000);
      return setTimeout(callback, 50);
    },
  });
  await short.probeProviderChild(process.execPath, ['-e', 'setInterval(() => {}, 1000);'], process.env);
  assert.equal(child.signalCode, 'SIGKILL');
});

test('native probe sanitization preserves legacy response bytes and UTF-16 boundaries', () => {
  const { sanitizeProbeResult } = require('../src/native/binding').providersHostRoutes;
  const legacy = require('./helpers/legacy-provider-routes').sanitizeProbeResult;
  const cases = [
    { error: 'token=secret', tested: [{ reason: 'ok', sample: '/Users/a/private' }] },
    { error: `${'a'.repeat(239)}😀`, tested: [{ sample: '\ud800', reason: null }], extra: undefined },
    { error: 42, tested: ['line', null, { error: undefined, sample: ' normal\ntext ' }] },
    null, ['line', null], 'unchanged',
  ];
  for (const input of cases) {
    assert.equal(JSON.stringify(sanitizeProbeResult(input)), JSON.stringify(legacy(input)));
  }
});

test('probe host JSON transport keeps escaped lone surrogates and redacts before transport', async () => {
  const harness = createHarness({ providers: { probeRelayModels: async () => ({
    tested: [{ sample: `${'a'.repeat(239)}😀`, reason: 'token=secret' }], accepted: [],
  }) } });
  const response = await host(harness.app, { op: 'probeExec', appType: 'claude', id: 'x', resultEncoding: 'json' });
  assert.equal(response.body.ok, true);
  assert.equal(typeof response.body.resultJson, 'string');
  assert.match(response.body.resultJson, /\\ud83d/);
  assert.doesNotMatch(response.body.resultJson, /token=secret/);
  assert.equal(JSON.parse(response.body.resultJson).tested[0].sample.length, 240);
});

test('probeExec reports the no-base-url shape without spawning the CLI', async () => {
  let probeCalls = 0;
  const harness = createHarness({
    providers: {
      claudeProbeRouteEnv: () => null,
      probeRelayModels: async () => { probeCalls += 1; return { tested: [], accepted: [] }; },
    },
  });
  const response = await host(harness.app, {
    op: 'probeExec', appType: 'claude', id: 'claude-official', candidates: ['claude-opus-5'],
  });
  assert.deepEqual(response.body, { ok: true, result: { tested: [], accepted: [], error: 'no base url' } });
  assert.equal(probeCalls, 0);
});

test('probeExec without a provider record answers an error instead of probing nothing', async () => {
  const harness = createHarness({ providers: { getProvider: () => null } });
  const response = await host(harness.app, { op: 'probeExec', appType: 'claude', id: 'ghost' });
  assert.deepEqual(response.body, { ok: false, error: { message: 'provider not found' } });
});

test('reassignFacts and reassignTarget answer the front door before it plans a move', async () => {
  const harness = createHarness({ applySessionPatch: () => ({ status: 200, body: {} }) });
  let response = await host(harness.app, { op: 'reassignFacts', appType: 'claude', id: 'claude-one' });
  assert.deepEqual(response.body, { ok: true, sourceExists: true, patchRuntime: true });

  response = await host(harness.app, { op: 'reassignFacts', appType: 'claude', id: 'ghost' });
  assert.deepEqual(response.body, { ok: true, sourceExists: true, patchRuntime: true });
  const missingSource = createHarness({
    providers: { getProvider: () => null },
    applySessionPatch: () => ({ status: 200, body: {} }),
  });
  response = await host(missingSource.app, { op: 'reassignFacts', appType: 'claude', id: 'ghost' });
  assert.deepEqual(response.body, { ok: true, sourceExists: false, patchRuntime: true });

  const withoutPatch = createHarness();
  response = await host(withoutPatch.app, { op: 'reassignFacts', appType: 'claude', id: 'claude-one' });
  assert.deepEqual(response.body, { ok: true, sourceExists: true, patchRuntime: false });

  response = await host(harness.app, { op: 'reassignTarget', targetProviderId: 'codex-one' });
  assert.deepEqual(response.body, {
    ok: true,
    target: { id: 'codex-one', appType: undefined, name: 'codex-one name', settingsConfig: { env: {} } },
  });
  response = await host(harness.app, { op: 'reassignTarget', targetProviderId: '' });
  assert.deepEqual(response.body, { ok: true, target: null });
});

test('relay-share facts expose the provider name and router summary', async () => {
  const harness = createHarness();
  const response = await host(harness.app, { op: 'relayShareFacts', appType: 'claude', id: 'claude-one' });
  assert.deepEqual(response.body, {
    ok: true,
    provider: { name: 'claude-one name' },
    summary: { id: 'claude-one', appType: 'claude', name: 'Claude One' },
  });

  const missing = createHarness({ providers: { getProvider: () => null } });
  const ghost = await host(missing.app, { op: 'relayShareFacts', appType: 'claude', id: 'ghost' });
  assert.deepEqual(ghost.body.provider, null);
});

test('relayShareCreate mints a provider-scoped credential or reports RELAY_TOKEN_INVALID', async () => {
  const harness = createHarness();
  let response = await host(harness.app, {
    op: 'relayShareCreate',
    appType: 'claude',
    id: 'claude-one',
    providerName: 'Claude One',
    publicBaseUrl: 'https://relay.example',
    relayBaseUrl: 'https://relay.example/claude-proxy/claude-one/remote',
  });
  assert.deepEqual(response.body, {
    ok: false,
    code: 'RELAY_TOKEN_INVALID',
    error: { message: '共享凭据必须为 8–128 位无空格 ASCII 字符' },
  });

  response = await host(harness.app, {
    op: 'relayShareCreate',
    appType: 'claude',
    id: 'claude-one',
    providerName: 'Claude One',
    publicBaseUrl: 'https://relay.example',
    relayBaseUrl: 'https://relay.example/claude-proxy/claude-one/remote',
    token: 'manual-secret',
    label: 'office mac',
  });
  assert.equal(response.body.ok, true);
  assert.equal(response.body.credential, 'mcr1.abcdefghijklmnop.manual-secret');
  assert.equal(response.body.share.label, 'office mac');
  assert.equal(JSON.stringify(response.body.share).includes('manual-secret'), false);
  assert.deepEqual(harness.calls.at(-1).input, {
    appType: 'claude',
    providerId: 'claude-one',
    providerName: 'Claude One',
    publicBaseUrl: 'https://relay.example',
    relayBaseUrl: 'https://relay.example/claude-proxy/claude-one/remote',
    mode: '',
    token: 'manual-secret',
    label: 'office mac',
  });
});

test('relayModelsSync distinguishes a missing provider from an unavailable runtime', async () => {
  const calls = [];
  const runtime = {
    async syncProvider(appType, id, options) {
      calls.push({ appType, id, options });
      return { ok: true, changed: true, appType, providerId: id, models: ['gpt-6.1-sol', 'gpt-6-astra'] };
    },
  };
  let harness = createHarness({ relayModelCatalogRuntime: runtime });
  let response = await host(harness.app, { op: 'relayModelsSync', appType: 'codex', id: 'codex-one' });
  assert.equal(response.body.found, true);
  assert.equal(response.body.available, true);
  assert.deepEqual(response.body.result.models, ['gpt-6.1-sol', 'gpt-6-astra']);
  assert.deepEqual(calls, [{ appType: 'codex', id: 'codex-one', options: { force: true } }]);

  harness = createHarness({ providers: { getProvider: () => null }, relayModelCatalogRuntime: runtime });
  response = await host(harness.app, { op: 'relayModelsSync', appType: 'codex', id: 'ghost' });
  assert.deepEqual(response.body, { ok: true, found: false, available: true, result: null });

  harness = createHarness();
  response = await host(harness.app, { op: 'relayModelsSync', appType: 'codex', id: 'codex-one' });
  assert.deepEqual(response.body, { ok: true, found: true, available: false, result: null });
});

test('relay shares list, revoke and re-copy their sealed credential', async () => {
  const harness = createHarness();
  await host(harness.app, {
    op: 'relayShareCreate',
    appType: 'claude',
    id: 'claude-one',
    providerName: 'Claude One',
    publicBaseUrl: 'https://relay.example',
    relayBaseUrl: 'https://relay.example/claude-proxy/claude-one/remote',
    token: 'manual-secret',
  });

  let response = await host(harness.app, { op: 'relaySharesList', appType: 'claude', providerId: 'claude-one' });
  assert.equal(response.body.shares.length, 1);
  assert.equal(response.body.shares[0].status, 'active');
  assert.equal(JSON.stringify(response.body).includes('manual-secret'), false);

  response = await host(harness.app, { op: 'relayShareCodeFacts', id: 'abcdefghijklmnop' });
  assert.equal(response.body.found.ok, true);
  assert.equal(response.body.found.credential, 'mcr1.abcdefghijklmnop.manual-secret');
  assert.deepEqual(response.body.provider, { name: 'claude-one name' });
  assert.deepEqual(response.body.summary, { id: 'claude-one', appType: 'claude', name: 'Claude One' });

  response = await host(harness.app, { op: 'relayShareCodeFacts', id: 'missing' });
  assert.deepEqual(response.body, { ok: true, found: { ok: false, code: 'not_found' } });

  response = await host(harness.app, { op: 'relayShareRevoke', id: 'abcdefghijklmnop' });
  assert.equal(response.body.ok, true);
  assert.equal(response.body.share.status, 'revoked');
  response = await host(harness.app, { op: 'relayShareRevoke', id: 'missing' });
  assert.deepEqual(response.body, { ok: true, share: null });
});

test('relayImportFacts returns the provider, summary and stored import token', async () => {
  const harness = createHarness({
    providers: { getRelayImportToken: () => 'mcr1.fkcxUoqLAyIIVHvF.secret-value' },
    providerRouterRuntime: {
      getProviderSummary: () => ({
        id: 'imp', appType: 'claude', name: 'Claude 账号 · x · 远程共享', model: 'm1', modelOptions: ['m1', 'm2'],
        baseUrl: 'https://lender.example:3000/claude-proxy/claude-official-6dae/remote/v1',
      }),
    },
  });
  const response = await host(harness.app, { op: 'relayImportFacts', appType: 'claude', id: 'imp' });
  assert.deepEqual(response.body, {
    ok: true,
    provider: { name: 'imp name' },
    summary: {
      id: 'imp', appType: 'claude', name: 'Claude 账号 · x · 远程共享', model: 'm1', modelOptions: ['m1', 'm2'],
      baseUrl: 'https://lender.example:3000/claude-proxy/claude-official-6dae/remote/v1',
    },
    token: 'mcr1.fkcxUoqLAyIIVHvF.secret-value',
  });
});

test('normalizeId, providerSummary and defaultsPersist keep the live object identity', async () => {
  const calls = [];
  const harness = createHarness({
    providers: {
      normalizeOfficialProviderId(cli, id) {
        calls.push([cli, id]);
        return id === 'official-alias' ? 'official-canonical' : id;
      },
    },
    providerRouterRuntime: {
      getProviderSummary(appType, id) {
        calls.push([appType, id]);
        if (id !== 'claude-one') return null;
        return {
          id: 'claude-one', appType: 'claude', apiFormat: 'anthropic', protocol: 'anthropic',
          baseUrl: 'https://claude.example', hasToken: true, virtual: false,
        };
      },
    },
  });
  const live = harness.runtime.providerDefaults;

  let response = await host(harness.app, { op: 'defaultsGet' });
  assert.deepEqual(response.body, { ok: true, defaults: { claude: 'claude-one', codex: null } });

  // ① 段的归一化：前门送来的已是折叠后的 cli，宿主只回调 normalize。
  response = await host(harness.app, { op: 'normalizeId', cli: 'claude', id: 'official-alias' });
  assert.deepEqual(response.body, { ok: true, id: 'official-canonical' });
  // ⑤ 段的事实投影：规则需要的 6 个字段，布尔按真值语义。
  response = await host(harness.app, { op: 'providerSummary', appType: 'claude', id: 'claude-one' });
  assert.deepEqual(response.body, {
    ok: true,
    summary: {
      appType: 'claude', virtual: false, apiFormat: 'anthropic',
      protocol: 'anthropic', baseUrl: true, hasToken: true,
    },
  });
  // 全局池：appType=null 要传 undefined 给 getProviderSummary。
  response = await host(harness.app, { op: 'providerSummary', appType: null, id: 'missing' });
  assert.deepEqual(response.body, { ok: true, summary: null });
  assert.deepEqual(calls.at(-1), [undefined, 'missing']);

  response = await host(harness.app, { op: 'defaultsPersist', next: { claude: null, codex: 'codex-one' } });
  assert.deepEqual(response.body, { ok: true, defaults: { claude: null, codex: 'codex-one' } });
  assert.equal(harness.runtime.providerDefaults, live, 'the same object other routes already hold is updated');
  assert.deepEqual(harness.writes, [{
    file: '/runtime/provider-defaults.json',
    value: { claude: null, codex: 'codex-one' },
  }]);
});

test('defaultsPersist keeps best-effort persistence while redacting write failures', async () => {
  const logs = [];
  const harness = createHarness({
    atomicWriteJson() {
      throw new Error('/Users/alice/private/provider-defaults.json token=defaults-secret');
    },
    logger: { error(...args) { logs.push(args); }, warn() {} },
  });
  const response = await host(harness.app, { op: 'defaultsPersist', next: { codex: 'codex-one' } });
  assert.deepEqual(response.body, {
    ok: true,
    defaults: { claude: 'claude-one', codex: 'codex-one' },
  });
  assert.equal(logs.length, 1);
  assert.equal(logs[0].at(-1), 'save failed');
  assert.doesNotMatch(JSON.stringify(logs), /defaults-secret|\/Users\/alice/);
});

test('the host port cannot reach CPR lifecycle or CC-Switch write APIs', () => {
  let forbiddenRuntimeRead = false;
  const runtime = new Proxy({
    getProviderSummary: () => ({ id: 'claude-one', appType: 'claude' }),
  }, {
    get(target, property, receiver) {
      if (/takeover|restore/i.test(String(property))) forbiddenRuntimeRead = true;
      return Reflect.get(target, property, receiver);
    },
  });
  const harness = createHarness({ providerRouterRuntime: runtime });
  return host(harness.app, { op: 'defaultsGet' }).then(() => {
    assert.equal(forbiddenRuntimeRead, false);

    const providerSource = fs.readFileSync(path.join(__dirname, '..', 'native', 'addon', 'src', 'provider_management.rs'), 'utf8');
    const hostSource = fs.readFileSync(path.join(__dirname, '..', 'native', 'addon', 'src', 'providers_host_routes.rs'), 'utf8');
    assert.match(hostSource, /call\(providers\(s\)\?, c"importFromCcSwitch", &\[\]\)/);
    for (const source of [providerSource, hostSource]) {
      assert.doesNotMatch(source, /providerRouterRuntime\.[A-Za-z]*(?:takeover|restore)/i);
      assert.doesNotMatch(source, /(?:open|write|update|delete).*cc.?switch/i);
    }
  });
});

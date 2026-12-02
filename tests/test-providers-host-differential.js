'use strict';

// Frozen batch-32 host route is the oracle; no production route is loaded by it.
// Compare serialized responses, sync-vs-Promise contract and effect ordering.
const assert = require('node:assert/strict');
const test = require('node:test');
const binding = require('../src/native/binding');
const current = binding.providersHostRoutes;
const legacy = require('./helpers/frozen-batch32/providers-host');

function world(fault = {}) {
  const trace = [];
  const defaults = { claude: 'source', codex: null };
  const sessions = new Map([['s', { id: 's', cli: 'claude', provider: 'source', model: 'old', label: 'Session' }]]);
  const row = { id: 'source', appType: 'claude', name: 'Source', settingsConfig: { env: { ANTHROPIC_API_KEY: 'private', ANTHROPIC_MODEL: 'model' } } };
  const target = { id: 'target', appType: 'codex', name: 'Target' };
  const wrap = (name, action) => function (...args) {
    trace.push([name, ...args.map(value => value instanceof Map ? '<sessions>' : value)]);
    if (fault.name === name) {
      const error = Object.assign(new Error('token=private /Users/test/secret'), fault.error);
      if (fault.async) return Promise.reject(error);
      throw error;
    }
    return action(...args);
  };
  const deps = {
    isLocal: req => req.local !== false,
    now: () => 200000,
    logger: { warn: wrap('warn', () => {}) },
    claudeCmd: 'fixture-claude',
    persistedSessions: sessions,
    providerDefaults: defaults,
    defaultsOwner: {
      snapshot: wrap('snapshot', () => ({ ...defaults })),
      patch: wrap('patch', next => Object.assign(defaults, next)),
    },
    saveProviderDefaults: wrap('save', () => {}),
    findProviderReferences: wrap('references', () => fault.references || []),
    getAuxConfig: wrap('aux', () => ({})),
    getPort: wrap('port', () => 4321),
    validProviderId: () => ({ ok: true }),
    applySessionPatch: wrap('sessionPatch', (id, patch) => {
      if (fault.patchRejected) return { status: 400, body: { error: 'patch rejected' } };
      Object.assign(sessions.get(id), patch);
      const result = { status: 200, body: { model: 'new', deferred: true } };
      return fault.patchAsync ? Promise.resolve(result) : result;
    }),
    previewSessionPatch: wrap('preview', () => ({ status: 200, body: { model: 'new' } })),
    clearAuxProvider: wrap('clearAux', () => {}),
    providers: {
      WIRE_DEFAULT_MODEL: 'wire',
      getCcSwitchStatus: wrap('ccStatus', () => ({ available: true })),
      listProviders: wrap('list', () => fault.virtual ? [{ ...row, virtual: true }] : [row, target]),
      getProviderUsageStats: wrap('stats', () => ({ stats: { source: 2 } })),
      importFromCcSwitch: wrap('import', () => ({ imported: 1 })),
      createProvider: wrap('create', input => ({ id: 'created', ...input })),
      updateProvider: wrap('update', () => {}),
      deleteProvider: wrap('delete', () => !fault.deleteFalse),
      getProvider: wrap('get', (_app, id) => id === 'missing' ? null : id === 'target' ? target : row),
      claudeProbeRouteEnv: wrap('probeEnv', () => fault.noRoute ? null : { ANTHROPIC_BASE_URL: 'http://127.0.0.1:4321/probe' }),
      probeRelayModels: wrap('probe', async () => ({ tested: [{ model: 'm', sample: '\ud800', reason: 'token=private' }], accepted: ['m'] })),
      normalizeOfficialProviderId: wrap('normalize', (_cli, id) => id),
      getRelayImportToken: wrap('importToken', () => 'fixture-token'),
      isOfficialCodexOAuthProvider: wrap('isOfficial', () => !!fault.official),
      resolveCliRelayTarget: wrap('cliRelay', () => fault.cliRelay || null),
      resolveCodexDirectHttp: wrap('direct', () => ({ canDirect: true, model: 'm', modelOptions: ['m'] })),
    },
    providerRouterRuntime: {
      getProviderSummary: wrap('summary', () => ({ appType: 'claude', virtual: false, apiFormat: 'anthropic', protocol: 'anthropic', baseUrl: 'https://fixture', hasToken: true, private: 'hidden' })),
    },
    providerRelayShares: {
      create: wrap('shareCreate', async () => ({ share: { id: 'share' }, credential: 'fixture' })),
      list: wrap('shareList', async () => [{ id: 'share' }]),
      revoke: wrap('shareRevoke', async id => ({ id })),
      revokeProvider: wrap('revokeProvider', async () => {}),
      getCredential: wrap('credential', async id => id === 'missing' ? null : ({ ok: true, share: { appType: 'claude', providerId: 'source' } })),
    },
    relayModelCatalogRuntime: {
      refreshDue: wrap('refreshDue', async () => {}),
      syncProvider: wrap('sync', async () => ({ models: ['m'] })),
    },
    codexAccountModelCatalogRuntime: { refreshProvider: wrap('refreshProvider', async () => {}) },
  };
  if (fault.cache) {
    deps.providerLimitCache = {
      isAsync: !!fault.cacheAsync,
      prune: wrap('prune', async () => {}),
      get: wrap('limit', async () => ({ fetchedAt: 1, remaining: 0.5 })),
    };
    deps.limitRecorder = { liveKeys: wrap('liveKeys', () => ['claude:source']) };
  }
  return { deps, trace, defaults, sessions };
}

async function replay(api, spec) {
  const w = world(spec.fault);
  let handler;
  const routes = [];
  const mounted = api.mountProvidersHostRoute({ post(path, fn) { routes.push(path); handler = fn; } }, w.deps);
  assert.equal(mounted, undefined);
  assert.deepEqual(routes, ['/api/__host/providers']);
  const res = { statusCode: 200, jsonCalls: 0, status(code) { this.statusCode = code; return this; }, json(body) { this.jsonCalls++; this.body = body; return this; } };
  const result = handler({ body: structuredClone(spec.body), local: spec.local }, res);
  const asynchronous = !!result && typeof result.then === 'function';
  await result;
  return {
    response: JSON.stringify(res.body), status: res.statusCode, jsonCalls: res.jsonCalls,
    asynchronous, trace: JSON.stringify(w.trace), defaults: JSON.stringify(w.defaults),
    sessions: JSON.stringify([...w.sessions]),
  };
}

test('batch 32 provider host differential: all operations, failures and side effects', async t => {
  // Avoid real subscription files/virtual pools. Both owners use the same inert
  // native-service ports; the dispatch/projection under comparison is independent.
  const cache = binding.accountSubscriptionCache;
  t.mock.method(cache, 'ready', async () => {});
  t.mock.method(cache, 'project', () => []);
  t.mock.method(cache, 'snapshot', () => ({ accounts: [] }));
  t.mock.method(binding.virtualProvider, 'snapshot', () => ({ sync: true }));
  t.mock.method(binding.virtualProvider, 'snapshotAsync', async () => ({ sync: false }));
  const bodies = [
    null, [], 'bad', {}, { op: 'unknown' },
    ...['catalog', 'usageStats', 'import', 'create', 'update', 'deleteFacts', 'deleteExec',
      'probeFacts', 'probeExec', 'reassignFacts', 'reassignTarget', 'reassignExec',
      'relayShareFacts', 'relayShareCreate', 'relayModelsSync', 'relaySharesList',
      'relayShareRevoke', 'relayShareCodeFacts', 'relayImportFacts', 'speedtestFacts',
      'v1Providers', 'defaultsGet', 'normalizeId', 'providerSummary', 'defaultsPersist']
      .map(op => ({ op, appType: 'claude', id: 'source', candidates: ['m'], body: { name: 'Created' }, next: { codex: 'target' } })),
    { op: 'catalog', appType: ' codex ', cli: ' codex ' },
    { op: 'catalogRefresh', providerIds: ['a', null, 3, 'b'] },
    { op: 'probeExec', appType: 'claude', id: 'source', resultEncoding: 'json', candidates: ['m'] },
    { op: 'relayShareCodeFacts', id: 'missing' },
    { op: 'reassignTarget', targetProviderId: ' target ' },
    { op: 'reassignExec', appType: 'claude', id: 'source', targetProviderId: 'target', dryRun: 'true' },
    { op: 'reassignExec', appType: 'claude', id: 'missing' },
    { op: 'reassignExec', appType: 'claude', id: 'source', targetProviderId: 'missing' },
    { op: 'speedtestFacts', appType: 'codex', id: 'source' },
    { op: 'speedtestFacts', appType: 'claude', id: 'missing' },
  ];
  const specs = bodies.map(body => ({ body }));
  specs.push({ body: { op: 'create' }, local: false });
  for (const [op, name] of [
    ['usageStats', 'stats'], ['import', 'import'], ['create', 'create'], ['update', 'update'],
    ['deleteExec', 'delete'], ['probeExec', 'probe'], ['relayShareCreate', 'shareCreate'],
    ['relaySharesList', 'shareList'], ['relayShareRevoke', 'shareRevoke'],
    ['relayShareCodeFacts', 'credential'], ['relayModelsSync', 'sync'],
    ['speedtestFacts', 'direct'], ['v1Providers', 'list'], ['defaultsPersist', 'save'],
  ]) {
    const body = { op, appType: op === 'speedtestFacts' ? 'codex' : 'claude', id: 'source', next: { claude: 'new' } };
    specs.push({ body, fault: { name } });
    if (['probe', 'shareCreate', 'shareList', 'shareRevoke', 'credential', 'sync'].includes(name)) specs.push({ body, fault: { name, async: true } });
  }
  specs.push({ body: { op: 'import' }, fault: { name: 'import', error: { code: 'BAD CODE', reason: '/Users/test/secret' } } });
  specs.push({ body: { op: 'relayShareCreate' }, fault: { name: 'shareCreate', error: { code: 'RELAY_TOKEN_INVALID' } } });
  for (const fault of [{ noRoute: true }, { deleteFalse: true }, { name: 'revokeProvider', async: true }]) {
    specs.push({ body: { op: fault.noRoute ? 'probeExec' : 'deleteExec', appType: 'claude', id: 'source' }, fault });
  }
  for (const fault of [{}, { name: 'refreshDue' }, { name: 'refreshDue', async: true },
    { cache: true }, { cache: true, name: 'prune', async: true }, { cache: true, name: 'limit', async: true },
    { virtual: true }, { virtual: true, cache: true, cacheAsync: true }]) specs.push({ body: { op: 'catalog' }, fault });
  for (const fault of [{ official: true }, { cliRelay: { command: 'fixture' } }]) specs.push({ body: { op: 'speedtestFacts', appType: 'codex', id: 'source' }, fault });
  const references = [{ kind: 'default', cli: 'claude' }, { kind: 'main', sessionId: 's' }];
  for (const patchAsync of [false, true]) {
    for (const patchRejected of [false, true]) {
      // Current references disappear once the session patch has settled.
      specs.push({ body: { op: 'deleteExec', appType: 'claude', id: 'source', references }, fault: { patchAsync, patchRejected } });
      specs.push({ body: { op: 'reassignExec', appType: 'claude', id: 'source', targetProviderId: 'target' }, fault: { patchAsync, patchRejected, references } });
    }
  }
  specs.push({ body: { op: 'deleteExec', appType: 'claude', id: 'source', references }, fault: { name: 'save' } });
  for (const [index, spec] of specs.entries()) {
    assert.deepEqual(await replay(current, spec), await replay(legacy, spec), `case ${index}: ${JSON.stringify(spec)}`);
  }
  assert.ok(specs.length >= 80, 'the full host operation corpus must remain registered');
});

test('provider host validation and public exports match the frozen contract', () => {
  for (const value of [null, undefined, 0, '', [], {}]) {
    for (const api of [current, legacy]) {
      assert.throws(() => api.mountProvidersHostRoute(value, {}), TypeError);
    }
  }
  for (const key of ['findProviderReferences', 'providers', 'providerDefaults', 'defaultsOwner', 'providerRelayShares', 'claudeCmd']) {
    const messages = [current, legacy].map(api => {
      const { deps } = world(); deps[key] = null;
      try { api.mountProvidersHostRoute({ post() {} }, deps); } catch (e) { return [e.name, e.message]; }
      assert.fail('invalid dependency accepted');
    });
    assert.deepEqual(messages[0], messages[1]);
  }
  for (const value of [null, {}, { message: '/Users/test/private token=abc', code: 'bad code', reason: '\ud800' }]) {
    assert.equal(JSON.stringify(current.importErrorDto(value)), JSON.stringify(legacy.importErrorDto(value)));
    assert.equal(current.publicError(value, 'fallback'), legacy.publicError(value, 'fallback'));
    assert.equal(current.publicText(value, 'fallback'), legacy.publicText(value, 'fallback'));
  }
});


test('the provider host oracle remains frozen at the batch-32 baseline', () => {
  const fs = require('node:fs');
  const crypto = require('node:crypto');
  const source = fs.readFileSync(require.resolve('./helpers/frozen-batch32/providers-host'), 'utf8')
    .replaceAll("require('../../../src/native/binding')", "require('../native/binding')")
    .replace("require('../frozen-batch34/force-detach')", "require('../providers/force-detach')")
    .replace("require('../frozen-batch34/provider-reassign')", "require('../provider-reassign')");
  assert.equal(crypto.createHash('sha256').update(source).digest('hex'),
    '3af1f9c3e4261ca94e93e21a1ea2ca76a37b4868ad0559a841e956376bb5ebcb');
});


test('batch 34 detachment sequencing matches frozen pre-retirement orchestration', async () => {
  const frozen = require('./helpers/frozen-batch34/force-detach');
  async function run(api, mode) {
    const trace = [];
    const sessions = new Map([['s', { name: 'S', provider: 'p', subagent: { providerId: 'p' },
      providerSelection: { mode: 'auto', candidates: ['p', 'a', 'b'].map(providerId => ({ providerId })) } }]]);
    let attempts = 0;
    const options = {
      providerId: 'p', sessions,
      references: [{ kind: 'main', sessionId: 's' }, { kind: 'default', cli: 'claude' },
        { kind: 'aux', protocol: 'openai' }, { kind: 'subagent', sessionId: 's' }, { kind: 'main', sessionId: 'missing' }],
      clearDefault(cli) { trace.push(['default', cli]); if (mode === 'defaultThrow') throw new Error('default'); },
      clearAuxProvider(id) { trace.push(['aux', id]); },
      applySessionPatch(id, patch) {
        trace.push(['patch', id, structuredClone(patch)]);
        attempts++;
        if (mode === 'throw') throw new Error('patch');
        if (mode === 'reject') return Promise.reject(new Error('rejected'));
        const bad = mode === 'failed' || (mode === 'retry' && attempts === 1);
        const result = { status: bad ? 400 : 200, body: bad ? { error: 'x'.repeat(210) } : { deferred: true } };
        if (!bad && mode !== 'changed') Object.assign(sessions.get(id), patch);
        if (mode === 'sync') return result;
        if (mode === 'thenable') return { then(resolve) { trace.push(['thenable']); resolve(result); } };
        return Promise.resolve(result);
      },
      currentReferences() { trace.push(['references']); return mode === 'changed' ? [{ kind: 'main', sessionId: 's' }] : []; },
    };
    const promise = api.detachProviderReferences(options);
    assert.equal(typeof promise.then, 'function');
    const immediate = structuredClone(trace);
    let result;
    try { result = await promise; } catch (error) { result = { error: error.message }; }
    return { immediate, trace, result, sessions: [...sessions] };
  }
  for (const mode of ['sync', 'async', 'retry', 'failed', 'throw', 'reject', 'defaultThrow', 'changed', 'thenable']) {
    assert.deepEqual(await run(binding.providerForceDetach, mode), await run(frozen, mode), mode);
  }
});

test('force-detach production entry is retired and native orchestration is wired', () => {
  const fs = require('node:fs');
  const path = require('node:path');
  const root = path.join(__dirname, '..');
  assert.equal(fs.existsSync(path.join(root, 'src/providers/force-detach.js')), false);
  const ports = fs.readFileSync(path.join(root, 'native/addon/src/host_bridge_ports/management.rs'), 'utf8');
  assert.match(ports, /c"providerForceDetach"\)\?\s*\.get\(c"detachProviderReferences"\)/);
  const rust = fs.readFileSync(path.join(root, 'native/addon/src/provider_registry.rs'), 'utf8');
  assert.ok(rust.includes('pub fn provider_force_detach_api'));
  assert.ok(rust.includes('provider references changed during detachment'));
});


test('batch 34 detachment orchestration fixture is frozen', () => {
  const fs = require('node:fs');
  const crypto = require('node:crypto');
  const source = fs.readFileSync(require.resolve('./helpers/frozen-batch34/force-detach'), 'utf8')
    .replace("require('../../../src/native/binding')", "require('../native/binding')");
  assert.equal(crypto.createHash('sha256').update(source).digest('hex'),
    '00a6e63338fab66bf0dc072479b920415dcd6e4588bce7df784a417cf59a6ea1');
});

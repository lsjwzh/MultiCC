'use strict';

// PATCH /api/sessions/:id — provider/model save semantics for provider-less
// OpenCode sessions ("default provider" = the CLI's native config, e.g. the
// OpenCode Go subscription provider in ~/.config/opencode/opencode.json).
//
// Regression: the AI-config dialog always submits provider+model together.
// For an opencode session saving provider='' with a native `opencodego/<model>`
// pick, the provider branch used to validate the model against the legacy
// claude pool (appTypeForCli('opencode') === 'claude') and wipe it back to
// null — every save landed on "Default | Default" and OpenCode Go models
// were unselectable. Provider-less OpenCode/ZCode sessions must keep their
// native model ids untouched; managed-provider saves keep the old
// compatibility enforcement.

const assert = require('node:assert/strict');
const test = require('node:test');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'opencode-go-'));
process.env.MULTICC_DATA_DIR = path.join(tmpRoot, 'data');
process.env.HOME = path.join(tmpRoot, 'home');
fs.mkdirSync(process.env.MULTICC_DATA_DIR, { recursive: true });
fs.mkdirSync(process.env.HOME, { recursive: true });

const providers = require('../src/native/binding').providersHost;
const { createSessionPolicy } = require('../src/native/binding').sessionPolicy;
const { createSessionProfileRoutes } = require('../src/native/binding').sessionProfileRoutes;

const MANAGED = {
  id: 'prov-1', appType: 'claude', name: 'Zhipu GLM',
  model: 'glm-5', modelOptions: ['glm-5'], aliasOnly: false,
  baseUrl: 'https://open.example.test/v1', hasToken: true, isOfficial: false,
};
const BACKUP = {
  id: 'prov-2', appType: 'claude', name: 'Backup', apiFormat: 'anthropic',
  model: 'glm-4', modelOptions: ['glm-4'], compatibleClis: ['claude', 'opencode'],
  baseUrl: 'https://backup.example.test/v1', hasToken: true, isOfficial: false,
};

function fakeApp() {
  const routes = new Map();
  const register = method => (route, handler) => routes.set(`${method} ${route}`, handler);
  return { routes, patch: register('PATCH'), post: register('POST') };
}

function invoke(handler, { params = {}, body = {} } = {}) {
  const response = { statusCode: 200, body: undefined };
  const res = {
    status(code) { response.statusCode = code; return this; },
    json(value) { response.body = value; return this; },
  };
  handler({ params, body }, res);
  return response;
}

function fixture(session, activity = {}, catalog = []) {
  const persistedSessions = new Map([['s1', session]]);
  const effects = { events: [], closes: 0, workspaceBroadcasts: 0, chatBroadcasts: 0, syncs: 0 };
  const providerRouterRuntime = {
    getProviderSummary: (_type, id) => catalog.find(p => p.id === id) || (id === 'prov-1' ? MANAGED : null),
  };
  const sessionPolicy = createSessionPolicy({
    providerRouter: providerRouterRuntime,
    providers: { appTypeForCli: providers.appTypeForCli },
    env: {},
    homeDir: () => process.env.HOME,
  });
  const app = fakeApp();
  createSessionProfileRoutes({
    persistedSessions,
    directories: new Map([['d1', { id: 'd1', path: '/tmp/d1' }]]),
    sessionPersistence: {
      begin: () => {
        const before = JSON.parse(JSON.stringify(session));
        return { commit() {}, rollback() {
          for (const key of Object.keys(session)) delete session[key];
          Object.assign(session, before);
        } };
      },
      mutate: (_reason, fn) => fn(),
    },
    sessionPolicy,
    providers: {
      appTypeForCli: providers.appTypeForCli,
      listProviders: () => [{ ...MANAGED, apiFormat: 'anthropic', compatibleClis: ['claude', 'opencode'] }, BACKUP],
      providerSupportsCli: (provider, cli) => provider.compatibleClis.includes(cli),
      modelValidForProvider: (_appType, providerId, model) => {
        const provider = [...catalog, MANAGED, BACKUP].find(item => item.id === providerId);
        if (provider?.appType === 'codex') return providers.modelValidForProvider('codex', providerId, model, provider);
        return !model || !!provider?.modelOptions.includes(model);
      },
      codexProviderProxyable: providers.codexProviderProxyable,
      synchronizeCodexSessionRoute: () => { effects.syncs++; },
      CODEX_HOMES_DIR: providers.CODEX_HOMES_DIR,
    },
    providerRouterRuntime,
    getChatStream: () => ({ close() { effects.closes += 1; } }),
    getChatState: () => activity,
    hasLiveBackgroundTasks: () => activity.background === true,
    validProviderId: (_cli, id) => (catalog.some(p => p.id === id) || id === '' || id === 'prov-1' || id === 'prov-2'
      ? { ok: true, value: id || null }
      : { ok: false }),
    asyncHandler: handler => handler,
    appendEvent: (...args) => effects.events.push(args),
    workspaceBroadcast: () => { effects.workspaceBroadcasts += 1; },
    chatBroadcast: () => { effects.chatBroadcasts += 1; },
    getTaskState: () => null,
    rememberActiveCliState: () => {},
    buildHandoffCheckpoint: () => ({ createdAt: 0 }),
    cliStateSummary: () => ({}),
    cliAvailabilitySummary: () => ({}),
    cliHandoffSummary: () => null,
    createSessionRecord: async () => ({ ok: false, error: 'unused' }),
    loadChatHistory: () => [],
    newChatMsgId: () => 'm1',
    mergeHistory: async () => {},
    getFolderMemory: () => ({ sessionDir: () => path.join(tmpRoot, 'mem') }),
    getCliSwitchGitSnapshot: () => async () => ({}),
  }).mountRoutes(app);
  return { session, effects, sessionPolicy, handler: app.routes.get('PATCH /api/sessions/:id') };
}

test('opencode session keeps its native OpenCode Go model when saving the default provider', () => {
  const { session, handler } = fixture({
    id: 's1', dirId: 'd1', cli: 'opencode', kind: 'chat', provider: null, model: null,
  });
  const res = invoke(handler, {
    params: { id: 's1' },
    body: { provider: '', model: 'opencodego/glm-5.2', effort: '', agent: null },
  });
  assert.equal(res.statusCode, 200);
  assert.equal(session.model, 'opencodego/glm-5.2');
  assert.equal(res.body.effectiveModel, 'opencodego/glm-5.2');
});

test('OpenCode native profile changes publish the catalog display name', () => {
  for (const [id, name] of [['opencodego', 'OpenCode Go'], ['custom-id', 'OpenCode · custom-id']]) {
    const provider = 'opencode-native:' + id;
    const { session, handler, effects } = fixture({
      id: 's1', dirId: 'd1', cli: 'opencode', kind: 'chat', label: '会话', provider: null, model: null,
    }, {}, [{ id: provider, name: 'managed catalog label', modelOptions: [] }]);
    const res = invoke(handler, { params: { id: 's1' }, body: { provider } });
    assert.equal(res.statusCode, 200);
    assert.equal(session.provider, provider);
    assert.deepEqual(effects.events.filter(event => event[1] === 'session_provider_changed'),
      [['d1', 'session_provider_changed', '会话 → ' + name, 's1']]);
  }
});

test('opencode session saving default provider with empty model clears to CLI default', () => {
  const { session, handler } = fixture({
    id: 's1', dirId: 'd1', cli: 'opencode', kind: 'chat', provider: null, model: 'opencodego/glm-5.2',
  });
  const res = invoke(handler, { params: { id: 's1' }, body: { provider: '', model: '' } });
  assert.equal(res.statusCode, 200);
  assert.equal(session.model, null);
});

test('opencode provider-only PATCH back to default still resets the model', () => {
  const { session, handler } = fixture({
    id: 's1', dirId: 'd1', cli: 'opencode', kind: 'chat', provider: 'prov-1', model: 'glm-5',
  });
  const res = invoke(handler, { params: { id: 's1' }, body: { provider: '' } });
  assert.equal(res.statusCode, 200);
  assert.equal(session.provider, null);
  assert.equal(session.model, null);
});

test('claude session on the default login still rejects non-claude wire models', () => {
  const { session, handler } = fixture({
    id: 's1', dirId: 'd1', cli: 'claude', kind: 'chat', provider: null, model: null,
  });
  const res = invoke(handler, { params: { id: 's1' }, body: { provider: '', model: 'gpt-5' } });
  assert.equal(res.statusCode, 200);
  assert.notEqual(session.model, 'gpt-5');
});

test('opencode session bound to a managed provider keeps model compatibility enforcement', () => {
  const kept = fixture({
    id: 's1', dirId: 'd1', cli: 'opencode', kind: 'chat', provider: null, model: null,
  });
  const okRes = invoke(kept.handler, {
    params: { id: 's1' }, body: { provider: 'prov-1', model: 'glm-5' },
  });
  assert.equal(okRes.statusCode, 200);
  assert.equal(kept.session.model, 'glm-5');

  const stale = fixture({
    id: 's1', dirId: 'd1', cli: 'opencode', kind: 'chat', provider: null, model: null,
  });
  const staleRes = invoke(stale.handler, {
    params: { id: 's1' }, body: { provider: 'prov-1', model: 'not-served-here' },
  });
  assert.equal(staleRes.statusCode, 200);
  assert.equal(stale.session.model, 'glm-5'); // replaced with the provider's primary
});

test('session PATCH persists a validated Auto Provider pool while retaining a concrete fallback', () => {
  const { session, effects, handler } = fixture({
    id: 's1', dirId: 'd1', cli: 'claude', kind: 'chat', provider: 'prov-1', model: 'glm-5',
  });
  const providerSelection = {
    version: 1, mode: 'auto', protocol: 'anthropic', maxAttempts: 2, sticky: true,
    candidates: [
      { providerId: 'prov-1', model: 'glm-5', priority: 1 },
      { providerId: 'prov-2', model: 'glm-4', priority: 2 },
    ],
  };
  const res = invoke(handler, {
    params: { id: 's1' },
    body: { provider: 'prov-1', model: 'glm-5', providerSelection },
  });
  assert.equal(res.statusCode, 200);
  assert.equal(session.provider, 'prov-1');
  assert.equal(session.providerSelection.mode, 'auto');
  assert.deepEqual(res.body.providerSelection.candidates.map(item => item.providerId), ['prov-1', 'prov-2']);

  const beforeInvalid = structuredClone(session);
  const effectsBeforeInvalid = structuredClone(effects);
  const invalidFallback = invoke(handler, {
    params: { id: 's1' },
    body: { label: 'must-not-stick', model: 'glm-4', provider: '', providerSelection },
  });
  assert.equal(invalidFallback.statusCode, 400);
  assert.match(invalidFallback.body.error, /fallback must be an enabled candidate/);
  assert.deepEqual(session, beforeInvalid, 'invalid Auto/provider combination performs no session mutation');
  assert.deepEqual(effects, effectsBeforeInvalid, 'invalid Auto/provider combination emits no event and closes no stream');

  const selectionOnly = invoke(handler, {
    params: { id: 's1' }, body: { providerSelection },
  });
  assert.equal(selectionOnly.statusCode, 200);
  assert.equal(session.provider, 'prov-1');
  assert.equal(session.model, 'glm-5');

  const manual = invoke(handler, { params: { id: 's1' }, body: { provider: 'prov-2' } });
  assert.equal(manual.statusCode, 200);
  assert.equal(session.providerSelection, null, 'legacy/manual provider PATCH exits Auto mode');
});

test('selection-only PATCH derives the concrete fallback from priority, not array order', () => {
  const { session, handler } = fixture({
    id: 's1', dirId: 'd1', cli: 'claude', kind: 'chat', provider: 'prov-1', model: 'glm-5',
  });
  const res = invoke(handler, {
    params: { id: 's1' },
    body: {
      providerSelection: {
        version: 1, mode: 'auto', protocol: 'anthropic', maxAttempts: 2, sticky: true,
        candidates: [
          { providerId: 'prov-1', model: 'glm-5', priority: 20 },
          { providerId: 'prov-2', model: 'glm-4', priority: 1 },
        ],
      },
    },
  });
  assert.equal(res.statusCode, 200);
  assert.equal(session.provider, 'prov-2');
  assert.equal(session.model, 'glm-4');
});


test('active provider edits validate and persist the latest desired settings without touching the runner', () => {
  const { session, handler, effects } = fixture({ id: 's1', dirId: 'd1', kind: 'chat',
    cli: 'claude', provider: null, model: 'old-model', cliSessionId: 'old-native' }, { isStreaming: true });
  const patch = body => invoke(handler, { params: { id: 's1' }, body });
  let res = patch({ provider: 'prov-1', model: 'glm-5', effort: 'high' });
  assert.equal(res.statusCode, 200); assert.equal(res.body.deferred, true);
  assert.equal(session.provider, null); assert.equal(session.model, 'old-model');
  assert.equal(session.cliSessionId, 'old-native'); assert.equal(effects.closes, 0);
  assert.equal(session.pendingConfiguration.profile.provider, 'prov-1');
  res = patch({ effort: 'low' });
  assert.equal(res.statusCode, 200);
  assert.equal(session.pendingConfiguration.profile.effort, 'low');
  assert.equal(session.pendingConfiguration.profile.provider, 'prov-1');
  const saved = JSON.stringify(session);
  assert.equal(patch({ provider: 'bad', label: 'must-not-save' }).statusCode, 400);
  assert.equal(patch({ model: 'invalid model' }).statusCode, 400);
  assert.equal(patch({ subagent: { providerId: 'prov-1', model: '' } }).statusCode, 400);
  assert.equal(JSON.stringify(session), saved); assert.equal(effects.closes, 0);
});

test('provider edits after a queued CLI switch validate against the target CLI and keep fresh intent', () => {
  const { session, handler, effects } = fixture({ id: 's1', dirId: 'd1', kind: 'chat',
    cli: 'claude', model: 'old-model', pendingConfiguration: { cli: 'opencode', fresh: true,
      profile: { provider: null, model: null, effort: null, agent: null, subagent: null } } }, { isStreaming: true });
  const res = invoke(handler, { params: { id: 's1' }, body: { model: 'opencodego/glm-5.2', provider: '' } });
  assert.equal(res.statusCode, 200); assert.equal(res.body.cli, 'claude');
  assert.equal(session.model, 'old-model'); assert.equal(effects.closes, 0);
  assert.equal(session.pendingConfiguration.cli, 'opencode'); assert.equal(session.pendingConfiguration.fresh, true);
  assert.equal(session.pendingConfiguration.profile.model, 'opencodego/glm-5.2');
});

const CODEX_OFFICIAL = { id: 'codex-official', appType: 'codex', isOfficial: true,
  model: '', modelOptions: ['gpt-5.4'], name: 'Codex official' };

test('Codex provider switch with a blank model pins the new default before resuming DeepSeek history', () => {
  for (const cli of ['codex', 'codex-exp']) {
    const { session, handler, sessionPolicy } = fixture({ id: 's1', dirId: 'd1', cli, kind: 'chat',
      provider: 'prov-1', model: 'deepseek-flash', reportedModel: 'deepseek-flash', cliSessionId: 'native-ds' }, {}, [CODEX_OFFICIAL]);
    const res = invoke(handler, { params: { id: 's1' }, body: { provider: 'codex-official', model: '' } });
    assert.equal(res.statusCode, 200);
    assert.equal(session.model, 'gpt-5.4');
    assert.equal(res.body.effectiveModel, 'gpt-5.4');
    assert.equal(session.cliSessionId, 'native-ds', 'keep conversation history');
    const adapter = cli === 'codex'
      ? require('../src/native/binding').codexAdapter.createCodexAdapter({ cmd: 'codex', ...sessionPolicy })
      : require('../src/native/binding').codexAppAdapter.createCodexExpAdapter(sessionPolicy);
    const invocation = adapter.buildInvocation({ spawnOpts: { rawModel: session.model },
      historyHandle: { isFirstTurn: false, cliSessionId: session.cliSessionId },
      contextLayers: [], userText: 'continue', suffix: '' });
    assert.ok(invocation.args.includes('model="gpt-5.4"'));
    assert.ok(invocation.args.includes('native-ds'));
    assert.ok(!invocation.args.some(arg => arg.includes('deepseek')));

  }
});

test('Codex switch preserves an explicitly chosen hidden official model', () => {
  const { session, handler } = fixture({ id: 's1', dirId: 'd1', cli: 'codex', kind: 'chat',
    provider: 'prov-1', model: 'deepseek-flash' }, {}, [CODEX_OFFICIAL]);
  const res = invoke(handler, { params: { id: 's1' }, body: { provider: 'codex-official', model: 'gpt-hidden' } });
  assert.equal(res.statusCode, 200);
  assert.equal(session.model, 'gpt-hidden');
});

test('busy Codex switch stages the new default while retaining the active DeepSeek route', () => {
  const { session, handler } = fixture({ id: 's1', dirId: 'd1', cli: 'codex-exp', kind: 'chat',
    provider: 'prov-1', model: 'deepseek-flash', cliSessionId: 'native-ds' }, { isStreaming: true }, [CODEX_OFFICIAL]);
  const res = invoke(handler, { params: { id: 's1' }, body: { provider: 'codex-official', model: '' } });
  assert.equal(res.statusCode, 200);
  assert.equal(session.model, 'deepseek-flash');
  assert.equal(session.pendingConfiguration.profile.model, 'gpt-5.4');
});

test('missing official default rejects the switch before migrating native history', () => {
  for (const provider of ['prov-1', 'codex-official']) {
    const input = { id: 's1', dirId: 'd1', cli: 'codex', kind: 'chat', provider,
      model: 'deepseek-flash', cliSessionId: 'native-ds' };
    const { session, handler, effects } = fixture({ ...input }, {}, [{ ...CODEX_OFFICIAL, modelOptions: [] }]);
    const res = invoke(handler, { params: { id: 's1' }, body: { provider: 'codex-official', model: '' } });
    assert.equal(res.statusCode, 400);
    assert.equal(res.body.code, 'codex_official_model_required');
    assert.deepEqual(session, input);
    assert.equal(effects.syncs, 0);
  }
});

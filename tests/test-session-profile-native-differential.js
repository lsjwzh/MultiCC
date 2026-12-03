'use strict';

// Exact batch-27 profile oracle, independent of the older gateway-route oracle.
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const crypto = require('node:crypto');
const native = require('../src/native/binding').sessionProfileRoutes;
const legacy = require('./helpers/frozen-session-profile-batch27');
const clone = value => structuredClone(value);

function fixture(api, initial = {}, options = {}) {
  const session = { id: 's1', dirId: 'd1', cli: 'claude', kind: 'chat', ...clone(initial) };
  const records = new Map([['s1', session]]);
  const trace = [], routes = new Map();
  const note = (name, ...args) => trace.push([name, ...clone(args)]);
  const deps = {
    persistedSessions: records, directories: new Map([['d1', { id: 'd1' }]]),
    cliKeyAccounts: { has: () => false },
    sessionPersistence: {
      begin(reason) {
        note('begin', reason); const before = clone(session);
        return { commit() { note('commit'); }, rollback() {
          note('rollback'); for (const key of Object.keys(session)) delete session[key];
          Object.assign(session, clone(before));
        } };
      },
      mutate(reason, fn) { note('mutate', reason); return fn(); },
    },
    sessionPolicy: {
      normalizeEffort: value => ['low', 'high', null].includes(value) ? value : undefined,
      validEffortForCli: () => true, effectiveSessionEffort: s => s.effort || null,
      effortLabel: value => value || 'default', normalizeCliAgent: (_cli, value) => value,
      providerDefaultModel: () => 'new-model', effectiveSessionModel: s => s.model || null,
      serializeSubagent: value => value || null,
    },
    providers: {
      appTypeForCli: cli => cli.startsWith('codex') ? 'codex' : 'claude',
      modelValidForProvider: () => true, codexProviderProxyable: () => true,
      synchronizeCodexSessionRoute(route) { note('synchronize', route); return options.synchronize?.(session) || {}; },
      CODEX_HOMES_DIR: '/unused',
    },
    providerRouterRuntime: { getProviderSummary: () => null },
    getChatStream: () => ({ close: id => note('close', id) }),
    getChatState: () => options.busy ? { isStreaming: true } : null,
    hasLiveBackgroundTasks: () => false,
    validProviderId: (_cli, id) => id === 'missing' ? { ok: false } : { ok: true, value: id || null },
    asyncHandler: fn => fn,
    appendEvent: (...args) => note('event', ...args),
    workspaceBroadcast: (...args) => note('workspace', ...args),
    chatBroadcast: (...args) => note('chat', ...args),
    getTaskState: () => null,
    rememberActiveCliState: s => note('remember', s.id, s.provider, s.cliSessionId),
    buildHandoffCheckpoint: input => { note('checkpoint', input); return { createdAt: 42 }; },
    cliStateSummary: () => ({}), cliAvailabilitySummary: () => [], cliHandoffSummary: () => null,
    createSessionRecord: input => {
      note('create', input);
      return Promise.resolve({ ok: true, id: 'new', session: { ...input, id: 'new', dirId: 'd1' } });
    },
    loadChatHistory: () => [{ id: 'm0', role: 'assistant', content: 'answer', taskId: 'old-task', ts: 1 }],
    newChatMsgId: () => 'meta', mergeHistory: (...args) => { note('history', ...args); return Promise.resolve(); },
    getFolderMemory: () => ({ sessionDir: s => path.join(options.memoryRoot || '/unused', s.id) }),
    getCliSwitchGitSnapshot: () => async s => { note('snapshot', s.id); return {}; },
  };
  if (api === native) {
    const { hostSessionProfilePorts } = require('../src/native/binding').getNative();
    const chatSessions = { get: deps.getChatState };
    const historyRuntime = { mergeHistory: deps.mergeHistory };
    Object.assign(deps, hostSessionProfilePorts({
      chatSessions,
      getHistoryRuntime: () => historyRuntime,
      cliSwitchGitSnapshot: deps.getCliSwitchGitSnapshot(),
    }));
  }
  const apiRoutes = api.createSessionProfileRoutes(deps).mountRoutes({
    post: (p, fn) => routes.set('POST ' + p, fn), patch: (p, fn) => routes.set('PATCH ' + p, fn),
  });
  return { session, trace, routes, ...apiRoutes };
}

for (const [name, initial, patch, options] of [
  ['rename and stream order', {}, { label: '新的名字', model: 'new-model', autoCommit: true }, {}],
  ['rollback after earlier effects', {}, { label: 'must rollback', model: 'bad model' }, {}],
  ['effort rejection rollback', {}, { model: 'new-model', effort: 'bad' }, {}],
  ['pending configuration', {}, { provider: 'p2', label: 'queued', effort: 'high' }, { busy: true }],
  ['synchronous Codex preparation', { cli: 'codex', cliSessionId: 'native', provider: 'p1' }, { provider: 'p2' }, {}],
  ['asynchronous Codex preparation', { cli: 'codex', cliSessionId: 'native', provider: 'p1' }, { provider: 'p2' }, { synchronize: () => Promise.resolve({ nativeSessionExists: false }) }],
  ['stale preparation', { cli: 'codex', cliSessionId: 'native', provider: 'p1' }, { provider: 'p2' }, { synchronize: s => Promise.resolve().then(() => { s.model = 'changed'; return {}; }) }],
  ['safe preparation rejection', { cli: 'codex', cliSessionId: 'native', provider: 'p1' }, { provider: 'p2' }, { synchronize: () => Promise.reject(Object.assign(new Error('ambiguous'), { code: 'CODEX_SESSION_AMBIGUOUS', status: 409, safe: true })) }],
]) {
  test('profile frozen differential: ' + name, async t => {
    t.mock.timers.enable({ apis: ['Date'], now: Date.UTC(2025, 0, 1) });
    const views = [];
    for (const api of [legacy, native]) {
      const f = fixture(api, initial, options);
      const result = f.applySessionPatch('s1', clone(patch));
      const promise = typeof result?.then === 'function';
      views.push({ promise, result: await result, session: f.session, trace: f.trace, routes: [...f.routes.keys()] });
    }
    assert.deepEqual(views[1], views[0]);
  });
}

test('profile preview preserves live state and has the same detached draft', () => {
  const views = [legacy, native].map(api => {
    const f = fixture(api, { provider: 'p1' });
    const result = f.previewSessionPatch('s1', { provider: 'p2', label: 'preview' });
    assert.equal(f.session.provider, 'p1');
    assert.equal(f.trace.some(([name]) => ['begin', 'close', 'event', 'workspace', 'chat'].includes(name)), false);
    return { result, session: f.session, trace: f.trace };
  });
  assert.deepEqual(views[1], views[0]);
});

test('profile fork preserves transcript, checkpoint ordering and hidden-file exclusion', async () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'profile-native-diff-'));
  const now = Date.now, random = crypto.randomBytes;
  Date.now = () => 42;
  crypto.randomBytes = n => Buffer.alloc(n, 7);
  try {
    const views = [];
    for (const api of [legacy, native]) {
      fs.mkdirSync(path.join(root, 's1', 'notes'), { recursive: true });
      fs.writeFileSync(path.join(root, 's1', 'notes', 'memo.md'), 'memory');
      fs.writeFileSync(path.join(root, 's1', '.handoff-provider.json'), 'private');
      const f = fixture(api, { provider: 'p1' }, { memoryRoot: root });
      const response = { statusCode: 200, status(n) { this.statusCode = n; return this; }, json(v) { this.body = v; return this; } };
      await f.routes.get('POST /api/sessions/:id/fork')({ params: { id: 's1' }, body: {} }, response);
      assert.equal(fs.readFileSync(path.join(root, 'new', 'notes', 'memo.md'), 'utf8'), 'memory');
      assert.equal(fs.existsSync(path.join(root, 'new', '.handoff-provider.json')), false);
      views.push({ status: response.statusCode, body: response.body, trace: f.trace });
      fs.rmSync(path.join(root, 'new'), { recursive: true });
    }
    assert.deepEqual(views[1], views[0]);
  } finally {
    Date.now = now; crypto.randomBytes = random;
    fs.rmSync(root, { recursive: true, force: true });
  }
});

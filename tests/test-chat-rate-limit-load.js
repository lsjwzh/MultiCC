'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const RATE_LIMIT_PATH = path.join(__dirname, '..', 'public', 'chat-rate-limit.js');
const QUOTA_VIEW_PATH = path.join(__dirname, '..', 'public', 'quota-bar-view.js');
const EVENT_CTRL_PATH = path.join(__dirname, '..', 'public', 'chat-event-controller.js');

function makeElement(id) {
  return {
    id,
    textContent: '',
    title: '',
    onclick: null,
    style: { display: 'none', color: '', cursor: '' },
    dataset: {},
  };
}

function makeDeferred() {
  let resolve, reject;
  const promise = new Promise((res, rej) => { resolve = res; reject = rej; });
  return { promise, resolve, reject };
}

function loadRateLimitHarness(fetchImpl, session = 'task-test', schedule = () => 0) {
  const elements = {
    'claude-rate-limit-bar': makeElement('claude-rate-limit-bar'),
    'usage-balance-bar': makeElement('usage-balance-bar'),
    'agy-quota-bar': makeElement('agy-quota-bar'),
    'opencode-quota-bar': makeElement('opencode-quota-bar'),
    'qoder-quota-bar': makeElement('qoder-quota-bar'),
    'codex-quota-bar': makeElement('codex-quota-bar'),
    'ark-quota-bar': makeElement('ark-quota-bar'),
    'kimi-quota-bar': makeElement('kimi-quota-bar'),
  };
  const storageMap = new Map();
  const localStorage = {
    getItem: (k) => (storageMap.has(k) ? storageMap.get(k) : null),
    setItem: (k, v) => { storageMap.set(k, String(v)); },
    removeItem: (k) => { storageMap.delete(k); },
  };
  const context = {
    URL,
    URLSearchParams,
    Date,
    Number,
    Math,
    JSON,
    Object,
    Array,
    String,
    Boolean,
    Promise,
    setTimeout: schedule,
    clearTimeout: () => {},
    localStorage,
    location: { search: `?session=${encodeURIComponent(session)}` },
    document: {
      getElementById: (id) => elements[id] || null,
    },
    fetch: fetchImpl,
    getLang: () => 'zh',
  };
  context.window = context;
  context.globalThis = context;
  vm.createContext(context);
  vm.runInContext(fs.readFileSync(QUOTA_VIEW_PATH, 'utf8'), context, { filename: QUOTA_VIEW_PATH });
  vm.runInContext(fs.readFileSync(RATE_LIMIT_PATH, 'utf8'), context, { filename: RATE_LIMIT_PATH });
  return { api: context.MultiCCChatRateLimit, elements, storageMap };
}

function jsonResponse(payload) {
  return Promise.resolve({
    ok: true,
    status: 200,
    json: () => Promise.resolve(payload),
  });
}

test('Qoder keeps checking after opening Chrome until the credits arrive', async () => {
  const timers = [];
  const flush = () => new Promise(resolve => setImmediate(resolve));
  const needsLogin = { status: 'needs_login', bar: { text: '需登录', action: 'login' } };
  const credits = { status: 'ok', fetchedAt: Date.now(), bar: { text: '1m 70%' } };
  let loggedIn = false;
  let opened = 0;
  const { api, elements, storageMap } = loadRateLimitHarness((url, options) => {
    if (url === '/api/qoder/quota/login') {
      assert.equal(options.method, 'POST');
      opened += 1;
      return jsonResponse({ ok: true });
    }
    const route = new URL(url, 'http://multicc.test');
    assert.equal(route.pathname, '/api/quota/bars/refresh');
    assert.equal(route.searchParams.get('kind'), 'qoder');
    return jsonResponse(loggedIn ? credits : needsLogin);
  }, 'task-test', (fn) => timers.push(fn));
  api.setCli('qoder');
  await api.refreshQoderQuota(true);
  const bar = elements['qoder-quota-bar'];
  const login = bar.onclick();
  await flush();
  assert.equal(opened, 1);
  assert.equal(timers.length, 1);
  timers.shift()();
  await flush();
  assert.equal(bar.textContent, '需登录');
  assert.equal(timers.length, 1);
  await bar.onclick();
  assert.equal(opened, 1);

  loggedIn = true;
  timers.shift()();
  await login;
  assert.equal(timers.length, 0);
  assert.equal(bar.textContent, '1m 70%');
  assert.equal(JSON.parse(storageMap.get('multicc.qoder.quota.v1')).status, 'ok');
});

test('load-time baseUrl hydration does not deadlock or wipe relay balance bar', async () => {
  const cachedDeferred = makeDeferred();
  const balanceCalls = [];
  const snapshot = {
    type: 'provider_limit_updated',
    ok: true,
    appType: 'claude',
    providerId: 'prov-relay',
    kind: 'balance',
    fetchedAt: Date.now(),
    updatedAt: Date.now(),
    stale: false,
    bar: { text: '$37.00', color: '#58a6ff', title: '共享令牌余额', action: null },
    dto: { kind: 'balance' },
  };

  const { api, elements } = loadRateLimitHarness((url) => {
    if (url.includes('/api/providers/claude/prov-relay/balance')) {
      balanceCalls.push(url);
      if (url.includes('cached=1')) return cachedDeferred.promise;
      return jsonResponse({ ok: true, snapshot, dto: snapshot.dto, bar: snapshot.bar });
    }
    return jsonResponse({ status: 'ok', bars: {} });
  });

  // T1: WS system/init arrives before provider catalog loads (baseUrl still empty).
  api.setCli('claude');
  api.setProviderBaseUrl('', 'prov-relay', { appType: 'claude', pending: false });
  assert.equal(balanceCalls.length, 1);

  // T2: loadSessionModel + ensureProviderList hydrate the relay baseUrl while T1 fetch is still in flight.
  api.setProviderBaseUrl(
    'https://multicc.example.com/claude-proxy/abc/remote',
    'prov-relay',
    { appType: 'claude', pending: false },
  );

  // T3: T1's cached balance response lands and must NOT be discarded by a spurious revision bump.
  cachedDeferred.resolve({ ok: true, status: 200, json: () => Promise.resolve(snapshot) });
  await new Promise((r) => setTimeout(r, 10));

  assert.equal(elements['usage-balance-bar'].style.display, 'block');
  assert.equal(elements['usage-balance-bar'].textContent, '$37.00');
  assert.equal(typeof elements['usage-balance-bar'].onclick, 'function');
  assert.equal(elements['usage-balance-bar'].style.cursor, 'pointer');
});

test('exact concrete balance provider renders under Claude CLI even for non-relay non-DeepSeek URLs', async () => {
  const snapshot = {
    type: 'provider_limit_updated',
    ok: true,
    appType: 'claude',
    providerId: 'prov-panel',
    kind: 'balance',
    fetchedAt: Date.now(),
    updatedAt: Date.now(),
    stale: false,
    bar: {
      text: '¥67.61',
      color: '#58a6ff',
      title: '余额',
      action: null,
      states: { loading: { text: '余额刷新中…', color: '#8b949e', title: '刷新中' } },
    },
    dto: { kind: 'balance' },
  };
  let liveRefreshCount = 0;
  const liveDeferred = makeDeferred();

  const { api, elements } = loadRateLimitHarness((url) => {
    if (url.includes('/api/providers/claude/prov-panel/balance?cached=1')) {
      return jsonResponse(snapshot);
    }
    if (url.includes('/api/providers/claude/prov-panel/balance')) {
      liveRefreshCount += 1;
      return liveDeferred.promise;
    }
    return jsonResponse({ status: 'ok', bars: {} });
  });

  api.setCli('claude');
  api.setProviderBaseUrl('https://panel.thirdparty.example.com/v1', 'prov-panel', { appType: 'claude' });
  await new Promise((r) => setTimeout(r, 10));

  assert.equal(elements['usage-balance-bar'].style.display, 'block');
  assert.equal(elements['usage-balance-bar'].textContent, '¥67.61');
  assert.equal(typeof elements['usage-balance-bar'].onclick, 'function');

  // Clicking the balance bar triggers a live refresh and shows loading state.
  elements['usage-balance-bar'].onclick();
  assert.equal(liveRefreshCount, 1);
  assert.equal(elements['usage-balance-bar'].textContent, '余额刷新中…');

  liveDeferred.resolve({
    ok: true,
    status: 200,
    json: () => Promise.resolve({
      ok: true,
      snapshot: { ...snapshot, updatedAt: snapshot.updatedAt + 1, bar: { ...snapshot.bar, text: '¥66.50' } },
    }),
  });
  await new Promise((r) => setTimeout(r, 10));
  assert.equal(elements['usage-balance-bar'].textContent, '¥66.50');
});

test('window snapshot arriving before baseUrl hydration re-routes cleanly once relay baseUrl arrives', async () => {
  const snapshot = {
    type: 'provider_limit_updated',
    ok: true,
    appType: 'claude',
    providerId: 'prov-relay-win',
    kind: 'window',
    fetchedAt: Date.now(),
    updatedAt: Date.now(),
    stale: false,
    bar: { text: '5h 22% · 1wk-ALL 41%', color: '#3fb950', title: '窗口余量', action: null },
    dto: { kind: 'window' },
  };

  const { api, elements } = loadRateLimitHarness((url) => {
    if (url.includes('/api/providers/claude/prov-relay-win/balance?cached=1')) {
      return jsonResponse(snapshot);
    }
    return jsonResponse({ status: 'ok', bars: {} });
  });

  // T1: baseUrl still '' -> snapshot lands first.
  api.setCli('claude');
  api.setProviderBaseUrl('', 'prov-relay-win', { appType: 'claude' });
  await new Promise((r) => setTimeout(r, 10));
  assert.equal(elements['claude-rate-limit-bar'].style.display, 'block');
  assert.equal(elements['claude-rate-limit-bar'].textContent, '5h 22% · 1wk-ALL 41%');

  // T2: relay baseUrl hydrates -> bar must stay visible via currentProviderWindowBar.
  api.setProviderBaseUrl(
    'https://multicc.example.com/claude-proxy/win/remote',
    'prov-relay-win',
    { appType: 'claude' },
  );
  await new Promise((r) => setTimeout(r, 10));
  assert.equal(elements['claude-rate-limit-bar'].style.display, 'block');
  assert.equal(elements['claude-rate-limit-bar'].textContent, '5h 22% · 1wk-ALL 41%');
});

test('stale in-flight fetch from earlier revision never blocks new revision fetch for same provider', async () => {
  const firstFetch = makeDeferred();
  const secondFetch = makeDeferred();
  let calls = 0;
  const snapshot = {
    type: 'provider_limit_updated',
    ok: true,
    appType: 'claude',
    providerId: 'prov-a',
    kind: 'balance',
    fetchedAt: Date.now(),
    updatedAt: Date.now(),
    stale: false,
    bar: { text: '$19.50', color: '#d29922', title: '余额', action: null },
    dto: { kind: 'balance' },
  };

  const { api, elements } = loadRateLimitHarness((url) => {
    if (url.includes('/api/providers/claude/prov-a/balance?cached=1')) {
      calls += 1;
      return calls === 1 ? firstFetch.promise : secondFetch.promise;
    }
    return jsonResponse({ status: 'ok', bars: {} });
  });

  api.setCli('claude');
  // Initial load on prov-a with URL v1 starts fetch #1.
  api.setProviderBaseUrl('https://host-1.example.com', 'prov-a', { appType: 'claude' });
  assert.equal(calls, 1);

  // Real change (URL v1 -> URL v2 on same id) bumps revision while fetch #1 is still pending.
  api.setProviderBaseUrl('https://host-2.example.com', 'prov-a', { appType: 'claude' });
  assert.equal(calls, 2, 'new revision must issue a fresh balance query instead of being blocked by stale in-flight key');

  // Stale fetch #1 resolves first and must be ignored without clearing fetch #2's state.
  firstFetch.resolve({ ok: true, status: 200, json: () => Promise.resolve(snapshot) });
  await new Promise((r) => setTimeout(r, 10));
  assert.equal(elements['usage-balance-bar'].style.display, 'none');

  // Fresh fetch #2 resolves and paints the bar.
  secondFetch.resolve({ ok: true, status: 200, json: () => Promise.resolve(snapshot) });
  await new Promise((r) => setTimeout(r, 10));
  assert.equal(elements['usage-balance-bar'].style.display, 'block');
  assert.equal(elements['usage-balance-bar'].textContent, '$19.50');
});

test('chat-event-controller applySystemInit propagates providerBaseUrl for manual and auto sessions', () => {
  const { createEventController } = require(EVENT_CTRL_PATH);
  let providerBtnCalls = 0;
  const state = {
    sessionProvider: '',
    sessionProviderBaseUrl: '',
    sessionProviderSelection: null,
    activeProviderId: '',
    activeProviderBaseUrl: '',
    isStreaming: false,
  };
  const ctrl = createEventController({
    state,
    liveUi: { clearApiError() {}, renderApiError() {}, showThinking() {}, hideThinking() {}, pushDanmaku() {}, setStreamStatus() {}, settleTurnScopedDanmaku() {}, classifyDisplay: () => ({ voice: null }) },
    historyStore: { clear() {}, findById: () => null },
    historyView: { findById: () => null },
    host: {
      updateProviderBtn: () => { providerBtnCalls += 1; },
      updateEffortBtn: () => {},
      updateUI: () => {},
      addSystemMsg: () => {},
      getSessionName: () => 's1',
    },
  });

  const gen = ctrl.beginGeneration();
  ctrl.handleEvent({
    type: 'system',
    subtype: 'init',
    is_streaming: false,
    session_id: 's1',
    cli: 'claude',
    providerId: 'prov-relay',
    providerBaseUrl: 'https://multicc.example.com/claude-proxy/abc/remote',
    providerSelection: null,
  }, gen);
  assert.equal(state.sessionProvider, 'prov-relay');
  assert.equal(state.sessionProviderBaseUrl, 'https://multicc.example.com/claude-proxy/abc/remote');
  assert.equal(providerBtnCalls, 1);

  ctrl.handleEvent({
    type: 'system',
    subtype: 'init',
    is_streaming: false,
    session_id: 's1',
    cli: 'claude',
    providerId: 'prov-auto-1',
    providerBaseUrl: 'https://multicc.example.com/claude-proxy/auto/remote',
    providerSelection: { mode: 'auto', candidates: [] },
    autoProvider: { providerId: 'prov-auto-1', providerName: 'Auto 1' },
  }, gen);
  assert.equal(state.activeProviderId, 'prov-auto-1');
  assert.equal(state.activeProviderBaseUrl, 'https://multicc.example.com/claude-proxy/auto/remote');
  assert.equal(providerBtnCalls, 2);

  // Switching physical route via provider_route_event must clear stale activeProviderBaseUrl.
  ctrl.handleEvent({
    type: 'provider_route_event',
    routePhase: 'switched',
    providerId: 'prov-auto-2',
    providerName: 'Auto 2',
  }, gen);
  assert.equal(state.activeProviderId, 'prov-auto-2');
  assert.equal(state.activeProviderBaseUrl, '');
  assert.equal(providerBtnCalls, 3);

  // An unrouted Auto init must not leak a fallback providerBaseUrl into activeProviderBaseUrl.
  ctrl.handleEvent({
    type: 'system',
    subtype: 'init',
    is_streaming: false,
    session_id: 's1',
    cli: 'claude',
    providerId: 'prov-fallback',
    providerBaseUrl: 'https://ark.cn-beijing.volces.com/api/coding',
    providerSelection: { mode: 'auto', candidates: [] },
    autoProvider: null,
  }, gen);
  assert.equal(state.activeProviderId, '');
  assert.equal(state.activeProviderBaseUrl, '');
  assert.equal(providerBtnCalls, 4);
});

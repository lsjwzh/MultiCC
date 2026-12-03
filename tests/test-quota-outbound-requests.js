'use strict';

const assert = require('node:assert/strict');
const { test, mock } = require('node:test');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

let handler = async () => { throw new Error('unexpected outbound request'); };
mock.method(require('../src/native/binding').outbound, 'outboundFetch', (...args) => handler(...args));
const { fetchCodexUsage } = require('../src/native/binding').quotaSources.codex;
const { pollCodexUsage } = require('../src/native/binding').usageLimitPoller;
const { fetchKimiBalance } = require('../src/native/binding').quotaSources.kimi;
const { fetchWithCookies } = require('../src/native/binding').quotaSources.qoder;
const { fetchCliUsage } = require('../src/native/binding').claudeCliUsage;
const { fetchZenGoUsage } = require('../src/native/binding').quotaSources.zen;
const { createProviderBalanceRuntime } = require('../src/native/binding').balanceRoutesHost;
const { mountProviderBalanceHost } = require('../src/native/binding').balanceRoutesHost;
const { createCliLoginDetector } = require('../src/native/binding').officialCliLogin;

const json = (body, status = 200, headers = {}) => new Response(JSON.stringify(body), { status, headers });

test('Codex 页面与轮询共用请求地址、认证头和代理入口，保留各自结果结构', async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'codex-outbound-'));
  const authFile = path.join(dir, 'auth.json');
  fs.writeFileSync(authFile, JSON.stringify({ tokens: { access_token: 'test-token', account_id: 'test-account' } }));
  const calls = [];
  handler = async (url, init) => {
    calls.push({ url, init });
    return json({ rate_limit: { primary_window: { used_percent: 16, limit_window_seconds: 604800, reset_at: 10000 } } });
  };
  try {
    const route = await fetchCodexUsage(1000, { authFile });
    const poll = await pollCodexUsage({ authFile }, 1000);
    assert.equal(route.status, 'ok');
    assert.equal(route.weekly.remainingPercent, 84);
    assert.equal(poll.utilization, 0.16);
    assert.equal(calls.length, 2);
    assert.equal(calls[0].url, 'https://chatgpt.com/backend-api/wham/usage');
    assert.equal(calls[0].url, calls[1].url);
    assert.deepEqual(calls[0].init.headers, calls[1].init.headers);
    assert.equal(calls[0].init.headers.Authorization, 'Bearer test-token');
    assert.ok(calls.every(call => call.init.signal instanceof AbortSignal));

    handler = async () => json({ error: { code: 'token_revoked' } }, 401);
    assert.equal((await fetchCodexUsage(1000, { authFile })).status, 'no_auth');
    await assert.rejects(pollCodexUsage({ authFile }, 1000), error =>
      error.kind === 'limit_fetch_failed' && /HTTP 401/.test(error.detail));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('Codex 页面 401 时先自愈凭证再重试一次，修复失败则维持 no_auth', async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'codex-outbound-'));
  const authFile = path.join(dir, 'auth.json');
  fs.writeFileSync(authFile, JSON.stringify({ tokens: { access_token: 'old-token', account_id: 'test-account' } }));
  const calls = [];
  try {
    handler = async (_url, init) => {
      calls.push(init.headers.Authorization);
      return calls.length === 1
        ? json({ error: { code: 'token_expired' } }, 401)
        : json({ rate_limit: { primary_window: { used_percent: 0, limit_window_seconds: 604800, reset_at: 10000 } } });
    };
    const refreshAuth = async (input) => {
      assert.equal(input && input.authFile, authFile);
      fs.writeFileSync(authFile, JSON.stringify({ tokens: { access_token: 'new-token', account_id: 'test-account' } }));
      return true;
    };
    const result = await fetchCodexUsage(1000, { authFile, refreshAuth });
    assert.equal(result.status, 'ok');
    assert.deepEqual(calls, ['Bearer old-token', 'Bearer new-token']);

    calls.length = 0;
    handler = async (_url, init) => {
      calls.push(init.headers.Authorization);
      return json({ error: { code: 'token_revoked' } }, 401);
    };
    const declined = await fetchCodexUsage(1000, { authFile, refreshAuth: async () => false });
    assert.equal(declined.status, 'no_auth');
    assert.equal(calls.length, 1, 'no retry without a repair');
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('余量轮询超时会中止统一请求并保留超时诊断', async () => {
  handler = async (_url, { signal }) => new Promise((_resolve, reject) => {
    signal.addEventListener('abort', () => reject(new Error('aborted')), { once: true });
  });
  await assert.rejects(pollCodexUsage({}, 0, 5, () => ({ accessToken: 'test-token' })), error =>
    error.kind === 'limit_fetch_failed' && /timeout after 5ms/.test(error.detail));
});

test('Kimi 与 OpenCode 默认查询使用统一请求入口', async () => {
  const calls = [];
  handler = async (url) => {
    calls.push(url);
    return url.includes('moonshot')
      ? json({ data: { available_balance: 12 } })
      : json({ usage: { rolling: { percent: 12, resetsAt: '2030-01-01T00:00:00Z' } } });
  };
  assert.equal((await fetchKimiBalance({ host: 'api.moonshot.cn', apiKey: 'test-key' })).available, 12);
  assert.equal((await fetchZenGoUsage({ credentials: [{ apiKey: 'test-key', baseUrl: 'https://opencode.ai/zen/go/v1' }] })).status, 'ok');
  assert.equal(calls.length, 2);
});

test('Claude CLI 余量和账号信息默认使用统一请求入口', async () => {
  const calls = [];
  handler = async (url) => {
    calls.push(url);
    return url.endsWith('/profile') ? json({ account: { email: 'test@example.invalid', uuid: 'test-id' } })
      : json({ five_hour: { utilization: 20, resets_at: '2030-01-01T00:00:00Z' } });
  };
  const readCredentials = async () => ({ ok: true, accessToken: 'test-token' });
  assert.equal((await fetchCliUsage({ readCredentials })).usage.five_hour.utilization, 20);
  const detector = createCliLoginDetector({ accounts: { listClaudeAccounts: () => [] }, readClaudeCli: readCredentials });
  await detector.detect();
  assert.equal(detector.status('claude').email, 'test@example.invalid');
  assert.deepEqual(calls.map(url => new URL(url).pathname), ['/api/oauth/usage', '/api/oauth/profile']);
});

test('供应商余额兼容层只调用 Rust 前门，编码线路参数并携带请求截止时间', async () => {
  const calls = [];
  handler = async (url, init) => {
    calls.push({ url, init });
    return json({ ok: true, kind: 'window', utilization: 0.2 });
  };
  const runtime = createProviderBalanceRuntime({ getPort: () => 43210 });
  assert.equal((await runtime.queryOne('claude', 'a/b')).utilization, 0.2);
  await runtime.readCached('codex', 'account id');
  await runtime.queryAll();
  assert.deepEqual(calls.map(call => call.url), [
    'http://127.0.0.1:43210/api/providers/claude/a%2Fb/balance',
    'http://127.0.0.1:43210/api/providers/codex/account%20id/balance?cached=1',
    'http://127.0.0.1:43210/api/providers/balances',
  ]);
  assert.ok(calls.every(call => call.init.signal instanceof AbortSignal));
});

test('余额凭据宿主只提供既有凭据，不执行厂商网络查询且拒绝远端调用', async t => {
  let credentialReads = 0;
  t.mock.method(require('../src/native/binding').claudeCliUsage, 'readCliCredentials', async () => {
    credentialReads++;
    return { ok: true, accessToken: 'fixture-credential', expiresAt: Date.now() + 60000 };
  });
  handler = async () => { throw new Error('凭据宿主不应发起网络请求'); };
  let callback;
  let local = false;
  mountProviderBalanceHost({ post(_path, value) { callback = value; } }, { isLocal: () => local });
  const invoke = async () => {
    const response = { statusCode: 200, status(code) { this.statusCode = code; return this; }, json(body) { this.body = body; return this; } };
    await callback({ body: { op: 'credentials', target: { strategy: 'claude-oauth-usage' } } }, response);
    return response;
  };
  assert.equal((await invoke()).statusCode, 404);
  assert.equal(credentialReads, 0);
  local = true;
  assert.deepEqual((await invoke()).body, { ok: true, auth: { accessToken: 'fixture-credential' } });
  assert.equal(credentialReads, 1);
});

test('Qoder 代理请求保留手动重定向和登录失效语义', async () => {
  handler = async (url, init) => {
    assert.equal(new URL(url).hostname, 'qoder.com.cn');
    assert.equal(init.redirect, 'manual');
    assert.equal(init.headers.Cookie, 'session=test-cookie');
    return json({}, 302, { location: '/login' });
  };
  assert.equal((await fetchWithCookies([{ name: 'session', value: 'test-cookie' }])).status, 'needs_login');
  handler = async url => json(url.includes('big_model_credits') ? { total_quota: 100 } : { plan: 'test-plan' });
  const result = await fetchWithCookies([{ name: 'session', value: 'test-cookie' }]);
  assert.equal(result.status, 'ok');
  assert.deepEqual(result.plan, { plan: 'test-plan' });
});

test('余量和账户请求不能重新绕过统一网络入口', () => {
  const files = [
    'native/addon/src/host_bridge_ports/quota.rs', 'native/addon/src/host_bridge_ports/management.rs',
    'native/addon/src/quota_sources/codex.rs', 'native/addon/src/quota_sources/zen.rs',
    'native/addon/src/quota_sources/vendors/claude.rs', 'native/addon/src/quota_sources/vendors/qoder.rs',
    'native/addon/src/quota_sources/vendors/kimi.rs',
  ];
  const binding = fs.readFileSync(require.resolve('../src/native/binding'), 'utf8');
  const cliUsage = binding.slice(binding.indexOf("exposeHostApi('claudeCliUsage'"), binding.indexOf("exposeHostApi('officialUsage'"));
  assert.match(cliUsage, /\boutbound\.outboundFetch\b/);
  const jev = binding.match(/exposeHostApi\('jevClient'[\s\S]*?(?=\nexposeHostApi\(|$)/)?.[0] || '';
  assert.match(jev, /\boutbound\b/);
  assert.doesNotMatch(jev, /globalThis\.fetch|global\.fetch|\bhttps?\.(request|get)\s*\(/);
  assert.doesNotMatch(cliUsage, /globalThis\.fetch|global\.fetch|\bhttps?\.(request|get)\s*\(/);
  for (const file of files) {
    const source = fs.readFileSync(path.join(__dirname, '..', file), 'utf8');
    assert.doesNotMatch(source, /globalThis\.fetch|global\.fetch|\bhttps?\.(request|get)\s*\(/, file);
    // Relative fetch inside browser-evaluated scripts belongs to Chrome.
    if (file.endsWith('.js')) {
      assert.doesNotMatch(source, /\bfetch\(\s*(?!['"]\/)[A-Za-z_$'"`]/, file);
    } else {
      assert.doesNotMatch(source, /reqwest::|hyper::|TcpStream::connect/, file);
    }
  }
  const ports = fs.readFileSync(path.join(__dirname, '..', 'native/addon/src/host_bridge_ports/management.rs'), 'utf8');
  assert.match(ports, /\("fetch", b\.get\(c"outbound"\)\?\.get\(c"outboundFetch"\)\?\)/);
  assert.match(ports, /\("outboundFetch", b\.get\(c"outbound"\)\?\.get\(c"outboundFetch"\)\?\)/);
  for (const file of ['balance_routes_host.rs', 'official_account_routes/login.rs', 'official_account_routes/quota.rs', 'official_cli_login.rs']) {
    assert.doesNotMatch(fs.readFileSync(path.join(__dirname, '../native/addon/src', file), 'utf8'), /reqwest::|hyper::|TcpStream::connect/);
  }
  const poller = binding.match(/exposeHostApi\('usageLimitPoller'[\s\S]*?(?=\nexposeHostApi\(|$)/)?.[0] || '';
  assert.match(poller, /outboundFetch: module\.exports\.outbound\.outboundFetch/);
  assert.match(poller, /\brequestCodexUsage\b/);
  const transport = 'native/addon/src/usage_limit_host/transport.rs';
  const rust = fs.readFileSync(path.join(__dirname, '..', transport), 'utf8');
  assert.match(rust, /c"outboundFetch"/);
  assert.match(rust, /c"requestCodexUsage"/);
  assert.doesNotMatch(rust, /reqwest::|hyper::|TcpStream::connect|globalThis\.fetch/);
  for (const file of [transport, 'native/addon/src/usage_limit_host.rs', 'native/addon/src/quota_sources/codex.rs']) {
    assert.doesNotMatch(fs.readFileSync(path.join(__dirname, '..', file), 'utf8'), /['"]https:\/\/chatgpt\.com\/backend-api\/wham\/usage['"]/,
      `${file} 不得复制 Codex 余量请求实现`);
  }
});

test('Codex usage preserves the signal, header order, JS coercion and fetch result', () => {
  const frozen = require('./helpers/frozen-file-batch16/codex-usage-request');
  const current = require('../src/native/binding');
  const signal = new AbortController().signal;
  const result = Promise.resolve('fixture');
  const account = Object.freeze({ id: 'opaque' });
  function observe(api, token, accountId) {
    const trace = [];
    const auth = {
      get accessToken() { trace.push('token'); return token; },
      get accountId() { trace.push('account'); return accountId; },
    };
    const returned = api.requestCodexUsage(auth, { signal, fetch(url, init) {
      trace.push('fetch');
      assert.equal(init.signal, signal);
      assert.equal(init.headers['ChatGPT-Account-Id'], accountId || '');
      return Object.assign(result, { wire: [url, Object.keys(init), Object.entries(init.headers)] });
    } });
    assert.equal(returned, result);
    return { trace, wire: returned.wire };
  }
  for (const token of ['opaque', '', '\ud800', null, undefined, 7n]) {
    for (const id of [account, '', false]) {
      assert.deepEqual(observe(current, token, id), observe(frozen, token, id));
    }
  }
  const sentinel = new Error('coercion failed');
  for (const api of [frozen, current]) {
    const auth = {
      get accessToken() { return { [Symbol.toPrimitive](hint) { assert.equal(hint, 'string'); throw sentinel; } }; },
      get accountId() { assert.fail('read account after failed token coercion'); },
    };
    assert.throws(() => api.requestCodexUsage(auth, { fetch() { assert.fail('called transport'); } }), err => err === sentinel);
    assert.throws(() => api.requestCodexUsage({ accessToken: Symbol() }, { fetch() { assert.fail('called transport'); } }), TypeError);
    assert.throws(() => api.requestCodexUsage({}, { fetch() { throw sentinel; } }), err => err === sentinel);
  }
});


test('Codex 配额适配保留显式授权文件、凭据方法接收者与选项读取顺序', t => {
  const binding = require('../src/native/binding');
  const calls = [];
  const { providerCredentials } = binding;
  t.mock.method(providerCredentials, 'credential', function (input) {
    calls.push([this, input]);
    return input.file;
  });
  const explicit = Object.freeze({ toJSON() { return '/isolated/auth.json'; } });
  assert.equal(binding.readCodexAuth(explicit), explicit);
  assert.equal(binding.readCodexAuth(''), path.join(os.homedir(), '.codex', 'auth.json'));
  assert.deepEqual(calls, [
    [providerCredentials, { operation: 'codexAuth', file: explicit }],
    [providerCredentials, { operation: 'codexAuth', file: path.join(os.homedir(), '.codex', 'auth.json') }],
  ]);
  const trace = [];
  const signal = new AbortController().signal;
  binding.requestCodexUsage({ get accessToken() { trace.push('auth'); return 'fixture'; } }, {
    get fetch() {
      trace.push('fetch');
      return (_url, init) => { trace.push('request'); assert.equal(init.signal, signal); };
    },
    get signal() { trace.push('signal'); return signal; },
  });
  assert.deepEqual(trace, ['fetch', 'signal', 'auth', 'request']);
});

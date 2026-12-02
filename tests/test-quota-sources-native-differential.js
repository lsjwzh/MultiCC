'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const crypto = require('node:crypto');
const { EventEmitter, once } = require('node:events');
const { createFrozenQuotaLoader, manifest } = require('./helpers/frozen-batch35-quota-loader');
const native = require('../src/native/binding').getNative();
const makePorts = require('../src/native/binding').createQuotaPorts;
const root = path.resolve(__dirname, '..');
const NOW = 1798761600000;
const SSR = 'rollingUsage:$R[2]={status:"ok",resetInSec:60,usagePercent:3},weeklyUsage:{status:"rate-limited",resetInSec:700,usagePercent:100},useBalance:!1';
const unexpected = () => { throw new Error('unexpected external IO'); };
const response = (body, status = 200, location = '') => ({
  ok: status >= 200 && status < 300, status,
  headers: { get: key => key === 'location' ? location : null },
  json: async () => body, text: async () => JSON.stringify(body),
});

// Both owners receive the same fixture interfaces. No fixture reads a home
// directory, starts a process, opens a socket or sends an authenticated request.
function world(mode, { binding = {}, ports: overrides = {}, modules = {}, files = {} } = {}) {
  const read = file => {
    if (Object.hasOwn(files, file)) return files[file];
    throw Object.assign(new Error('fixture missing'), { code: 'ENOENT' });
  };
  const io = {
    readFileSync: read, accessSync: unexpected, mkdirSync() {}, writeFileSync() {}, unlinkSync() {},
    constants: { X_OK: 1 },
    promises: { readFile: async file => read(file), mkdir: async () => {}, writeFile: async () => {}, unlink: async () => {} },
  };
  const b = {
    getNative: () => native, outbound: { outboundFetch: unexpected },
    readCodexAuth: () => null, requestCodexUsage: unexpected,
    usageLimitPoller: { keyHash: key => 'hash:' + key, runCodexAuthRefresh: async () => false },
    providersHost: { listProviders: () => [], getProviderLimitTarget: () => null },
    claudeUsageQueue: { configureClaudeUsageQueue() {} },
    claudeOfficialOAuth: { fetchUsage: unexpected, USAGE_URL: 'https://fixture.invalid/usage' },
    claudeCliUsage: { fetchCliUsage: async () => null },
    officialAccounts: { createOfficialAccountStore: () => ({ listClaudeAccounts: () => [] }) },
    accountCredentials: { createClaudeAccountCredentialService: () => ({ peekAccountToken: async () => null }) },
    upstreamError: { publicTransportError: error => ({ message: error.message }) },
    cdpd: { gatewayDisabled: env => env.MULTICC_CDP_GATEWAY === '0', autostartDisabled: () => true, socketPath: () => '/fixture/cdp.sock' },
    ...binding,
  };
  const sdk = {
    ...makePorts(b), fs: io, fsAsync: io.promises,
    os: { homedir: () => '/fixture/home' }, spawn: unexpected, execFileAsync: async () => ({ stdout: '' }),
    ...overrides,
  };
  if (mode === 'native') {
    const api = native.quotaSourcesApi(sdk);
    for (const [name, value] of Object.entries(modules)) Object.assign(api[name], value);
    return api;
  }
  const loaderOverrides = { fs: sdk.fs, os: sdk.os, http: sdk.http, net: sdk.net, ws: sdk.WebSocket,
    child_process: { spawn: sdk.spawn, execFile: (_file, _args, _options, callback) => {
      const cb = typeof _options === 'function' ? _options : callback;
      sdk.execFileAsync(_file, _args, _options).then(value => cb(null, value.stdout, ''), cb);
    } },
  };
  for (const [name, value] of Object.entries(modules)) {
    loaderOverrides[path.join(root, manifest.targets.find(t => t.key === name).path)] = value;
  }
  const loader = createFrozenQuotaLoader({ binding: b, overrides: loaderOverrides });
  return Object.fromEntries(manifest.targets.map(t => [t.key, loader.get(t.key)]));
}

async function differential(run, options) {
  const old = await run(world('frozen', options), 'frozen');
  const current = await run(world('native', options), 'native');
  assert.deepEqual(current, old);
  return current;
}

test('B35 quota oracle retains every assigned source byte', () => {
  assert.equal(manifest.targets.length, 10);
  for (const target of manifest.targets) {
    const bytes = fs.readFileSync(path.join(__dirname, 'helpers/frozen-batch35-quota', target.path));
    assert.equal(crypto.createHash('sha256').update(bytes).digest('hex'), target.sha256, target.path);
  }
});

test('all ten exports retain names and callable parameter lengths', () => {
  const old = world('frozen');
  const current = world('native');
  for (const { key } of manifest.targets) {
    assert.deepEqual(Object.keys(current[key]).sort(), Object.keys(old[key]).sort(), key);
    for (const name of Object.keys(old[key])) {
      if (typeof old[key][name] === 'function') assert.equal(current[key][name].length, old[key][name].length, key + '.' + name);
    }
  }
});

test('text, OAuth, SSR and date parsers preserve malformed and multilingual inputs', async () => {
  await differential(api => {
    const result = [];
    for (const text of [null, undefined, '', false, 42, '用量 0%', 'Current session\nPro\n1.25%\nResets in 1 hr 18 min',
      'Weekly limits\nAll models\nResets Wed 2:00 PM\n34.5%\nSonnet\n99%',
      '总使用量\nCode\n29.1%\n2027-01-02 后重置\n5 小时用量\nPro\n1.31%\n01-01 06:28 后重置',
      '周用量\n旗舰\n87%\n重置时间 2027-01-05 后重置', 'x😀'.repeat(30) + '\n10%']) {
      result.push([api.kimi.summarizeSubscriptionText(text, NOW), api.aliyun.summarizeAliyunUsageText(text, NOW),
        api.claude.summarizeUsageText(text, NOW), api.kimi.subscriptionPanelReady(text), api.aliyun.aliyunPanelReady(text), api.claude.usagePanelReady(text)]);
    }
    for (const reset of ['', 'Resets in 0m', 'Resets in 3d 4h 15 minutes', 'Resets on Wed at 2:00 PM', 'Resets Fri 25:00', '01-01 06:28 后重置', '2026-02-30 后重置']) {
      result.push([api.claude.parseClaudeReset(reset, NOW), api.kimi.parseResetAfter(reset, NOW)]);
    }
    for (const usage of [null, {}, { five_hour: { utilization: null } },
      { five_hour: { utilization: '17.45', resets_at: '2027-01-01T00:00:00Z' }, seven_day: { utilization: 101 } },
      { limits: [null, { kind: 'weekly_all', percent: 18, resets_at: 'invalid' }], seven_day_sonnet: { utilization: 42 } }]) {
      result.push(api.claude.summarizeOAuthUsage(usage));
    }
    for (const script of [null, 3, '', SSR, 'rollingUsage:null,weeklyUsage:{status:"bad",resetInSec:-1,usagePercent:5}', 'monthlyUsage:null,monthlyUsage:{status:"ok",resetInSec:0,usagePercent:0}']) result.push(api.opencode.parseUsage(script));
    return result;
  });
});

test('Chrome profile parsing, domain filtering, error fields and relay line framing', async () => {
  await differential(api => {
    const result = [];
    for (const raw of [null, '', '9222\n/devtools/browser/x\n', '65536\n/devtools/x', '80.5\n/devtools/x', ' 80\r\n /devtools/page/x\r\n']) result.push(api.chrome.parseDevToolsActivePort(raw));
    for (const platform of ['linux', 'darwin', 'win32']) result.push(api.chrome.defaultProfileDirs(platform, { LOCALAPPDATA: '/local', XDG_CONFIG_HOME: '/config' }, '/home'));
    result.push(api.chrome.portsFromEnv({ MULTICC_CHROME_CDP_PORTS: 'bad,9222,0,65536,9333,9222' }, ['4444']));
    for (const domain of ['', '.EXAMPLE.COM', 'sub.example.com', 'example.com.evil']) result.push(api.chrome.cookieDomainMatches(domain, 'example.com'));
    for (const tried of [null, ['fixture']]) {
      const err = new api.chrome.ChromeUnavailableError('fixture', tried);
      result.push([err.name, err.message, err.code, err.tried, err instanceof Error, err instanceof api.chrome.ChromeUnavailableError]);
    }
    for (const dir of ['/profile', '/profile [1].+']) {
      for (const line of [null, `chrome --user-data-dir=${dir} --headless`, `chrome --user-data-dir="${dir}"`, `chrome --user-data-dir=${dir}-other`]) result.push(api.managed.commandLineOwnsProfile(line, dir));
    }
    const lines = [];
    const read = api.relay.createLineReader(line => lines.push(line));
    for (const chunk of ['{', '"ok":true}\n \npartial', '\nlast\n']) read(chunk);
    result.push(lines);
    return result;
  });
});

test('Codex refresh rereads credentials once and preserves status and effects', async () => {
  for (const scenario of ['ok', 'repair', 'decline', 'missing', 'network', 'malformed']) {
    const outputs = [];
    for (const mode of ['frozen', 'native']) {
      const effects = [];
      let generation = 0;
      const api = world(mode, { binding: {
        readCodexAuth(file) { effects.push(['read', file, generation]); return scenario === 'missing' ? null : { accessToken: 'token-' + generation }; },
        async requestCodexUsage(auth, options) {
          effects.push(['request', auth.accessToken, options.signal instanceof AbortSignal]);
          if (scenario === 'network') throw new Error('fixture offline');
          if (['repair', 'decline'].includes(scenario) && !generation) return response({ error: { code: 'expired' } }, 401);
          return response(scenario === 'malformed' ? {} : {
            plan_type: 'plus', email: 'fixture@example.invalid',
            rate_limit: { primary_window: { used_percent: 17, limit_window_seconds: 18000, reset_after_seconds: 60 }, secondary_window: { used_percent: 99, limit_window_seconds: 604800, reset_at: 1800000000 } },
            additional_rate_limits: [{ limit_name: 'spark', rate_limit: { primary_window: { used_percent: '3', reset_after_seconds: 30 } } }], credits: { has_credits: true, balance: '10' },
          });
        },
      } });
      const value = api.codex.fetchCodexUsage(NOW, { authFile: '/fixture/auth.json', async refreshAuth(input) {
        effects.push(['refresh', input]); generation++; return scenario !== 'decline';
      } });
      assert.ok(value instanceof Promise);
      const result = await value;
      outputs.push([result, JSON.stringify(result), effects]);
    }
    assert.deepEqual(outputs[1], outputs[0], scenario);
  }
});

test('Zen credential precedence, JSONC and endpoint rejection sequence', async () => {
  const files = {
    '/fixture/home/.local/share/opencode/auth.json': JSON.stringify({ zen: { type: 'api', key: { apiKey: ' duplicate ' } }, other: { access: 'never-use' } }),
    '/fixture/home/.cache/opencode/auth.json': JSON.stringify({ zen: { access: 'stale' } }),
    '/fixture/home/.config/opencode/opencode.jsonc': '// comment\n{"provider":{"zen":{"options":{"apiKey":"config","baseURL":"https://opencode.ai/zen/custom/"}},"anthropic":{"options":{"apiKey":"never-use"}}}}',
  };
  await differential(api => api.zen.discoverZenCredentials({ home: '/fixture/home', env: { OPENCODE_ZEN_API_KEY: 'duplicate' } }), { files });
  await differential(async api => {
    const calls = [];
    const value = await api.zen.fetchZenGoUsage({ now: NOW, credentials: [{ apiKey: 'first', source: 'fixture', baseUrl: 'https://opencode.ai/zen/custom/' }, { apiKey: 'second', source: 'retry' }],
      fetch: async (url, init) => {
        calls.push([url, init.headers, init.signal instanceof AbortSignal]);
        if (calls.length === 1) return response({}, 403);
        if (calls.length === 2) return { ok: true, status: 200, json: async () => { throw new Error('bad JSON'); } };
        return response({ usage: { weekly: { percent: 44, resetsAt: '2027-01-01T00:01:00Z' } } });
      },
    });
    return [value, calls];
  });
});

test('Kimi host selection, auth-only fallback and last successful balance identity', async () => {
  await differential(async api => {
    const effects = [];
    const targets = [{ host: 'api.kimi.com', apiKey: 'a' }, { host: 'api.moonshot.cn', apiKey: 'b' }];
    const values = [];
    for (const reason of ['auth_rejected', 'network_error']) values.push(await api.kimi.fetchKimiUsage('API.MOONSHOT.CN', NOW, { targets,
      poll: async target => { effects.push(['poll', target.host]); return { error: true, reason, httpStatus: 401 }; },
      console: async () => { effects.push(['console']); return { status: 'needs_login', error: 'fixture login' }; },
    }));
    values.push(await api.kimi.fetchKimiBalance(targets[0], 100, async (url, init) => { effects.push([url, init.method, init.headers]); return response({ data: { available_balance: '12.5', cash_balance: null } }); }));
    const retained = { status: 'ok', sites: [{ ok: true, available: 0 }] };
    assert.equal(api.kimi.rememberKimiBalance(retained), retained);
    assert.equal(api.kimi.rememberKimiBalance({ status: 'unavailable' }), retained);
    assert.equal(api.kimi.lastKimiBalance(), retained);
    return [values, effects];
  });
});

test('Aliyun dependency failures preserve login actions and timestamps', async () => {
  await differential(async api => {
    const values = [];
    for (const result of [null, { status: 'ok', fetchedAt: 0, summary: [] }, { status: 'needs_login', error: 'login' }, { status: 'chrome_unavailable', error: 'no browser' }]) values.push(await api.aliyun.fetchAliyunUsage(NOW, { console: async () => result }));
    values.push(await api.aliyun.fetchAliyunUsage(NOW, { console: async () => { throw new Error('fixture failure'); } }));
    return values;
  });
});

test('Claude preferred OAuth accounts only peek tokens and preserve fallback order', async t => {
  t.mock.method(Date, 'now', () => NOW);
  const outcomes = [];
  for (const mode of ['frozen', 'native']) {
    const trace = [];
    const api = world(mode, { binding: { claudeOfficialOAuth: {
      USAGE_URL: 'https://fixture.invalid/usage',
      async fetchUsage(_fetch, token) { trace.push(['usage', token]); if (token === 'bad') throw new Error('expired'); return { five_hour: { utilization: 18 } }; },
    } } });
    api.claude.configureClaudeOAuthSource({
      accounts: { listClaudeAccounts: () => [{ id: 'a' }, { id: 'b', email: 'b@example.invalid' }] },
      credentials: { async peekAccountToken(id) { trace.push(['peek', id]); return { token: id === 'b' ? 'bad' : 'good' }; }, refresh: unexpected },
      fetch: unexpected,
    });
    outcomes.push([await api.claude.fetchClaudeUsageViaOAuth('b'), trace]);
  }
  assert.deepEqual(outcomes[1], outcomes[0]);
  assert.deepEqual(outcomes[0][1], [['peek', 'b'], ['usage', 'bad'], ['peek', 'a'], ['usage', 'good']]);
});

function scriptedPage(vendor, trace, login = false) {
  return {
    enable: async domains => { trace.push(['enable', domains]); },
    navigate: async url => { trace.push(['navigate', url]); },
    waitFor: async predicate => predicate(),
    evaluate: async expression => {
      trace.push(['evaluate', expression]);
      if (expression.startsWith('JSON.stringify')) return JSON.stringify({ u: login ? 'https://auth.opencode.ai/authorize' : 'https://opencode.ai/workspace/fixture', r: 'complete', h: 999 });
      if (expression === 'location.href') return login ? 'https://claude.ai/login' : 'https://claude.ai/settings/usage';
      if (expression === 'document.readyState') return 'complete';
      if (expression.includes('/api/organizations')) return { usage: { five_hour: { utilization: 12, resets_at: '2027-01-01T00:00:00Z' } } };
      if (expression.includes('querySelectorAll')) return SSR;
      return vendor === 'opencode' ? 'Continue with GitHub' : 'Current session\n12%';
    },
  };
}

test('Claude and OpenCode page drivers preserve scripts, navigation and login precedence', async t => {
  t.mock.method(Date, 'now', () => NOW);
  for (const vendor of ['claude', 'opencode']) for (const login of [false, true]) {
    await differential(async api => {
      const trace = [];
      const page = scriptedPage(vendor, trace, login);
      const value = await (vendor === 'claude' ? api.claude.readClaudeUsageFromPage(page) : api.opencode.readUsageFromPage(page));
      return [value, trace];
    });
  }
});

test('Qoder cookie requests keep redirects, optional plan failures and deadline scope', async t => {
  t.mock.method(Date, 'now', () => NOW);
  for (const status of [200, 302, 401, 500]) await differential(async api => {
    const calls = [];
    const result = await api.qoder.fetchWithCookies([{ name: 'session', value: 'fixture' }, null], async (url, init) => {
      calls.push([url, init.redirect, init.headers, init.signal instanceof AbortSignal]);
      if (url.includes('userplan')) throw new Error('plan unavailable');
      return response({ total_quota: 100 }, status, '/login');
    });
    return [result, calls, api.qoder.looksLikeQuota({ total_quota: 0 }), api.qoder.cookieHeader([])];
  });
});

test('Qoder timeout covers stalled JSON body and retains the abort cause', async t => {
  const previous = process.env.QODER_QUOTA_HTTP_TIMEOUT_MS;
  process.env.QODER_QUOTA_HTTP_TIMEOUT_MS = '5';
  t.after(() => { if (previous === undefined) delete process.env.QODER_QUOTA_HTTP_TIMEOUT_MS; else process.env.QODER_QUOTA_HTTP_TIMEOUT_MS = previous; });
  await differential(async api => {
    try {
      await api.qoder.fetchWithCookies([{ name: 'session', value: 'fixture' }], async (_url, { signal }) => ({
        status: 200, headers: { get: () => null }, json: () => new Promise((_resolve, reject) => {
          signal.addEventListener('abort', () => reject(new Error('fixture body aborted')), { once: true });
        }),
      }));
      assert.fail('stalled body must time out');
    } catch (error) { return [error.message, error.cause?.message]; }
  });
});

function cdpFixture(trace, failure) {
  return class Socket extends EventEmitter {
    constructor(url) { super(); trace.push(['socket', url]); queueMicrotask(() => this.emit('open')); }
    send(raw) {
      const frame = JSON.parse(raw);
      trace.push(['send', frame.method, frame.params, frame.sessionId]);
      if (failure === 'create' && frame.method === 'Target.createTarget') throw new Error('create failed');
      const result = frame.method === 'Target.createTarget' ? { targetId: 'target' }
        : frame.method === 'Target.attachToTarget' ? (failure === 'attach' ? {} : { sessionId: 'session' })
          : frame.method === 'Storage.getCookies' ? { cookies: [{ domain: '.example.com', name: 'a' }, { domain: 'unrelated.test', name: 'b' }] }
            : frame.method === 'Runtime.evaluate' ? { result: { value: 17 } } : {};
      queueMicrotask(() => this.emit('message', Buffer.from(JSON.stringify({ id: frame.id, result }))));
    }
    close() { trace.push(['close']); this.emit('close'); }
  };
}

test('CDP temporary tabs dispose sessions and sockets after success or failed creation/attachment/callback', async () => {
  for (const failure of [null, 'create', 'attach', 'callback']) await differential(async api => {
    const trace = [];
    const Socket = cdpFixture(trace, failure);
    const cdp = api.chrome.createChromeCdp({ ports: [], profileDirs: ['/fixture/profile'], gatedProfileDirs: [],
      readFile: async () => '9222\n/devtools/browser/fixture\n', openSocket: url => new Socket(url),
    });
    let value;
    try { value = await cdp.withPage(async page => { if (failure === 'callback') throw new Error('callback failed'); return page.evaluate('17'); }); }
    catch (error) { value = { error: error.message }; }
    const cookies = await cdp.getCookies('example.com');
    return [value, cookies, trace];
  });
});

test('relay accepted rejection never creates a direct socket', async () => {
  await differential(async api => {
    const trace = [];
    class Connection extends EventEmitter {
      write(line) { trace.push(['write', JSON.parse(line)]); queueMicrotask(() => {
        this.emit('data', Buffer.from('{"ok":true,"phase":"accepted"}\n'));
        this.emit('data', Buffer.from('{"ok":false,"error":"approval-denied","retryAfterMs":20}\n'));
      }); }
      destroy() { trace.push(['destroy']); }
    }
    const socket = api.relay.openCdpSocket('ws://fixture/devtools/browser/x', { env: {}, provisioner: null,
      netModule: { createConnection() { const c = new Connection(); queueMicrotask(() => c.emit('connect')); return c; } },
      WebSocketImpl: class { constructor() { assert.fail('accepted gateway must not fall back'); } },
    });
    const [error] = await once(socket, 'error');
    const result = [error.code, error.retryAfterMs, socket.transport, trace];
    socket.close();
    return result;
  });
});

test('managed launches serialize, visible mode reuses, and close signals target only owned process', async () => {
  const outcomes = [];
  for (const mode of ['frozen', 'native']) {
    const trace = [];
    let running = false;
    const chrome = { createChromeCdp: () => ({
      async attach() { trace.push(['attach']); if (!running) throw new Error('offline'); return { close() { trace.push(['browser.close']); } }; },
      getCookies: async () => [], withPage: async callback => callback({}),
    }), portsFromEnv: () => [], profileDirsFromEnv: () => [] };
    const api = world(mode, { modules: { chrome } });
    const m = api.managed.createManagedQuotaBrowser({ binary: '/fixture/chrome', profileDir: '/fixture/profile', idleMs: 0,
      spawnChrome(binary, args) { trace.push(['spawn', binary, args]); running = true; const child = new EventEmitter(); child.pid = 123; child.exitCode = null; child.kill = signal => { trace.push(['kill', signal]); running = false; }; return child; },
      releaseProfile: async dir => { trace.push(['release', dir]); return { killed: [1, 2] }; },
    });
    const browsers = await Promise.all([m.attachManaged(), m.attachManaged()]);
    browsers.forEach(browser => browser.close());
    const headless = m.status();
    const visible = await m.openVisibleLogin('https://fixture.invalid/login');
    const reused = await m.openVisibleLogin('https://fixture.invalid/other');
    const status = m.status();
    m.stopManaged();
    outcomes.push([headless, visible, reused, status, trace]);
  }
  assert.deepEqual(outcomes[1], outcomes[0]);
});

test('managed profile release escalates and refuses to remove locks until all holders are gone', async t => {
  let effects;
  let live;
  t.mock.method(process, 'kill', (pid, signal) => { effects.push([pid, signal]); if (signal === 'SIGKILL') live = false; });
  await differential(async api => {
    effects = []; live = true;
    let time = 0;
    const result = await api.managed.releaseProfileDir('/fixture/profile', {
      listPids: async () => live ? [777] : [], pidIsAlive: () => live,
      now: () => time, sleep: async ms => { time += ms; }, termGraceMs: 10, deadlineMs: 20, pollIntervalMs: 5,
    });
    return [result, effects];
  });
});

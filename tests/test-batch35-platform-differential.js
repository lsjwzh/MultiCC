'use strict';

// All effects are injected. In particular, no child process, listener, HTTP
// connection, real account, or service restart is permitted by this suite.
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const crypto = require('node:crypto');
const { EventEmitter } = require('node:events');
const binding = require('../src/native/binding');
const { createLoader } = require('./helpers/frozen-batch35-platform/load');
const native = binding.getNative();
const instant = 1700000000000;
const forbidden = () => { throw new Error('unexpected real effect'); };
const copy = value => value === undefined ? undefined : JSON.parse(JSON.stringify(value));
const definitions = {
  cli: ['src/cli/cli-upstream-version.js', 'cliUpstreamHostApi'],
  egress: ['src/network/egress-fetch.js', 'egressFetchHostApi'],
  oauth: ['src/codex-auth/official-oauth.js', 'codexOfficialOauthApi'],
  windows: ['src/windows-standalone-update.js', 'windowsUpdateHostApi'],
  restart: ['src/server-restart.js', 'serverRestartHostApi'],
  update: ['src/update-runner.js', 'updateRunnerHostApi'],
  share: ['src/routes/share.js', 'shareRoutesHostApi'],
  doctor: ['src/doctor/environment.js', 'environmentDoctorApi'],
  git: ['src/routes/session-git-host.js', 'sessionGitHostApi'],
};

class CodexOAuthError extends Error {
  constructor(message, { status = null } = {}) {
    super(message); this.name = 'CodexOAuthError'; this.status = status;
  }
}
class RestartPreflightError extends Error {
  constructor(code, message, cause) {
    super(message, cause ? { cause } : undefined);
    this.name = 'RestartPreflightError'; this.code = code;
  }
}
class UpdatePreflightError extends Error {
  constructor(code, message, cause) {
    super(message, cause ? { cause } : undefined);
    this.name = 'UpdatePreflightError'; this.code = code;
  }
}
function errorValue(error) {
  const out = { name: error.name, message: error.message };
  for (const key of ['code', 'status', 'exitCode', 'signal']) {
    if (error[key] !== undefined) out[key] = error[key];
  }
  if (error.cause) out.cause = errorValue(error.cause);
  return out;
}
async function observe(fn) {
  let value;
  try { value = fn(); } catch (error) { return { phase: 'throw', error: errorValue(error) }; }
  const phase = value && typeof value.then === 'function' ? 'promise' : 'sync';
  try { return { phase, value: await value }; }
  catch (error) { return { phase, error: errorValue(error) }; }
}
async function differential(sample) {
  const expected = await sample(true);
  const actual = await sample(false);
  assert.deepStrictEqual(actual, expected);
  return actual;
}
const tick = () => new Promise(resolve => setImmediate(resolve));
async function until(check) {
  for (let i = 0; i < 30; i++) {
    if (check()) return;
    await tick();
  }
  assert.fail('fake asynchronous effect did not settle');
}
function fakeFs(effects = [], hooks = {}) {
  const files = new Map();
  const record = (name, args) => effects.push([name, ...args.map(v =>
    typeof v === 'string' ? v.replace(/\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z/g, '<ISO>') : copy(v))]);
  const fs = { constants: { R_OK: 4, W_OK: 2, X_OK: 1 } };
  fs.statSync = file => {
    record('stat', [file]);
    return { isFile: () => true, isDirectory: () => false, mode: 0o100644, uid: 1000, gid: 1000, mtimeMs: instant };
  };
  fs.accessSync = (...args) => record('access', args);
  fs.existsSync = file => { record('exists', [file]); return false; };
  fs.mkdirSync = (...args) => record('mkdir', args);
  fs.mkdtempSync = prefix => { record('mkdtemp', [prefix]); return prefix + 'fixed'; };
  fs.chmodSync = (...args) => record('chmod', args);
  fs.copyFileSync = (...args) => record('copy', args);
  fs.writeFileSync = (file, content, options) => {
    record('write', [file, content, options]); files.set(file, content);
  };
  fs.appendFileSync = (file, content) => { record('append', [file, content]); files.set(file, (files.get(file) || '') + content); };
  fs.openSync = (...args) => { record('open', args); return 41; };
  fs.closeSync = (...args) => record('close', args);
  fs.rmSync = (...args) => record('rm', args);
  fs.unlinkSync = file => { record('unlink', [file]); files.delete(file); };
  fs.readFileSync = (file, encoding) => {
    record('read', [file, encoding]);
    if (!files.has(file)) throw Object.assign(new Error('missing fixture'), { code: 'ENOENT' });
    return encoding ? String(files.get(file)) : Buffer.from(files.get(file));
  };
  Object.assign(fs, hooks);
  return { fs, files };
}
function fakeChild(effects) {
  const child = new EventEmitter();
  child.pid = 321;
  child.stdout = new EventEmitter();
  child.stdout.destroy = () => effects.push(['stdout.destroy']);
  child.stdin = new EventEmitter();
  child.stdin.end = value => effects.push(['stdin.end', JSON.parse(value)]);
  child.kill = () => effects.push(['kill']);
  child.unref = () => effects.push(['unref']);
  return child;
}
function make(reference, kind, overrides = {}) {
  let random = 0;
  const p = {
    fs: fakeFs().fs, path, os: { homedir: () => '/fixture/home', tmpdir: () => '/fixture/tmp' },
    process, Buffer, crypto: { ...crypto, randomBytes: size => Buffer.alloc(size, ++random) },
    http: { createServer: forbidden, request: forbidden }, https: { request: forbidden },
    spawn: forbidden, execFile: forbidden, native, capability: { npmPackages: () => ({ codex: '@openai/codex' }) },
    trustRoots: () => [], ProxyAgent: class ProxyAgent {},
    CodexOAuthError, RestartPreflightError, UpdatePreflightError,
    sanitizePublicText: (_raw, fallback) => fallback,
    redact: value => value.replace(/SECRET/g, '[redacted]'),
    runToolLoop: forbidden, getChildProxyEnv: async env => ({ ...env }),
    startWindowsStandaloneUpdate: forbidden, isLocalRequest: req => req.local === true,
    net: { isIP: () => 0 }, readEnvFile: () => ({}),
    workerSource: path.resolve(__dirname, '../src/windows-standalone-update.ps1'),
    ...overrides,
  };
  if (!reference) return native[definitions[kind][1]](p);
  const fakeBinding = {
    getNative: () => p.native, cliCapability: p.capability,
    getPublicSafety: () => ({ sanitizePublicText: p.sanitizePublicText }),
    doctorTools: { redact: p.redact }, doctorLlmLoop: { runToolLoop: p.runToolLoop },
    outbound: { getChildProxyEnv: p.getChildProxyEnv },
    requestLocality: { isLocalRequest: p.isLocalRequest },
    claudeEgress: p.claudeEgress,
  };
  const modules = {
    '../native/binding': fakeBinding, './native/binding': fakeBinding,
    './windows-standalone-update': { startWindowsStandaloneUpdate: p.startWindowsStandaloneUpdate },
    'proxy-agent': { ProxyAgent: p.ProxyAgent },
  };
  for (const [name, value] of Object.entries({
    fs: p.fs, path: p.path, os: p.os, crypto: p.crypto, http: p.http, https: p.https,
    child_process: { spawn: p.spawn, execFile: p.execFile },
  })) { modules[name] = value; modules['node:' + name] = value; }
  return createLoader(modules).load(definitions[kind][0]);
}
function response() {
  return {
    statusCode: 200, headers: {},
    status(code) { this.statusCode = code; return this; },
    json(body) { this.body = body; return body; },
    set(name, value) { this.headers[name] = value; return this; },
  };
}
function cliCore(effects) {
  return {
    cliUpstreamVersionRequest(op, input) {
      effects.push([op, copy(input)]);
      if (op === 'constants') return { DEFAULT_REGISTRY: 'https://registry.example', FALLBACK_REGISTRIES: [], FETCH_TIMEOUT_MS: 1234 };
      if (op === 'registryNeedsHome') return true;
      if (op === 'fetchNeedsRegistry') return false;
      return copy(input);
    },
  };
}

test('B35 cli registry reads only public env keys, in oracle getter order', async () => {
  await differential(async reference => {
    const effects = [];
    const api = make(reference, 'cli', { native: cliCore(effects) });
    effects.length = 0;
    const env = {};
    for (const key of ['npm_config_registry', 'NPM_CONFIG_REGISTRY', 'NPM_CONFIG_USERCONFIG', 'npm_config_userconfig', 'MULTICC_CLI_REGISTRY_FALLBACKS']) {
      Object.defineProperty(env, key, { get() { effects.push(['env', key]); return key === 'npm_config_registry' ? 'https://registry.example/' : undefined; } });
    }
    Object.defineProperty(env, 'ACCESS_TOKEN', { get: forbidden });
    const options = {
      get npmrcPath() { effects.push(['npmrcPath']); return ''; },
      get homeDir() { effects.push(['homeDir']); return '/fixture/selected-home'; },
    };
    const value = api.resolveRegistryBase(env, options);
    return { value, effects };
  });
});

test('B35 cli injected transport preserves failure retry and stream cleanup', async () => {
  const result = await differential(async reference => {
    const effects = [];
    const core = cliCore(effects);
    core.RustCliUpstreamFetch = class {
      constructor(input) { effects.push(['state.new', copy(input)]); this.index = 0; }
      request(op, value) {
        effects.push(['state.' + op, copy(value)]);
        if (op === 'plan') return this.index >= 2 ? { done: true, result: { version: '1.2.3', registry: 'fixture' } }
          : { url: 'https://registry.example/' + this.index, options: { timeout: 77 } };
        if (op === 'fail' || op === 'end') this.index++;
        return true;
      }
    };
    const api = make(reference, 'cli', { native: core });
    let attempt = 0;
    const transport = { get(url, options) {
      effects.push(['get', url, copy(options)]);
      const req = new EventEmitter();
      req.destroy = () => effects.push(['request.destroy']);
      const index = attempt++;
      queueMicrotask(() => {
        if (index === 0) { req.emit('timeout'); return; }
        const res = new EventEmitter();
        res.statusCode = 200; res.headers = {};
        res.setEncoding = value => effects.push(['encoding', value]);
        res.resume = () => effects.push(['resume']);
        req.emit('response', res);
        res.emit('data', '{"version":"1.2.3"}'); res.emit('end');
      });
      return req;
    } };
    const value = await api.fetchLatestVersionWithSource('@fixture/cli', { registryBase: 'https://registry.example', httpsImpl: transport });
    return { value, effects };
  });
  assert.equal(result.value.version, '1.2.3');
  assert.equal(result.effects.filter(e => e[0] === 'request.destroy').length, 1);
});

test('B35 egress body getter is read twice and second-read errors reject before end', async () => {
  for (const throwSecond of [false, true]) {
    const result = await differential(async reference => {
      const effects = [];
      const transport = { request(url, options, callback) {
        effects.push(['request', String(url), options.method, copy(options.headers)]);
        const req = new EventEmitter();
        req.write = body => effects.push(['write', body]);
        req.end = () => {
          effects.push(['end']);
          const res = new EventEmitter();
          Object.assign(res, { statusCode: 201, statusMessage: 'Created', headers: { fixture: 'yes' } });
          callback(res); res.emit('data', Buffer.from('{"ok":true}')); res.emit('end');
        };
        return req;
      } };
      const api = make(reference, 'egress', { http: transport, https: transport,
        ProxyAgent: class { constructor(options) { effects.push(['proxy', options.getProxyForUrl()]); } } });
      let reads = 0;
      const init = {
        get method() { effects.push(['method']); return 'POST'; },
        get headers() { effects.push(['headers']); return { fixture: 'yes' }; },
        get signal() { effects.push(['signal']); return undefined; },
        get body() {
          effects.push(['body', ++reads]);
          if (reads === 2 && throwSecond) throw new Error('body getter failed');
          return reads === 1 ? 'first' : 'second';
        },
      };
      const outcome = await observe(async () => {
        const res = await api.createEgressFetch('http://fixture-proxy')(new URL('https://example.test/token').href, init);
        return { status: res.status, ok: res.ok, url: res.url, body: await res.json() };
      });
      return { outcome, effects };
    });
    assert.equal(result.effects.some(e => e[0] === 'end'), !throwSecond);
    if (!throwSecond) assert.deepEqual(result.effects.find(e => e[0] === 'write'), ['write', 'second']);
  }
});

test('B35 egress unsupported URLs preserve synchronous fallback and fail-closed binding', async () => {
  await differential(async reference => {
    const effects = [];
    const api = make(reference, 'egress');
    const fallback = api.createEgressFetch('http://proxy', (input, init) => { effects.push(['fallback', input, init]); return 17; });
    const fallbackResult = await observe(() => fallback('data:text/plain,fixture', { method: 'GET' }));
    const invalid = await observe(() => api.createEgressFetch('http://proxy')('file:///fixture'));
    const resolve = api.createAccountEgressFetch({
      providers: { getProvider(app, id) { effects.push(['provider', app, id]); return { egressBinding: { pluginId: 'p', profileId: 'q' } }; } },
      appType: 'codex', providerIdForAccount: (app, id) => { effects.push(['account', app, id]); return 'provider'; },
      resolveProxyUrl: async () => { effects.push(['resolve']); throw new Error('missing bound proxy'); },
    });
    const missing = await observe(() => resolve('account'));
    const parsed = [{}, { egressBinding: null }, { egressBinding: [] }, { egressBinding: { pluginId: ' p ', profileId: ' q ', extra: true } }];
    return { fallbackResult, invalid, missing, parsed: await Promise.all(parsed.map(body => observe(() => api.parseEgressBinding(body)))), effects };
  });
});

test('B35 OAuth PKCE, authorize form and auth file preserve claims and errors', async () => {
  await differential(async reference => {
    const api = make(reference, 'oauth');
    const jwt = 'header.' + Buffer.from(JSON.stringify({ email: 'fixture@example.test', name: 'Fixture',
      'https://api.openai.com/auth': { chatgpt_account_id: 'acct' } })).toString('base64url') + '.signature';
    const args = { state: 's +&', codeChallenge: 'challenge/+', redirectUri: api.redirectUriForPort(1457) };
    return {
      pkce: api.generatePkce(), state: api.generateState(), authorize: api.buildAuthorizeUrl(args),
      claims: api.parseIdTokenClaims(jwt), invalidClaims: api.parseIdTokenClaims('invalid'),
      auth: api.buildAuthFile({ id_token: jwt, access_token: 'access', refresh_token: 'refresh' }, { now: () => instant }),
      missingRedirect: await observe(() => api.buildAuthorizeUrl()),
      missingAccess: await observe(() => api.buildAuthFile({})),
      missingRefresh: await observe(() => api.buildAuthFile({ access_token: 'access' })),
    };
  });
});

test('B35 OAuth exchange sends form data and preserves HTTP, parse and transport failures', async () => {
  for (const mode of ['http', 'json', 'transport', 'success']) {
    await differential(async reference => {
      const api = make(reference, 'oauth');
      const effects = [];
      const outcome = await observe(() => api.exchangeCode(async (url, init) => {
        effects.push(['fetch', url, init.method, copy(init.headers), init.body, init.signal.aborted]);
        if (mode === 'transport') throw new Error('fixture transport failed');
        return { status: mode === 'http' ? 429 : 200, async text() {
          effects.push(['text']);
          if (mode === 'http') return 'x'.repeat(230);
          if (mode === 'json') return 'not-json';
          return JSON.stringify({ id_token: 'h.' + Buffer.from('{}').toString('base64url') + '.s', access_token: 'access', refresh_token: 'refresh' });
        } };
      }, { code: 'c+&', codeVerifier: 'v /', redirectUri: 'http://127.0.0.1:1455/auth/callback', issuer: 'https://issuer.test' }));
      if (outcome.value) {
        assert.match(outcome.value.auth.last_refresh, /^\d{4}-/);
        outcome.value.auth.last_refresh = '<ISO>';
      }
      return { effects, outcome };
    });
  }
});

function callbackHttp(effects, failFirst) {
  let count = 0;
  return { createServer() {
    const server = new EventEmitter();
    const index = count++;
    server.listen = (port, host) => {
      effects.push(['listen', port, host]); server.port = port || 4455;
      queueMicrotask(() => {
        if (index === 0 && failFirst) server.emit('error', Object.assign(new Error('busy'), { code: 'EADDRINUSE' }));
        else server.emit('listening');
      });
    };
    server.address = () => ({ port: server.port });
    server.close = callback => { effects.push(['close', index]); if (callback) queueMicrotask(callback); };
    server.closeIdleConnections = () => effects.push(['closeIdle', index]);
    return server;
  } };
}
test('B35 OAuth callback retries busy ports, validates paste state, and closes once', async () => {
  await differential(async reference => {
    const effects = [];
    const api = make(reference, 'oauth', { http: callbackHttp(effects, true) });
    const callback = await api.openCallback({ ports: [1455, 1457], timeoutMs: 10000 });
    try {
      const rejected = [];
      for (const value of ['https://remote.test:1457/auth/callback?code=x', 'http://127.0.0.1:1455/auth/callback?code=x',
        'http://127.0.0.1:1457/other?code=x', 'http://127.0.0.1:1457/auth/callback?code=x&state=bad']) {
        rejected.push(await observe(() => callback.submit(value, { expectedState: 'state' })));
      }
      callback.submit('code#state', { expectedState: 'state' });
      const result = await callback.promise;
      callback.cancel();
      return { port: callback.port, uri: callback.redirectUri, rejected, result,
        late: await observe(() => callback.submit('later#state')), effects };
    } finally { callback.cancel(); }
  });
});

test('B35 OAuth cancellation closes fake listener without settling callback promise', async () => {
  await differential(async reference => {
    const effects = [];
    const api = make(reference, 'oauth', { http: callbackHttp(effects, false) });
    const callback = await api.openCallback({ ports: [0], timeoutMs: 10000 });
    let settled = false;
    callback.promise.then(() => { settled = true; }, () => { settled = true; });
    callback.cancel(); callback.cancel();
    await tick();
    return { port: callback.port, settled, effects };
  });
});

test('B35 Windows updater preserves request, environment stripping and failure cleanup', async () => {
  for (const mode of ['ok', 'exit', 'spawn', 'copy']) {
    const result = await differential(async reference => {
      const effects = [];
      const { fs, files } = fakeFs(effects);
      if (mode === 'copy') fs.copyFileSync = () => { effects.push(['copy.failed']); throw new Error('copy failed'); };
      const spawn = (command, args, options) => {
        effects.push(['spawn', command, copy(args), copy(options)]);
        if (mode === 'spawn') throw new Error('spawn failed');
        const child = fakeChild(effects);
        queueMicrotask(() => child.emit('exit', mode === 'exit' ? 7 : 0));
        return child;
      };
      const api = make(reference, 'windows', { fs, spawn });
      const outcome = await observe(() => api.startWindowsStandaloneUpdate({
        bundleRoot: '/fixture/bundle', logPath: '/fixture/logs/update.log', targetVersion: 'v3.4.5', port: 4567,
        env: { PORT: '3000', MULTICC_STANDALONE_DETACHED: '1', KEEP: 'yes' }, from: 'panel', noStart: true, waitForPid: 42,
      }));
      if (outcome.value) outcome.value = { pid: outcome.value.pid };
      return { outcome, effects, request: files.has('/fixture/tmp/multicc-win-update-fixed/request.json')
        ? JSON.parse(files.get('/fixture/tmp/multicc-win-update-fixed/request.json')) : null };
    });
    assert.equal(result.effects.some(e => e[0] === 'rm'), mode !== 'ok');
    const spawn = result.effects.find(e => e[0] === 'spawn');
    if (spawn) assert.deepEqual(spawn[3].env, { KEEP: 'yes' });
  }
});

test('B35 restart supervisor handshake preserves close, kill and generation cleanup ordering', async () => {
  for (const mode of ['ready', 'invalid', 'exit', 'spawn']) {
    const result = await differential(async reference => {
      const effects = [];
      const { fs, files } = fakeFs(effects);
      const spawn = (command, args, options) => {
        effects.push(['spawn', command, copy(args), copy(options)]);
        if (mode === 'spawn') throw new Error('fixture spawn failed');
        const config = JSON.parse(options.env.MULTICC_RESTART_CONFIG);
        files.set(config.generation_file, config.generation);
        const child = fakeChild(effects);
        queueMicrotask(() => {
          if (mode === 'exit') child.emit('exit', 9);
          else { child.stdout.emit('data', Buffer.from(mode === 'ready' ? 'REA' : 'BAD')); child.stdout.emit('data', Buffer.from(mode === 'ready' ? 'DY\n' : '\n')); }
        });
        return child;
      };
      const api = make(reference, 'restart', { fs, spawn });
      const outcome = await observe(() => api.scheduleRustRestart({
        spawn, rootDir: '/fixture/source', dataDir: '/fixture/data', port: 3456,
        env: { MULTICC_RUST_ADDON: '/fixture/native/multicc_core.node', MULTICC_GATEWAY_CHILD: '1',
          MULTICC_GATEWAY_PID: String(process.ppid), NODE_ENV: 'test', MULTICC_RESTART_TEST_TIMEOUT_MS: '250' },
      }));
      return { outcome, effects };
    });
    const spawnIndex = result.effects.findIndex(e => e[0] === 'spawn');
    assert.equal(result.effects[spawnIndex + 1][0], 'close');
    assert.equal(result.effects.some(e => e[0] === 'kill'), mode === 'invalid' || mode === 'exit');
    assert.equal(result.effects.some(e => e[0] === 'unlink'), mode === 'invalid' || mode === 'exit');
    assert.equal(result.effects.some(e => e[0] === 'unref'), mode === 'ready');
  }
});

test('B35 restart request keeps token in stdin and handles stdin failure', async () => {
  for (const failStdin of [false, true]) {
    const result = await differential(async reference => {
      const effects = [];
      const spawn = (command, args, options) => {
        effects.push(['spawn', command, copy(args), copy(options)]);
        const child = fakeChild(effects);
        const end = child.stdin.end;
        child.stdin.end = value => {
          end(value);
          queueMicrotask(() => {
            if (failStdin) child.stdin.emit('error', new Error('fixture stdin failed'));
            child.emit('close', failStdin ? null : 0);
          });
        };
        return child;
      };
      const api = make(reference, 'restart', { spawn });
      return { outcome: await observe(() => api.requestRustRestart({ binary: '/fixture/restart-supervisor',
        origin: 'http://127.0.0.1:3456', expectedPids: [101, 102], port: 3456, token: 'fixture-secret', spawn })), effects };
    });
    assert.deepEqual(result.effects[0][2], ['--request']);
    assert.equal(result.outcome.value, failStdin ? 1 : 0);
  }
});

test('B35 restart and update preflight errors retain cause and prevent spawn', async () => {
  for (const kind of ['restart', 'update']) {
    for (const failure of ['manager-missing', 'manager-unreadable', 'bash-invalid', 'bash-unusable']) {
      await differential(async reference => {
        const effects = [];
        const { fs } = fakeFs(effects);
        const originalStat = fs.statSync;
        fs.statSync = file => {
          if (failure === 'manager-missing' && file.endsWith('/multicc')) throw Object.assign(new Error('fixture missing'), { code: 'ENOENT' });
          const value = originalStat(file);
          if (failure === 'bash-invalid' && file === '/bin/bash') value.isFile = () => false;
          return value;
        };
        const originalAccess = fs.accessSync;
        fs.accessSync = (file, mode) => {
          originalAccess(file, mode);
          if ((failure === 'manager-unreadable' && file.endsWith('/multicc')) || (failure === 'bash-unusable' && file === '/bin/bash')) {
            throw Object.assign(new Error('fixture permission'), { code: 'EACCES' });
          }
        };
        const api = make(reference, kind, { fs });
        const method = kind === 'restart' ? 'scheduleDetachedRestart' : 'startDetachedUpdate';
        return { outcome: await observe(() => api[method]({ rootDir: '/fixture/project', env: {}, fsImpl: fs, spawn: forbidden })), effects };
      });
    }
  }
});

test('B35 detached restart closes log FD on spawn failure and reports child failure once', async () => {
  for (const failSpawn of [false, true]) {
    await differential(async reference => {
      const effects = [];
      const { fs } = fakeFs(effects);
      let child;
      const spawn = (command, args, options) => {
        effects.push(['spawn', command, copy(args), copy(options)]);
        if (failSpawn) throw new Error('fixture detached spawn failed');
        return child = fakeChild(effects);
      };
      const api = make(reference, 'restart', { fs, spawn });
      const outcome = await observe(() => api.scheduleDetachedRestart({
        rootDir: "/fixture/space ' quote", env: { FIXTURE: 'yes' }, fsImpl: fs, spawn,
        log: { log: (...args) => effects.push(['log', ...args]), error: (...args) => effects.push(['log.error', ...args]) },
        onFailure(error) { effects.push(['failure', errorValue(error)]); throw new Error('failure callback failed'); },
      }));
      if (child) {
        assert.equal(outcome.value, child); outcome.value = { pid: child.pid };
        child.emit('error', new Error('fixture child failure'));
        child.emit('exit', 7, null);
      }
      return { outcome, effects };
    });
  }
});

test('B35 update log parsing preserves plan order, last exit, progress and carriage returns', async () => {
  const log = [
    '__MULTICC_UPDATE_START__ 2023-11-14T22:13:20Z force=1 target=3.4.5',
    '__MULTICC_UPDATE_PLAN__ download unpack verify bad/step ready',
    '__MULTICC_UPDATE_STEP__ download start 1700000000',
    '__MULTICC_UPDATE_STEP__ download progress 1700000001 received 109% of bundle',
    '__MULTICC_UPDATE_STEP__ unpack skip 1700000002 already present',
    'first\rsecond\rlast',
    '__MULTICC_UPDATE_EXIT__ 7',
    '__MULTICC_UPDATE_EXIT__ 0',
    '',
  ].join('\n');
  const result = await differential(async reference => {
    const api = make(reference, 'update');
    return { log: api.parseUpdateLog(log), steps: api.parseUpdateSteps(log),
      command: api.buildUpdateShellCommand({ rootDir: "/fixture/it's here", force: true }),
      install: api.buildInstallScriptShellCommand({ standalone: { logPath: '/fixture/log/update.log', bundleRoot: "/fixture/it's here" },
        targetVersion: ' v3.4.5 ', port: 3456 }) };
  });
  assert.equal(result.log.exitCode, 0);
  assert.equal(result.steps[0].progress.percent, 100);
  assert.match(result.log.tail, /last/);
});

test('B35 update status derives idle, running, stale and finished from fake file facts', async () => {
  for (const mode of ['idle', 'running', 'stale', 'success', 'failed']) {
    await differential(async reference => {
      const effects = [];
      const { fs, files } = fakeFs(effects);
      if (mode === 'idle') fs.statSync = () => { throw new Error('missing fixture log'); };
      files.set('/fixture/project/logs/update.log', '__MULTICC_UPDATE_START__ 2023-11-14T22:13:20Z force=0\n'
        + '__MULTICC_UPDATE_STEP__ deps done 1700000000\n' + 'progress\n'.repeat(500)
        + (mode === 'success' ? '__MULTICC_UPDATE_EXIT__ 0\n' : mode === 'failed' ? '__MULTICC_UPDATE_EXIT__ 2\n' : ''));
      const api = make(reference, 'update', { fs });
      return { value: api.readUpdateStatus({ rootDir: '/fixture/project', env: {}, fsImpl: fs, tailBytes: 100,
        now: () => instant + (mode === 'stale' ? 1001 : 1000), staleAfterMs: 1000 }), effects };
    });
  }
});

test('B35 detached update awaits proxy env, strips marker and reports failure once', async () => {
  for (const failProxy of [false, true]) {
    const result = await differential(async reference => {
      const effects = [];
      const { fs } = fakeFs(effects);
      let child;
      const spawn = (command, args, options) => {
        effects.push(['spawn', command, copy(args), copy(options)]);
        return child = fakeChild(effects);
      };
      const api = make(reference, 'update', { fs });
      const outcome = await observe(() => api.startDetachedUpdate({
        rootDir: '/fixture/project', env: { KEEP: 'yes', MULTICC_STANDALONE_DETACHED: '1' }, fsImpl: fs, spawn, force: true,
        getChildProxyEnv: async env => {
          effects.push(['proxyEnv', copy(env)]);
          if (failProxy) throw new Error('proxy unavailable');
          return { ...env, HTTPS_PROXY: 'http://fixture-proxy' };
        },
        log: { log: (...args) => effects.push(['log', ...args]), error: (...args) => effects.push(['log.error', ...args]) },
        onFailure(error) { effects.push(['failure', errorValue(error)]); throw new Error('callback failed'); },
      }));
      if (child) {
        assert.equal(outcome.value, child); outcome.value = { pid: child.pid };
        const callback = child.listeners('error')[0];
        callback(new Error('fixture update child failed')); callback(new Error('duplicate'));
      }
      return { outcome, effects };
    });
    assert.equal(result.effects.some(e => e[0] === 'spawn'), !failProxy);
    if (!failProxy) {
      assert.equal(result.effects.find(e => e[0] === 'spawn')[3].env.MULTICC_STANDALONE_DETACHED, undefined);
      assert.equal(result.effects.filter(e => e[0] === 'failure').length, 1);
    }
  }
});

test('B35 Windows standalone update branch delegates only after proxy preparation', async () => {
  await differential(async reference => {
    const effects = [];
    const { fs } = fakeFs(effects);
    const api = make(reference, 'update', { fs,
      getChildProxyEnv: async env => { effects.push(['proxyEnv', copy(env)]); return { KEEP: 'proxied' }; },
      startWindowsStandaloneUpdate: async options => {
        effects.push(['windows', { ...options, spawn: typeof options.spawn }]); return { fake: true };
      },
    });
    const outcome = await observe(() => api.startDetachedUpdate({
      rootDir: '/fixture/bundle/Resources/app', env: { MULTICC_DESKTOP: '1', MULTICC_DATA_DIR: '/fixture/data' },
      platform: 'win32', fsImpl: fs, targetVersion: 'v3.4.5', spawn: forbidden,
    }));
    return { outcome, effects };
  });
});

function shareDeps(effects) {
  const record = { token: 'fixture-token', sessionId: 's', access: 'read', createdAt: 'fixed' };
  const share = {};
  for (const name of ['access', 'authCookieValue', 'cookieName', 'create', 'createMessageShare', 'get', 'listForSession', 'remove', 'verifyPassword']) {
    share[name] = (...args) => { effects.push([name, copy(args)]); return { ...record }; };
  }
  return {
    share, persistedSessions: new Map([['s', { id: 's', label: 'Session' }]]),
    loadChatHistory(id) { effects.push(['history', id]); return [{ content: 'zero' }, { content: 'one' }, null]; },
    paginateChatHistory: value => value, parseCookies: () => ({}),
    logger: { error: (...args) => effects.push(['error', ...args]) },
  };
}
test('B35 message share preserves repeated indices getters, inherited slots and custom map/filter', async () => {
  for (const mode of ['getter', 'throw', 'inherited', 'custom']) {
    const result = await differential(async reference => {
      const effects = [];
      const api = make(reference, 'share');
      const routes = api.createShareRoutes(shareDeps(effects));
      const body = {};
      let count = 0;
      const indices = new Array(2);
      const prototype = Object.create(Array.prototype); prototype[0] = 1;
      Object.setPrototypeOf(indices, prototype);
      indices[1] = 2;
      if (mode === 'custom') {
        indices.map = function (callback) {
          effects.push(['custom.map', this === indices]);
          const selected = callback(1);
          return { filter(predicate) { effects.push(['custom.filter', predicate(selected), predicate(null)]); return [selected]; } };
        };
      }
      Object.defineProperty(body, 'indices', { get() {
        effects.push(['indices', ++count]);
        if (mode === 'throw' && count === 2) throw new Error('second indices getter failed');
        if (mode === 'getter') return count === 1 ? [0] : [1];
        return indices;
      } });
      const res = response();
      const req = { params: { id: 's' }, body, protocol: 'http', get: header => header === 'host' ? 'fixture.test' : '' };
      const outcome = await observe(() => routes.createMessageShare(req, res));
      return { outcome, status: res.statusCode, body: res.body, effects };
    });
    assert.equal(result.effects.filter(e => e[0] === 'indices').length, 2);
    if (mode !== 'throw') assert.deepEqual(result.effects.find(e => e[0] === 'createMessageShare')[1][1], [{ content: 'one' }]);
    else assert.equal(result.outcome.phase, 'throw');
  }
});

test('B35 share refuses invalid origin and exposes only public creation errors', async () => {
  await differential(async reference => {
    const effects = [];
    const api = make(reference, 'share');
    const deps = shareDeps(effects);
    let failure = new Error('invalid share expiry');
    deps.share.create = () => { throw failure; };
    const routes = api.createShareRoutes(deps);
    const invoke = body => {
      const res = response();
      routes.createSessionShare({ params: { id: 's' }, body, protocol: 'http', get: () => 'fixture.test' }, res);
      return { status: res.statusCode, body: res.body };
    };
    const invalidOrigin = invoke({ publicBaseUrl: 'file:///fixture/path' });
    const publicError = invoke({});
    failure = new Error('SECRET storage path');
    const internal = invoke({});
    return { invalidOrigin, publicError, internal, effects };
  });
});

function doctorPorts(effects) {
  const fixture = fakeFs(effects);
  const originalStat = fixture.fs.statSync;
  fixture.fs.statSync = file => {
    if (file.endsWith('/missing')) {
      effects.push(['stat', file]);
      throw Object.assign(new Error('missing'), { code: 'ENOENT' });
    }
    const stat = originalStat(file);
    stat.isDirectory = () => true; stat.isFile = () => false; stat.mode = 0o40755;
    return stat;
  };
  return fixture;
}
test('B35 doctor validates readonly argv, absolute paths and report privileges', async () => {
  await differential(async reference => {
    const effects = [];
    const { fs } = doctorPorts(effects);
    const api = make(reference, 'doctor', { fs });
    const argv = [null, [], ['git', '--version'], ['git', 'config', '--global', '--get', 'user.name'],
      ['git', 'config', '--global', 'user.name', 'replacement'], ['git', 'branch', '--show-current'],
      ['git', 'branch', 'new'], ['git', 'status', '--output=/fixture/file'], ['git', 'worktree', 'list'],
      ['getent', 'passwd', 'fixture'], ['sudo', '-n', '-l'], ['sudo', 'apt', 'install', 'git'], ['sh', '-c', 'id']];
    const raw = { summary: ' SECRET summary ', rootCause: ' missing git ', evidence: ['one', '', null],
      commands: ['apt-get install git', { command: 'sudo -n apt install git', purpose: 'install', runHere: true },
        { command: 'git --version', runHere: false }, 'x'.repeat(2001), 'id'],
      nextSteps: [' retry ', 9] };
    return {
      checks: argv.map(value => api.checkArgv(value)),
      relative: await observe(() => api.inspectPath('relative')),
      paths: api.inspectPath('/fixture/project/missing'),
      unprivileged: api.normalizeReport(raw, { uid: 1000, sudo: false }),
      privileged: api.normalizeReport(raw, { uid: 0 }),
      createError: await observe(() => api.createEnvironmentDoctor({})),
      effects,
    };
  });
});

test('B35 doctor start validates inputs, reuses running run and preserves prompt/tool effects', async () => {
  const result = await differential(async reference => {
    const effects = [];
    const { fs } = doctorPorts(effects);
    const api = make(reference, 'doctor', { fs });
    let finishLoop;
    const loopResult = new Promise(resolve => { finishLoop = resolve; });
    let entered = false;
    const doctor = api.createEnvironmentDoctor({
      resolveTarget: () => { effects.push(['resolveTarget']); return { target: { id: 'fixture-target' }, model: 'fixture-model' }; },
      probe: async () => { effects.push(['probe']); return { account: { uid: 1000, sudo: false }, git: { installed: false } }; },
      platform: 'fixture-os', pathEnv: '/fixture/bin' + path.delimiter + '/fixture/bin', now: () => instant, maxTurns: 3,
      exec: async (argv, cwd) => { effects.push(['exec', copy(argv), cwd]); return { code: 0, stdout: 'SECRET output', stderr: 'fixture warning' }; },
      loop: async options => {
        effects.push(['loop', { target: options.target, model: options.model, system: options.system, user: options.user,
          maxTurns: options.maxTurns, timeoutMs: options.timeoutMs, toolNames: options.tools.map(tool => tool.name) }]);
        const run = options.tools.find(tool => tool.name === 'run_command');
        effects.push(['blocked', await observe(() => run.run({ argv: ['git', 'config', '--global', 'user.name', 'replacement'] }))]);
        effects.push(['command', await run.run({ argv: ['git', '--version'], cwd: 'target' })]);
        options.onEvent({ type: 'tool', name: 'run_command' });
        options.onEvent({ type: 'tool', name: 'finish' });
        options.onEvent({ type: 'text', name: 'ignored' });
        entered = true;
        return loopResult;
      },
    });
    const invalid = doctor.start({ error: '   ' });
    const started = doctor.start({ error: ' SECRET missing git ', path: '/fixture/project', lang: 'en', fix: 'FIX_GIT',
      recent: [{ command: 'git --version', exitCode: 127, output: 'SECRET command result' }, null, { command: 'id', output: 'uid=1000' }, { command: 'ignored' }] });
    const reused = doctor.start({ error: 'different error' });
    await until(() => entered);
    finishLoop({ finished: true, turns: 2, report: { summary: 'No git', rootCause: 'missing package',
      evidence: ['git missing'], commands: [{ command: 'apt-get install git', runHere: true }] } });
    await until(() => doctor.get(started.runId).status !== 'running');
    return { invalid, started, reused, view: doctor.get(started.runId), missing: doctor.get('unknown'),
      cancelFinished: doctor.cancel(started.runId), effects };
  });
  assert.equal(result.reused.reused, true);
  assert.equal(result.view.status, 'done');
  assert.equal(result.view.steps.length, 1);
  assert.equal(result.view.report.commands[0].runHere, false);
  assert.equal(result.effects.filter(e => e[0] === 'exec').length, 1);
});

test('B35 doctor cancellation aborts the active loop and clears controller', async () => {
  const result = await differential(async reference => {
    const effects = [];
    const { fs } = doctorPorts(effects);
    const api = make(reference, 'doctor', { fs });
    let entered = false;
    const doctor = api.createEnvironmentDoctor({
      resolveTarget: () => ({ target: {}, model: 'fixture' }), probe: async () => ({ account: { uid: 1000 } }),
      platform: 'fixture', pathEnv: '', now: () => instant,
      loop: options => new Promise((_resolve, reject) => {
        entered = true;
        options.signal.addEventListener('abort', () => {
          effects.push(['aborted', options.signal.aborted]);
          reject(Object.assign(new Error('cancelled fixture'), { cancelled: true }));
        }, { once: true });
      }),
    });
    const start = doctor.start({ error: 'fixture failure' });
    await until(() => entered);
    const cancelled = doctor.cancel(start.runId);
    await until(() => doctor.get(start.runId).status !== 'running');
    return { cancelled, again: doctor.cancel(start.runId), missing: doctor.cancel('missing'), view: doctor.get(start.runId), effects };
  });
  assert.equal(result.view.status, 'cancelled');
  assert.equal(result.view.error, null);
  assert.equal(result.again, false);
});

test('B35 doctor resolves unavailable target synchronously and records probe rejection', async () => {
  await differential(async reference => {
    const effects = [];
    const { fs } = doctorPorts(effects);
    const api = make(reference, 'doctor', { fs });
    const unavailable = api.createEnvironmentDoctor({ resolveTarget() { throw new Error('target unavailable'); },
      probe: forbidden, pathEnv: '', platform: 'fixture' }).start({ error: 'failure' });
    const doctor = api.createEnvironmentDoctor({
      resolveTarget: () => ({ target: {}, model: 'fixture' }),
      probe: async () => { throw new Error('SECRET probe failed'); }, loop: forbidden,
      now: () => instant, pathEnv: '', platform: 'fixture',
    });
    const start = doctor.start({ error: 'fixture failure' });
    await until(() => doctor.get(start.runId).status !== 'running');
    return { unavailable, view: doctor.get(start.runId), cancel: doctor.cancel(start.runId), effects };
  });
});

function gitDeps(effects, changes = {}) {
  const dir = { id: 'd', path: '/fixture/repo', baseBranch: 'main' };
  const owner = { id: 'owner', dirId: 'd', worktreePath: '/fixture/worktree', branch: 'topic', workspaceState: 'ready' };
  return {
    records: new Map([['owner', owner], ['child', { id: 'child', workspaceOwnerSessionId: 'owner' }]]),
    directories: new Map([['d', dir]]),
    existsSync: file => { effects.push(['exists', file]); return true; },
    readFile: async file => { effects.push(['readFile', file]); return Buffer.from('fixture\ntext\n'); },
    gitRunQueued: async (...args) => { effects.push(['git', ...copy(args)]); return 'fixture git output'; },
    gitBaseBranch: async () => 'main',
    mergeStateCached: (...args) => { effects.push(['cached', ...copy(args)]); return { state: 'cached' }; },
    mergeStateFresh: async (...args) => { effects.push(['fresh', ...copy(args)]); return { state: 'fresh' }; },
    isWorktreeActive: id => { effects.push(['active', id]); return true; },
    executeMergeBack: async () => ({ ok: true }),
    autoSyncSiblingWorktrees: async () => [],
    appendEvent: (...args) => effects.push(['appendEvent', ...copy(args)]),
    workspaceBroadcast: (...args) => effects.push(['broadcast', ...copy(args)]),
    gitMergeBack: async () => ({ ok: true }),
    gitSyncFromBase: async () => ({ ok: true, merged: false }),
    gitRebaseResolve: async () => ({ ok: true, done: true }),
    resolveTaskWorktree: () => ({ token: 'task-token', branch: 'task-branch', worktreePath: '/fixture/task', dir }),
    cleanupTaskWorktree: async () => ({ ok: true }),
    untrackedFileFacts: async (_read, worktree, relative) => {
      effects.push(['fileFacts', worktree, relative]); return { additions: 2, binary: false };
    },
    isProbablyBinary: () => false,
    logger: { log: (...args) => effects.push(['log', ...args]), warn: (...args) => effects.push(['warn', ...args]) },
    ...changes,
  };
}
function mountGit(api, deps) {
  let route;
  api.mountSessionGitHostRoute({ post(url, handler) {
    assert.equal(url, '/api/__host/session-git'); route = handler;
  } }, deps);
  assert.equal(typeof route, 'function');
  return route;
}
async function invokeGit(route, body, local = true) {
  const res = response();
  await route({ body, local }, res);
  return { status: res.statusCode, body: res.body };
}
test('B35 session-git refuses remote requests before reading body or running dependencies', async () => {
  const result = await differential(async reference => {
    const effects = [];
    const api = make(reference, 'git', { isLocalRequest: req => { effects.push(['local', req.local]); return req.local; } });
    const route = mountGit(api, gitDeps(effects));
    const res = response();
    const request = { local: false, get body() { effects.push(['body.read']); throw new Error('must not read remote body'); } };
    const value = route(request, res);
    return { promise: !!value && typeof value.then === 'function', status: res.statusCode, body: res.body, effects };
  });
  assert.equal(result.status, 404);
  assert.deepEqual(result.effects, [['local', false]]);
});

test('B35 session-git projects workspace owner and validates unknown/malformed operations', async () => {
  await differential(async reference => {
    const effects = [];
    const api = make(reference, 'git');
    const route = mountGit(api, gitDeps(effects));
    const results = [];
    for (const body of [{ op: 'session', sessionId: 'child' }, { op: 'lookup', sessionId: 'owner', dirId: 'd' },
      { op: 'session', sessionId: 'missing' }, { op: 'unknown' }, [], null]) {
      results.push(await invokeGit(route, body));
    }
    return { results, effects };
  });
});

test('B35 session-git preserves git argv coercion, maxBuffer facts and opaque internal failures', async () => {
  await differential(async reference => {
    const effects = [];
    let mode = 'ok';
    const api = make(reference, 'git');
    const route = mountGit(api, gitDeps(effects, {
      gitRunQueued: async (repo, args, options) => {
        effects.push(['git', repo, args, options]);
        if (mode === 'buffer') throw Object.assign(new Error('too much output'), { code: 'ERR_CHILD_PROCESS_STDIO_MAXBUFFER', stderr: 'fixture stderr' });
        return null;
      },
      untrackedFileFacts: async () => { throw new Error('SECRET internal failure'); },
    }));
    const ok = await invokeGit(route, { op: 'git', repo: '/fixture/repo', args: ['status', 7, null], maxBuffer: '64', raw: true });
    mode = 'buffer';
    const failed = await invokeGit(route, { op: 'git', repo: '/fixture/repo', args: [], maxBuffer: 0, raw: 1 });
    const internal = await invokeGit(route, { op: 'read-facts', worktree: '/fixture/repo', paths: ['file'] });
    return { ok, failed, internal, effects };
  });
});

test('B35 session-git rebase rejection broadcasts fresh state and retains lease facts', async () => {
  const result = await differential(async reference => {
    const effects = [];
    const api = make(reference, 'git');
    const route = mountGit(api, gitDeps(effects, {
      gitRebaseResolve: async (dir, session, action, options) => {
        effects.push(['rebase', dir.id, session.id, action, options.activeCheck()]);
        throw Object.assign(new Error('fixture leased'), { code: 'SESSION_LEASED', operationId: 'op-1', queueDepth: 2, stderr: 'fixture' });
      },
    }));
    return { result: await invokeGit(route, { op: 'session-rebase', sessionId: 'owner', action: 'unknown' }), effects };
  });
  assert.equal(result.result.body.error.code, 'SESSION_LEASED');
  assert.equal(result.effects.filter(e => e[0] === 'broadcast').length, 1);
  assert.equal(result.effects.filter(e => e[0] === 'appendEvent').length, 0);
});

test('B35 session-git task cleanup broadcasts only successful completion with strict force', async () => {
  for (const resultValue of [{ ok: true }, { ok: false }, null]) {
    await differential(async reference => {
      const effects = [];
      const api = make(reference, 'git');
      const route = mountGit(api, gitDeps(effects, {
        cleanupTaskWorktree: async (id, options) => { effects.push(['cleanup', id, options]); return resultValue; },
      }));
      return { result: await invokeGit(route, { op: 'task-cleanup', taskId: 'task-id', force: 'yes' }), effects };
    });
  }
});

test('B35 nine migrated APIs preserve frozen export names and function arities', () => {
  for (const kind of Object.keys(definitions)) {
    const oldApi = make(true, kind);
    const newApi = make(false, kind);
    const expected = Object.keys(oldApi).sort();
    // runCliRequest is the new executable bridge, and resolveRestartBinaries was
    // added by fix(restart) cache fallback, in addition to the frozen API.
    const extraExports = new Set(['runCliRequest', 'resolveRestartBinaries']);
    assert.deepEqual(Object.keys(newApi).filter(name => !extraExports.has(name)).sort(), expected, kind);
    for (const name of expected) {
      assert.equal(typeof newApi[name], typeof oldApi[name], kind + '.' + name);
      if (typeof oldApi[name] === 'function') assert.equal(newApi[name].length, oldApi[name].length, kind + '.' + name + '.length');
    }
  }
});

'use strict';

const assert = require('node:assert/strict');
const { EventEmitter } = require('node:events');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { PassThrough } = require('node:stream');
const test = require('node:test');

const {
  INSTALL_SCHEMA_VERSION,
  NODE_ARTIFACTS,
  QWEN_AUDIO_NODE_VERSION,
  QWEN_AUDIO_PACKAGE,
  QWEN_AUDIO_PACKAGE_INTEGRITY,
  QWEN_AUDIO_PACKAGE_VERSION,
  createQwenAudioInstaller,
  downloadWithRetry,
  platformKey,
  safeChildEnv,
} = require('../src/native/binding').qwenAudioInstaller;
const {
  createQwenAudioSupervisor,
  fleetRuntimeKey,
  redactLogLine,
} = require('../src/native/binding').qwenAudioSupervisor;
const { createVoiceRuntimeHost, HOST_PATH } = require('../src/native/binding').voiceRuntimeHost;

function tempDir(prefix) {
  return fs.mkdtempSync(path.join(os.tmpdir(), prefix));
}

function seedInstalledRuntime(runtimeRoot, platform = process.platform, arch = process.arch) {
  const key = platformKey(platform, arch);
  const artifact = NODE_ARTIFACTS[key];
  assert.ok(artifact, `test platform ${key} has a pinned Node artifact`);
  const directory = `qwen-${QWEN_AUDIO_PACKAGE_VERSION}-node-${QWEN_AUDIO_NODE_VERSION}-${key}`;
  const base = path.join(runtimeRoot, 'versions', directory);
  const nodePath = path.join(base, 'node', 'bin', 'node');
  const packageRoot = path.join(base, 'app', 'node_modules', QWEN_AUDIO_PACKAGE);
  fs.mkdirSync(path.dirname(nodePath), { recursive: true });
  fs.writeFileSync(nodePath, '#!/bin/sh\nexit 0\n', { mode: 0o755 });
  fs.mkdirSync(path.join(packageRoot, 'cli', 'bin'), { recursive: true });
  fs.mkdirSync(path.join(packageRoot, 'server', 'src'), { recursive: true });
  fs.writeFileSync(path.join(packageRoot, 'package.json'), JSON.stringify({
    name: QWEN_AUDIO_PACKAGE,
    version: QWEN_AUDIO_PACKAGE_VERSION,
  }));
  fs.writeFileSync(path.join(packageRoot, 'cli', 'bin', 'qwenaudio.mjs'), '');
  fs.writeFileSync(path.join(packageRoot, 'server', 'src', 'index.mjs'), '');
  fs.writeFileSync(path.join(runtimeRoot, 'active.json'), JSON.stringify({
    schemaVersion: INSTALL_SCHEMA_VERSION,
    directory,
    package: {
      name: QWEN_AUDIO_PACKAGE,
      version: QWEN_AUDIO_PACKAGE_VERSION,
      integrity: QWEN_AUDIO_PACKAGE_INTEGRITY,
    },
    node: { version: QWEN_AUDIO_NODE_VERSION, sha256: artifact.sha256 },
    installedAt: '2026-07-31T00:00:00.000Z',
  }));
  return { base, nodePath, packageRoot };
}

test('installer resolves only the pinned, integrity-recorded private runtime', () => {
  const root = tempDir('multicc-qwen-installer-');
  const seeded = seedInstalledRuntime(root);
  const installer = createQwenAudioInstaller({ runtimeRoot: root, log: { error() {} } });
  assert.deepEqual(installer.status(), {
    state: 'ready',
    installed: true,
    supported: true,
    platform: platformKey(),
    package: { name: QWEN_AUDIO_PACKAGE, version: QWEN_AUDIO_PACKAGE_VERSION },
    node: { version: QWEN_AUDIO_NODE_VERSION, managed: true },
    progress: null,
    lastError: null,
  });
  assert.equal(installer.resolveInstalled().nodePath, seeded.nodePath);

  const manifest = JSON.parse(fs.readFileSync(path.join(root, 'active.json'), 'utf8'));
  manifest.package.integrity = 'sha512-wrong';
  fs.writeFileSync(path.join(root, 'active.json'), JSON.stringify(manifest));
  assert.equal(installer.resolveInstalled(), null, 'a stale or tampered manifest fails closed');
});

test('installer reports unsupported platforms without downloading or leaving a lock', async () => {
  const root = tempDir('multicc-qwen-unsupported-');
  let fetched = false;
  const installer = createQwenAudioInstaller({
    runtimeRoot: root,
    platform: 'win32',
    arch: 'x64',
    fetchImpl: async () => { fetched = true; },
    log: { error() {} },
  });
  await assert.rejects(installer.install(), error => error.code === 'platform_unsupported');
  assert.equal(fetched, false);
  assert.equal(fs.existsSync(path.join(root, '.install.lock')), false);
  assert.deepEqual(installer.status().lastError, {
    code: 'platform_unsupported',
    message: '当前平台暂不支持自动安装 Qwen Audio Runtime',
  });
});

test('installer never steals an old lock from a still-live process', async () => {
  const root = tempDir('multicc-qwen-live-lock-');
  const lock = path.join(root, '.install.lock');
  fs.writeFileSync(lock, JSON.stringify({ pid: process.pid, startedAt: 'old' }), { mode: 0o600 });
  const old = new Date(Date.now() - 60 * 60 * 1000);
  fs.utimesSync(lock, old, old);
  let fetched = false;
  const installer = createQwenAudioInstaller({
    runtimeRoot: root,
    fetchImpl: async () => { fetched = true; },
    log: { error() {} },
  });
  await assert.rejects(installer.install(), error => error.code === 'install_locked');
  assert.equal(fetched, false);
  assert.equal(fs.existsSync(lock), true);
});

test('package installer uses an isolated home and the official npm registry', () => {
  const env = safeChildEnv('/private/node/bin/node', '/private/qwen/npm-cache');
  assert.equal(env.HOME, '/private/qwen/npm-cache');
  assert.equal(env.npm_config_registry, 'https://registry.npmjs.org/');
  assert.equal(env.NPM_TOKEN, undefined);
  assert.equal(env.NODE_AUTH_TOKEN, undefined);
});

test('runtime download retries transient failures and removes partial files', async () => {
  const root = tempDir('multicc-qwen-download-retry-');
  const target = path.join(root, 'runtime.tar.gz');
  let attempts = 0;
  const bytes = Buffer.from('verified-download');
  const fetchImpl = async () => {
    attempts++;
    if (attempts === 1) throw new Error('temporary network failure');
    return new Response(bytes, { status: 200 });
  };
  await downloadWithRetry('https://nodejs.org/runtime.tar.gz', target, {
    fetchImpl,
    attempts: 2,
    retryDelayMs: 1,
    sleep: async () => {},
    maxBytes: 1024,
  });
  assert.equal(attempts, 2);
  assert.deepEqual(fs.readFileSync(target), bytes);
});

class FakeChild extends EventEmitter {
  constructor() {
    super();
    this.pid = undefined;
    this.exitCode = null;
    this.signalCode = null;
    this.stdout = new PassThrough();
    this.stderr = new PassThrough();
  }

  kill(signal) {
    if (this.exitCode !== null || this.signalCode !== null) return;
    this.signalCode = signal;
    queueMicrotask(() => this.emit('exit', null, signal));
  }
}

function gatewayRecords() {
  return new Map([
    ['commander-1', {
      id: 'commander-1', dirId: 'dir-1', type: 'commander', kind: 'chat', label: 'Commander',
    }],
    ['gateway-1', {
      id: 'gateway-1', dirId: 'dir-1', type: 'gateway', kind: 'voice',
      gatewayKind: 'qwen-audio', enabled: true, commanderSessionId: 'commander-1',
    }],
  ]);
}

test('supervisor starts one isolated Fleet process and injects only the voice credential', async () => {
  const root = tempDir('multicc-qwen-supervisor-');
  const packageRoot = path.join(root, 'package');
  const runtime = {
    nodePath: '/private/runtime/node',
    packageRoot,
    serverEntry: path.join(packageRoot, 'server', 'src', 'index.mjs'),
    fleetConfigRoot: path.join(root, 'fleets'),
  };
  fs.mkdirSync(path.dirname(runtime.serverEntry), { recursive: true });
  fs.writeFileSync(runtime.serverEntry, '');
  const installer = {
    resolveInstalled: () => runtime,
    status: () => ({ installed: true, package: { version: QWEN_AUDIO_PACKAGE_VERSION } }),
  };
  let spawnSpec;
  const child = new FakeChild();
  const supervisor = createQwenAudioSupervisor({
    childProxyEnv: async env => ({ ...env, https_proxy: 'http://proxy.test:8080', no_proxy: 'localhost,127.0.0.1',
      MULTICC_RUST_ADDON: '/private/custom/addon.node', MULTICC_RUST_PREBUILT_DIR: '/private/custom/prebuilt' }),
    records: gatewayRecords(),
    directories: new Map([['dir-1', { id: 'dir-1', path: '/tmp/fleet-one' }]]),
    installer,
    getConfig: () => ({
      apiKey: 'dashscope-secret',
      model: 'qwen-audio-3.0-realtime-plus',
      voice: 'longanqian',
    }),
    getBaseUrl: () => 'http://127.0.0.1:3000',
    acpAgentPath: '/opt/multicc/src/native/binding.js',
    spawnImpl(command, args, options) {
      spawnSpec = { command, args, options };
      return child;
    },
    fetchImpl: async () => ({
      status: 200,
      json: async () => ({
        voiceConfigured: true,
        realtimeModel: 'qwen-audio-3.0-realtime-plus',
        backend: { ok: true, kind: 'acp' },
      }),
    }),
    healthIntervalMs: 60000,
    startTimeoutMs: 1000,
  });

  const started = await supervisor.start('dir-1');
  assert.equal(started.state, 'running');
  assert.equal(spawnSpec.command, runtime.nodePath);
  assert.deepEqual(spawnSpec.args, [runtime.serverEntry]);
  assert.equal(spawnSpec.options.env.QWEN_AUDIO_REALTIME_API_KEY, 'dashscope-secret');
  assert.equal(spawnSpec.options.env.AGENT_PROTOCOL, 'acp');
  assert.equal(spawnSpec.options.env.https_proxy, 'http://proxy.test:8080');
  assert.equal(spawnSpec.options.env.no_proxy, 'localhost,127.0.0.1');
  assert.equal(spawnSpec.options.env.MULTICC_RUST_ADDON, '/private/custom/addon.node');
  assert.equal(spawnSpec.options.env.MULTICC_RUST_PREBUILT_DIR, '/private/custom/prebuilt');
  assert.equal(spawnSpec.options.env.ACP_COMMAND, runtime.nodePath);
  assert.deepEqual(JSON.parse(spawnSpec.options.env.ACP_ARGS), [
    '/opt/multicc/src/native/binding.js', '--directory-id', 'dir-1',
  ]);
  assert.equal(spawnSpec.options.env.ACP_WORKSPACE, '/tmp/fleet-one');
  assert.equal(spawnSpec.options.env.MULTICC_BASE_URL, 'http://127.0.0.1:3000');
  assert.equal(spawnSpec.options.env.ANTHROPIC_API_KEY, undefined);
  assert.equal(spawnSpec.options.env.OPENAI_API_KEY, undefined);
  assert.equal(path.basename(spawnSpec.options.env.QWAUDIO_CONFIG_DIR), fleetRuntimeKey('dir-1'));
  assert.doesNotMatch(JSON.stringify(started), /dashscope-secret|ACP_ARGS|private\/runtime/);

  await supervisor.stopAll();
  assert.equal(supervisor.status('dir-1').state, 'stopped');
});

test('supervisor fails closed before spawn when the DashScope key is missing', async () => {
  let spawned = false;
  const supervisor = createQwenAudioSupervisor({
    childProxyEnv: async env => ({ ...env, https_proxy: 'http://proxy.test:8080', no_proxy: 'localhost,127.0.0.1' }),
    records: gatewayRecords(),
    directories: new Map([['dir-1', { id: 'dir-1', path: '/tmp/fleet-one' }]]),
    installer: {
      resolveInstalled: () => ({ nodePath: '/node', packageRoot: '/pkg', serverEntry: '/pkg/server.mjs', fleetConfigRoot: '/tmp/fleets' }),
      status: () => ({ installed: true, package: { version: QWEN_AUDIO_PACKAGE_VERSION } }),
    },
    getConfig: () => ({ apiKey: '' }),
    getBaseUrl: () => 'http://127.0.0.1:3000',
    acpAgentPath: '/opt/multicc/src/native/binding.js',
    spawnImpl: () => { spawned = true; },
  });
  const result = await supervisor.start('dir-1');
  assert.equal(spawned, false);
  assert.equal(result.state, 'qwen_api_key_missing');
  assert.deepEqual(result.lastError, {
    code: 'qwen_api_key_missing',
    message: '尚未配置 Qwen Audio 的 DashScope API Key',
  });
});

test('runtime log redaction removes injected credentials and bearer tokens', () => {
  const line = redactLogLine(
    'failed key=dashscope-secret Authorization: Bearer abcdefghijklmnop',
    ['dashscope-secret'],
  );
  assert.equal(line.includes('dashscope-secret'), false);
  assert.equal(line.includes('abcdefghijklmnop'), false);
});

function createApp() {
  const routes = new Map();
  return {
    routes,
    post(routePath, handler) { routes.set(`POST ${routePath}`, handler); },
  };
}

function response() {
  return {
    statusCode: 200,
    body: null,
    status(code) { this.statusCode = code; return this; },
    json(body) { this.body = body; return this; },
  };
}

function localRequest(body) {
  return {
    body,
    ip: '127.0.0.1',
    headers: { host: '127.0.0.1:3456' },
    socket: { remoteAddress: '127.0.0.1' },
    connection: { remoteAddress: '127.0.0.1' },
  };
}

// The public /api/voice-runtime* and per-Fleet runtime routes are owned by the
// Rust front door; this host port is the Node runtime facts it calls back for.
function mountRuntimeHost(installer, supervisor) {
  const app = createApp();
  createVoiceRuntimeHost({
    service: {
      inspectGlobal: () => ({ ok: true, gateway: { configured: false, enabled: false }, legacy: [] }),
      ensureGlobal: () => ({ ok: true }),
      removeGlobal: () => ({ ok: true }),
    },
    launchRegistry: {
      issue: () => ({ ok: true }),
      resolve: () => ({ ok: false }),
      revoke: () => {},
    },
    runtime: null,
    getBaseUrl: () => 'http://127.0.0.1:3456',
    log: { error() {} },
    installer,
    supervisor,
  }).mountRoutes(app);
  const handler = app.routes.get(`POST ${HOST_PATH}`);
  assert.equal(typeof handler, 'function');
  return handler;
}

async function invoke(handler, body) {
  const res = response();
  await handler(localRequest(body), res);
  return res;
}

test('runtime host ops expose path-free status and start one asynchronous install', async () => {
  let installs = 0;
  let reconciles = 0;
  const installer = {
    status: () => ({ state: installs ? 'installing' : 'not_installed', installed: false }),
    startInstall() { installs++; return { state: 'installing', installed: false }; },
    waitForInstall: async () => ({}),
  };
  const supervisor = {
    status: directoryId => ({ directoryId, state: 'stopped', desired: true }),
    reconcileAll() { reconciles++; },
    restart: async directoryId => ({ directoryId, state: 'running' }),
  };
  const handler = mountRuntimeHost(installer, supervisor);

  let res = await invoke(handler, { op: 'runtimeInstall' });
  assert.deepEqual(res.body, { installed: false, runtime: { state: 'installing', installed: false } });
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(installs, 1);
  assert.equal(reconciles, 1);

  res = await invoke(handler, { op: 'runtimeGet' });
  assert.deepEqual(res.body, { runtime: { state: 'installing', installed: false } });

  res = await invoke(handler, { op: 'fleetRuntime', id: 'dir-1' });
  assert.deepEqual(res.body, {
    projectsGlobal: false,
    status: { directoryId: 'dir-1', state: 'stopped', desired: true },
  });
});

test('安装环境保留统一入口生成的大小写代理但剔除凭证', () => {
  const source = { PATH: '/bin', https_proxy: 'http://proxy.test:8080', HTTPS_PROXY: 'http://proxy.test:8080', no_proxy: 'localhost,127.0.0.1', ALL_PROXY: 'socks5://proxy.test:1080', NPM_TOKEN: 'not-inherited' };
  const env = safeChildEnv('/private/node/bin/node', '/private/cache', source);
  for (const key of ['https_proxy', 'HTTPS_PROXY', 'no_proxy', 'ALL_PROXY']) assert.equal(env[key], source[key]);
  assert.equal(env.NPM_TOKEN, undefined);
});

const frozenInstaller = require('./helpers/legacy-qwen-audio-installer');
const frozenSupervisor = require('./helpers/legacy-qwen-audio-supervisor');

test('batch31 supervisor helpers and synchronous validation match frozen behavior', () => {
  const native = require('../src/native/binding').qwenAudioSupervisor;
  for (const key of ['GLOBAL_KEY', 'HEALTH_INTERVAL_MS', 'MAX_RESTARTS_PER_WINDOW', 'RESTART_WINDOW_MS', 'START_TIMEOUT_MS']) {
    assert.equal(native[key], frozenSupervisor[key]);
  }
  for (const id of ['dir-1', '__global__', '工作区😀', '', null, 12]) {
    assert.equal(native.fleetRuntimeKey(id), frozenSupervisor.fleetRuntimeKey(id));
    for (const [start, span] of [[undefined, undefined], [40000, 128], ['port:', 3]]) {
      assert.equal(native.preferredPort(id, start, span), frozenSupervisor.preferredPort(id, start, span));
    }
  }
  for (const code of ['directory_not_found', 'voice_gateway_not_found', 'voice_gateway_disabled',
    'commander_not_found', 'commander_ambiguous', 'commander_binding_stale', 'voice_gateway_ambiguous',
    'qwen_runtime_not_installed', 'qwen_api_key_missing', 'directory_path_missing', 'port_unavailable',
    'spawn_failed', 'startup_failed', 'restart_budget_exhausted', 'unknown', undefined]) {
    assert.deepEqual(native.publicError(code), frozenSupervisor.publicError(code));
  }
  for (const value of [null, false, Buffer.from('secret\r\nBearer abcdefghijklmn'), '😀'.repeat(700), 'x secret secret']) {
    assert.equal(native.redactLogLine(value, ['secret', '']), frozenSupervisor.redactLogLine(value, ['secret', '']));
  }
  const valid = { records: new Map(), directories: new Map(), installer: { resolveInstalled() {} },
    getConfig() {}, getBaseUrl() {}, acpAgentPath: '/agent' };
  const errorOf = (api, options) => {
    try { api.createQwenAudioSupervisor(options); }
    catch (e) { return [e.name, e.message]; }
    assert.fail('invalid options must throw synchronously');
  };
  for (const options of [undefined, { ...valid, records: [] }, { ...valid, directories: null },
    { ...valid, installer: {} }, { ...valid, getConfig: null }, { ...valid, getBaseUrl: 1 },
    { ...valid, acpAgentPath: 'relative' }]) {
    assert.deepEqual(errorOf(native, options), errorOf(frozenSupervisor, options));
  }
});

// Exercise the frozen module with primitive IO substitutions only. No supervisor
// decision is shared with the native owner; both use the same deterministic clock.
function supervisorDifferentialApi(kind, net) {
  const binding = require('../src/native/binding');
  if (kind === 'native') return binding.getNative().qwenAudioSupervisorApi({
    crypto: require('node:crypto'), net, path, process,
    domain: binding.voiceGatewayDomain,
    ensurePrivateDir: binding.runtimeSecurity.ensurePrivateDir,
    frontendPromptDir: path.join(__dirname, '../src/voice/frontend-prompt'),
  });
  const Module = require('node:module');
  const filename = require.resolve('./helpers/legacy-qwen-audio-supervisor');
  const frozen = new Module(filename, module);
  frozen.filename = filename;
  frozen.paths = Module._nodeModulePaths(path.dirname(filename));
  const original = frozen.require.bind(frozen);
  frozen.require = name => name === 'net' ? net : original(name);
  frozen._compile(fs.readFileSync(filename, 'utf8'), filename);
  return frozen.exports;
}

test('batch31 supervisor lifecycle differentially preserves restart budgets, health and shutdown', async () => {
  async function scenario(kind, mode) {
    const root = tempDir('multicc-qwen-supervisor-diff-');
    const timers = new Set();
    const originals = { setTimeout, clearTimeout, setInterval, clearInterval };
    const addTimer = repeat => (fn, ms) => {
      const timer = { fn, ms, repeat, unref() {} };
      timers.add(timer);
      return timer;
    };
    const events = [];
    const probes = [];
    let clock = 1000000;
    let healthy = true;
    let holdExit = false;
    let releaseHealth;
    let healthGate = null;
    const children = [];
    const net = { createServer() {
      const server = new EventEmitter();
      server.unref = () => {};
      server.listen = (port, host, cb) => {
        probes.push([port, host]);
        queueMicrotask(() => mode === 'ports' ? server.emit('error', new Error('occupied')) : cb());
      };
      server.close = cb => queueMicrotask(cb);
      return server;
    } };
    const api = supervisorDifferentialApi(kind, net);
    const records = gatewayRecords();
    const runtime = { nodePath: '/private/runtime/node', packageRoot: '/private/runtime/package',
      serverEntry: '/private/runtime/package/server/index.mjs', fleetConfigRoot: path.join(root, 'fleets') };
    let supervisor;
    const flush = async () => { for (let i = 0; i < 6; i++) await new Promise(resolve => setImmediate(resolve)); };
    const fire = async ms => {
      const timer = [...timers].find(t => t.ms === ms);
      assert.ok(timer, `expected timer ${ms}`);
      if (!timer.repeat) timers.delete(timer);
      await timer.fn();
      await flush();
    };
    try {
      Object.assign(globalThis, { setTimeout: addTimer(false), setInterval: addTimer(true),
        clearTimeout: t => timers.delete(t), clearInterval: t => timers.delete(t) });
      supervisor = api.createQwenAudioSupervisor({ records,
        directories: new Map([['dir-1', { path: '/tmp/fleet-one' }]]),
        installer: { resolveInstalled: () => mode === 'missing-runtime' ? null : runtime,
          status: () => ({ installed: true, package: { version: 'fixture' } }),
          install: async () => { throw Object.assign(new Error('private message'), { code: 'install_failed' }); } },
        getConfig: () => ({ apiKey: mode === 'missing-key' ? '' : 'private-key' }),
        getBaseUrl: () => 'http://127.0.0.1:3000', acpAgentPath: '/agent', now: () => clock,
        childProxyEnv: async () => ({ HOME: '/home', PATH: '/bin', HTTPS_PROXY: 'http://proxy', OPENAI_API_KEY: 'excluded' }),
        spawnImpl(command, args, options) {
          events.push(['spawn', command, args, { ...options, env: { ...options.env,
            QWAUDIO_CONFIG_DIR: options.env.QWAUDIO_CONFIG_DIR.replace(root, '<root>'),
            ACP_WORKSPACE: options.env.ACP_WORKSPACE.replace(root, '<root>') } }]);
          if (mode === 'spawn') throw new Error('private spawn error');
          const child = new FakeChild();
          child.kill = signal => {
            events.push(['kill', signal]);
            child.signalCode = signal;
            if (!holdExit) queueMicrotask(() => child.emit('exit', null, signal));
          };
          children.push(child);
          if (mode === 'early-error') queueMicrotask(() => child.emit('error', new Error('early process error')));
          return child;
        },
        fetchImpl: async () => { if (healthGate) await healthGate;
          return { json: async () => ({ voiceConfigured: healthy, backend: { ok: healthy }, realtimeModel: 'fixture' }) }; },
        log: { error: (...a) => events.push(['log', ...a]) },
      });
      const snapshots = [Object.keys(supervisor), Object.isFrozen(supervisor), supervisor.status('unknown'), supervisor.status('dir-1')];
      if (mode === 'concurrent') healthGate = new Promise(resolve => { releaseHealth = resolve; });
      const first = supervisor.start('dir-1');
      assert.ok(first instanceof Promise);
      if (mode === 'concurrent') {
        const second = supervisor.start('dir-1');
        await flush();
        assert.equal(children.length, 1);
        snapshots.push(supervisor.status('dir-1'));
        releaseHealth();
        snapshots.push(await second);
      }
      snapshots.push(await first);
      if (mode === 'spawn') {
        for (const ms of [1000, 2000, 5000, 10000, 30000]) { await fire(ms); snapshots.push(supervisor.status('dir-1')); }
        assert.equal(supervisor.status('dir-1').lastError.code, 'restart_budget_exhausted');
      } else if (mode === 'health') {
        healthy = false;
        for (let i = 0; i < 3; i++) await fire(api.HEALTH_INTERVAL_MS);
        snapshots.push(supervisor.status('dir-1'));
        healthy = true;
        await fire(1000);
        snapshots.push(supervisor.status('dir-1'));
      } else if (mode === 'stop-timeout') {
        holdExit = true;
        const stopped = supervisor.stop('dir-1');
        await fire(3000);
        snapshots.push(await stopped);
        children[0].emit('exit', null, 'SIGTERM');
      } else if (mode === 'missing-runtime') {
        const immediate = supervisor.reconcile('dir-1', { installIfNeeded: true });
        assert.equal(immediate instanceof Promise, false);
        snapshots.push(immediate);
        await flush();
        snapshots.push(supervisor.status('dir-1'));
      }
      await supervisor.stopAll();
      await flush();
      snapshots.push(supervisor.status('dir-1'));
      assert.equal([...timers].filter(t => [1000, 2000, 5000, 10000, 30000].includes(t.ms)).length, 0);
      return { snapshots, events, probes };
    } finally {
      Object.assign(globalThis, originals);
      fs.rmSync(root, { recursive: true, force: true });
    }
  }
  for (const mode of ['concurrent', 'early-error', 'spawn', 'health', 'stop-timeout', 'missing-runtime', 'missing-key', 'ports']) {
    assert.deepEqual(await scenario('native', mode), await scenario('frozen', mode), mode);
  }
});

test('batch31 supervisor is retired and the packaged voice port binds its Rust owner', () => {
  const root = path.join(__dirname, '..');
  assert.equal(fs.existsSync(path.join(root, 'src/voice/qwen-audio-supervisor.js')), false);
  const ports = fs.readFileSync(path.join(root, 'native/addon/src/runtime_bridge_ports/voice.rs'), 'utf8');
  assert.match(ports, /qwenAudioSupervisorApi/);
  assert.match(ports, /c"supervisor",\s*c"qwenAudioSupervisor",\s*c"createQwenAudioSupervisor"/);
  assert.doesNotMatch(ports, /legacy-qwen|scheduleRestart|restartTimes|lifecycleChain/);
  const owner = fs.readFileSync(path.join(root, 'native/addon/src/qwen_audio_supervisor.rs'), 'utf8');
  for (const fn of ['fn start', 'fn stop', 'fn validate', 'fn schedule_restart', 'fn read_health', 'fn reconcile_all', 'fn environment']) {
    assert.ok(owner.includes(fn), fn);
  }
  const binding = fs.readFileSync(path.join(root, 'src/native/binding.js'), 'utf8');
  assert.match(binding, /runtimeBridgePorts\.make/);
  assert.ok(binding.trimEnd().split('\n').length <= 3000);
  const bundle = fs.readFileSync(path.join(root, 'scripts/desktop-bundle-server.js'), 'utf8');
  assert.match(bundle, /src\/native\/binding\.js/);
});

test('batch31 installer public helpers match the independent frozen implementation', () => {
  const native = require('../src/native/binding').qwenAudioInstaller;
  assert.deepEqual(native.NODE_ARTIFACTS, frozenInstaller.NODE_ARTIFACTS);
  assert.ok(Object.isFrozen(native.NODE_ARTIFACTS));
  for (const key of Object.keys(native.NODE_ARTIFACTS)) assert.ok(Object.isFrozen(native.NODE_ARTIFACTS[key]));
  for (const code of ['install_locked', 'platform_unsupported', 'download_failed',
    'node_integrity_mismatch', 'archive_extract_failed', 'package_install_failed',
    'package_integrity_mismatch', 'runtime_smoke_test_failed', 'secret-error', undefined]) {
    for (const fallback of [undefined, 'custom']) {
      assert.deepEqual(native.safeError({ code }, fallback), frozenInstaller.safeError({ code }, fallback));
    }
  }
  for (const source of [{}, { PATH: '/bin', TMPDIR: '/tmp', LANG: 'zh_CN', NPM_TOKEN: 'secret',
    NODE_AUTH_TOKEN: 'secret', NODE_EXTRA_CA_CERTS: '/cert', HTTPS_PROXY: 'http://proxy' }]) {
    assert.deepEqual(native.safeChildEnv('/node/bin/node', '/cache', source),
      frozenInstaller.safeChildEnv('/node/bin/node', '/cache', source));
  }
  const root = tempDir('multicc-qwen-hash-');
  try {
    const file = path.join(root, 'archive');
    fs.writeFileSync(file, Buffer.alloc(1024 * 1024 + 17, 42));
    assert.equal(native.sha256File(file), frozenInstaller.sha256File(file));
  } finally { fs.rmSync(root, { recursive: true, force: true }); }
});

test('batch31 installer downloads preserve retry, cancellation, partial cleanup and error semantics', async () => {
  const native = require('../src/native/binding').qwenAudioInstaller;
  async function scenario(api, kind) {
    const root = tempDir('multicc-qwen-diff-download-');
    const target = path.join(root, 'archive');
    const events = [];
    let count = 0;
    try {
      const fetchImpl = async () => {
        events.push(['fetch', ++count]);
        if (kind === 'retry' && count === 1) throw new Error('transient');
        if (kind === 'http') return { ok: false, status: 503 };
        if (kind === 'declared') return new Response('large', { headers: { 'content-length': '99' } });
        if (kind === 'stream') return { ok: true, body: { getReader() {
          return { read: async () => ({ value: Buffer.alloc(16), done: false }),
            cancel: async () => { events.push(['cancel']); } };
        } } };
        return new Response('ok');
      };
      let error;
      try { await api.downloadWithRetry('https://fixture.invalid/archive', target, {
        fetchImpl, attempts: 2, maxBytes: 8, retryDelayMs: 7,
        sleep: async ms => { events.push(['sleep', ms]); },
      }); } catch (e) { error = { code: e.code, message: e.message }; }
      return { events, error, exists: fs.existsSync(target),
        content: fs.existsSync(target) ? fs.readFileSync(target, 'utf8') : null };
    } finally { fs.rmSync(root, { recursive: true, force: true }); }
  }
  for (const kind of ['retry', 'http', 'declared', 'stream']) {
    assert.deepEqual(await scenario(native, kind), await scenario(frozenInstaller, kind), kind);
  }
});

test('batch31 installer lifecycle matches frozen rollback, stale locks and active pointer recovery', async () => {
  const native = require('../src/native/binding').qwenAudioInstaller;
  async function scenario(api, kind) {
    const root = tempDir('multicc-qwen-diff-lifecycle-');
    const events = [];
    const lock = path.join(root, '.install.lock');
    try {
      if (kind === 'installed') {
        seedInstalledRuntime(root);
        fs.unlinkSync(path.join(root, 'active.json'));
      } else if (kind !== 'digest') {
        fs.writeFileSync(lock, kind === 'live' ? JSON.stringify({ pid: process.pid }) : '{');
        if (kind !== 'fresh') {
          const old = new Date(Date.now() - 3600000);
          fs.utimesSync(lock, old, old);
        }
      }
      let release;
      const gate = new Promise(resolve => { release = resolve; });
      const installer = api.createQwenAudioInstaller({ runtimeRoot: root,
        now: () => '2026-01-01T00:00:00.000Z', log: { error: (...a) => events.push(a) },
        fetchImpl: async () => { events.push('fetch'); await gate; return new Response('wrong-digest'); },
      });
      const initial = installer.status();
      const first = installer.install();
      const second = installer.install();
      const pending = installer.waitForInstall();
      assert.equal(installer.waitForInstall(), pending);
      const during = installer.status();
      release();
      const settled = await Promise.allSettled([first, second, pending]);
      const normalize = result => result.status === 'fulfilled'
        ? { status: result.status, directory: result.value?.directory }
        : { status: result.status, code: result.reason.code, message: result.reason.message };
      return { initial, during, settled: settled.map(normalize), final: installer.status(), events,
        lock: fs.existsSync(lock), stages: fs.readdirSync(root).filter(n => n.startsWith('.install-')),
        stale: fs.readdirSync(root).filter(n => n.startsWith('.install.lock.stale-')).length,
        active: fs.existsSync(path.join(root, 'active.json'))
          ? JSON.parse(fs.readFileSync(path.join(root, 'active.json'), 'utf8')) : null };
    } finally { fs.rmSync(root, { recursive: true, force: true }); }
  }
  for (const kind of ['installed', 'digest', 'live', 'stale', 'fresh']) {
    assert.deepEqual(await scenario(native, kind), await scenario(frozenInstaller, kind), kind);
  }
});

test('batch31 Qwen installer production owner and packaged port are native', () => {
  const root = path.join(__dirname, '..');
  assert.equal(fs.existsSync(path.join(root, 'src/voice/qwen-audio-installer.js')), false);
  const ports = fs.readFileSync(path.join(root, 'native/addon/src/runtime_bridge_ports/voice.rs'), 'utf8');
  assert.match(ports, /qwenAudioInstallerApi/);
  assert.match(ports, /c"installer",\s*c"qwenAudioInstaller",\s*c"createQwenAudioInstaller"/);
  assert.doesNotMatch(ports, /legacy-qwen|performInstall|downloadWithRetry|acquireLock/);
  const owner = fs.readFileSync(path.join(root, 'native/addon/src/qwen_audio_installer.rs'), 'utf8');
  for (const name of ['fn acquire', 'fn stale', 'fn perform', 'fn retry_attempt', 'fn activate']) {
    assert.ok(owner.includes(name), name);
  }
  assert.match(owner, /AsyncTask/);
});

test('batch31 staged install differentially preserves command failures and activation boundary', async () => {
  const binding = require('../src/native/binding');
  const Module = require('node:module');
  const crypto = require('node:crypto');
  const digest = NODE_ARTIFACTS[platformKey()].sha256;
  // The deterministic archive is not the real pinned Node binary. Substitute
  // only its digest in both implementations; real digest rejection is tested above.
  const filename = require.resolve('./helpers/legacy-qwen-audio-installer');
  const frozenModule = new Module(filename, module);
  frozenModule.filename = filename;
  frozenModule.paths = Module._nodeModulePaths(path.dirname(filename));
  const originalRequire = frozenModule.require.bind(frozenModule);
  frozenModule.require = id => id === 'crypto' ? { ...crypto, createHash() {
    return { update() { return this; }, digest() { return digest; } };
  } } : originalRequire(id);
  frozenModule._compile(fs.readFileSync(filename, 'utf8'), filename);
  const native = binding.getNative().qwenAudioInstallerApi({
    fs, path, process, archiveDigest: async () => digest,
    ensurePrivateDir: binding.runtimeSecurity.ensurePrivateDir,
    atomicWriteJson: binding.runtimeSecurity.atomicWriteJson,
  });
  async function scenario(api, failure) {
    const root = tempDir('multicc-qwen-stage-diff-');
    const calls = [];
    let installer;
    let stage;
    const cause = new Error('injected command failure');
    try {
      const sourceEnv = { PATH: '/bin', HTTPS_PROXY: 'http://fixture-proxy', NPM_TOKEN: 'secret' };
      installer = api.createQwenAudioInstaller({ runtimeRoot: root,
        fetchImpl: async () => new Response('fixture archive'),
        childProxyEnv: async () => sourceEnv,
        now: () => '2026-01-01T00:00:00.000Z', log: { error() {} },
        run: async (command, args, options) => {
          const phase = command === 'tar' ? 'tar' : args.includes('install') ? 'npm' : 'smoke';
          if (phase === 'tar') stage = args[3];
          const normalize = value => JSON.parse(JSON.stringify(value).split(stage).join('<stage>').split(root).join('<root>'));
          calls.push({ phase, command: normalize(command), args: normalize(args), options: normalize(options),
            progress: installer.status().progress, active: fs.existsSync(path.join(root, 'active.json')) });
          if (phase === failure) throw cause;
          if (phase === 'tar') {
            const dir = path.join(stage, NODE_ARTIFACTS[platformKey()].file.replace(/\.tar\.gz$/, ''));
            fs.mkdirSync(path.join(dir, 'bin'), { recursive: true });
            fs.writeFileSync(path.join(dir, 'bin/node'), '#!/bin/sh\nexit 0\n', { mode: 0o755 });
          } else if (phase === 'npm') {
            const app = options.cwd;
            const pkg = path.join(app, 'node_modules', QWEN_AUDIO_PACKAGE);
            fs.mkdirSync(path.join(pkg, 'cli/bin'), { recursive: true });
            fs.mkdirSync(path.join(pkg, 'server/src'), { recursive: true });
            fs.writeFileSync(path.join(pkg, 'cli/bin/qwenaudio.mjs'), '');
            fs.writeFileSync(path.join(pkg, 'server/src/index.mjs'), '');
            fs.writeFileSync(path.join(pkg, 'package.json'), JSON.stringify({ name: QWEN_AUDIO_PACKAGE, version: QWEN_AUDIO_PACKAGE_VERSION }));
            fs.writeFileSync(path.join(app, 'package-lock.json'), failure === 'json' ? '{' : JSON.stringify({
              packages: { [`node_modules/${QWEN_AUDIO_PACKAGE}`]: {
                version: QWEN_AUDIO_PACKAGE_VERSION,
                integrity: failure === 'integrity' ? 'wrong' : QWEN_AUDIO_PACKAGE_INTEGRITY,
              } },
            }));
          }
          return { stdout: '', stderr: '' };
        },
      });
      let error;
      let runtime;
      try { runtime = await installer.install(); }
      catch (e) { error = { name: e.name, code: e.code, cause: e.cause === cause }; }
      const active = path.join(root, 'active.json');
      return { calls, error, directory: runtime?.directory, frozen: runtime ? Object.isFrozen(runtime) : null,
        status: installer.status(), lock: fs.existsSync(path.join(root, '.install.lock')),
        staging: fs.readdirSync(root).filter(n => n.startsWith('.install-')),
        active: fs.existsSync(active) ? JSON.parse(fs.readFileSync(active, 'utf8')) : null };
    } finally { fs.rmSync(root, { recursive: true, force: true }); }
  }
  for (const failure of ['tar', 'npm', 'smoke', 'json', 'integrity', 'success']) {
    assert.deepEqual(await scenario(native, failure), await scenario(frozenModule.exports, failure), failure);
  }
});

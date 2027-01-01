'use strict';

// Desktop shell test suite (see desktop/):
//   unit        port-chooser, health-probe, desktop-env, release-artifacts
//   integration backend-supervisor against tests/fixtures/desktop-fixture-server.js
//               (readiness gate, respawn, crash-loop, port-in-use, tree cleanup),
//               orphan-reclaim against a live fixture
//   gates       MULTICC_DESKTOP behavior of /api/restart, /api/desktop-shutdown,
//               /api/update, and the MULTICC_ENV_FILE relocation knob
//   static      electron security posture, lib purity, packaging config,
//               release workflow shape, icon dimensions
//
// Everything OS-specific is injected, so the suite runs on any dev box; the
// real server is never started and port 3000 is never touched.

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const os = require('os');
const path = require('path');
const net = require('net');
const http = require('http');
const { spawn, spawnSync } = require('child_process');
const { once } = require('node:events');

const ROOT = path.resolve(__dirname, '..');
const DESKTOP = path.join(ROOT, 'desktop');
const FIXTURE = path.join(ROOT, 'tests', 'fixtures', 'desktop-fixture-server.js');
const FOREGROUND_SUPERVISOR = path.join(ROOT, 'tests', 'fixtures', 'desktop-foreground-supervisor.js');

const {
  PortUnavailableError, desktopPorts, findFreePort, probePort, selectPort,
} = require(path.join(DESKTOP, 'lib', 'port-chooser.js'));
const { waitForReadiness } = require(path.join(DESKTOP, 'lib', 'health-probe.js'));
const desktopEnv = require(path.join(DESKTOP, 'lib', 'desktop-env.js'));
const { createBackendSupervisor } = require(path.join(DESKTOP, 'lib', 'backend-supervisor.js'));
const { reclaimOrphan, pidAlive } = require(path.join(DESKTOP, 'lib', 'orphan-reclaim.js'));
const releaseArtifacts = require(path.join(DESKTOP, 'lib', 'release-artifacts.js'));
const { verifyDesktopResources } = require('../scripts/desktop-verify-resources');
const { nativeResources } = require('../scripts/standalone-native-resources');

function tmpdir(prefix) {
  return fs.mkdtempSync(path.join(os.tmpdir(), prefix));
}

function reservePort() {
  return new Promise((resolve, reject) => {
    const srv = net.createServer();
    srv.listen(0, '127.0.0.1', () => {
      const port = srv.address().port;
      srv.close(() => resolve(port));
    });
    srv.on('error', reject);
  });
}

async function waitFor(fn, { timeoutMs = 8000, intervalMs = 100, what = 'condition' } = {}) {
  const deadline = Date.now() + timeoutMs;
  for (;;) {
    if (await fn()) return;
    if (Date.now() > deadline) throw new Error(`timeout waiting for ${what}`);
    await new Promise(r => setTimeout(r, intervalMs));
  }
}

function httpGet(url) {
  return new Promise((resolve, reject) => {
    http.get(url, res => {
      let body = '';
      res.on('data', d => { body += d; });
      res.on('end', () => resolve({ status: res.statusCode, body }));
    }).on('error', reject);
  });
}

function makeSupervisor(overrides) {
  const phases = [];
  const sup = createBackendSupervisor({
    spawn: overrides.spawn || spawn,
    command: overrides.command || process.execPath,
    args: overrides.args || [FIXTURE],
    buildEnv: ({ port }) => ({ ...process.env, ...overrides.env, PORT: String(port) }),
    logsDir: overrides.logsDir,
    runtimeInfoFile: overrides.runtimeInfoFile,
    onPhase: (phase, info) => phases.push({ phase, info }),
    ...overrides.opts,
  });
  return { sup, phases };
}

// ── unit: port-chooser ──────────────────────────────────────────────────────

test('port-chooser skips a bound port and finds the next free one', async () => {
  const blocker = net.createServer();
  await new Promise(resolve => blocker.listen(0, '127.0.0.1', resolve));
  const busy = blocker.address().port;
  assert.equal(await probePort(busy, '127.0.0.1'), false);
  assert.equal(await probePort(busy, 'localhost'), false);
  assert.equal(await probePort(busy, '0.0.0.0'), false,
    'wildcard probe must also treat a loopback-bound port as busy');
  const free = await findFreePort(busy);
  assert.notEqual(free, busy);
  assert.equal(await probePort(free, '127.0.0.1'), true);
  await new Promise(resolve => blocker.close(resolve));
});

// The rule both the desktop shell and the standalone launcher follow:
// an explicit port is used verbatim, an unspecified one walks from 3000.
test('an explicit port is pinned and a taken one fails instead of walking forward', async () => {
  const blocker = net.createServer();
  await new Promise(resolve => blocker.listen(0, '127.0.0.1', resolve));
  const busy = blocker.address().port;
  try {
    await assert.rejects(
      selectPort({ pinnedPort: busy }),
      error => error instanceof PortUnavailableError
        && error.code === 'EPORTUNAVAILABLE'
        && error.message.includes(`端口 ${busy} 已被占用`),
    );
    const free = await findFreePort(busy);
    assert.equal(await selectPort({ pinnedPort: free }), free,
      'an explicit free port must be used exactly as given');
    assert.notEqual(await selectPort({ startPort: busy }), busy,
      'without a pin the next free port is used');
    await assert.rejects(selectPort({ pinnedPort: 70000 }), /无效的端口/);
  } finally {
    await new Promise(resolve => blocker.close(resolve));
  }
});

// ── unit: health-probe ──────────────────────────────────────────────────────

test('port-chooser rejects malformed port numbers before starting a backend', () => {
  assert.deepEqual(desktopPorts({ PORT: '3921', PORT_PINNED: '1' }, ''), { startPort: 3921, pinnedPort: 3921 });
  assert.deepEqual(desktopPorts({ PORT: '3921' }, ''), { startPort: 3921, pinnedPort: null });
  assert.deepEqual(desktopPorts({ PORT: '3921' }, '3922'), { startPort: 3922, pinnedPort: 3922 });
  for (const invalid of ['3000abc', '0', '3000.1', '0x1111', '65536']) {
    assert.throws(() => desktopPorts({ PORT: invalid }, ''), { code: 'EINVALIDPORT' });
    assert.throws(() => desktopPorts({}, invalid), { code: 'EINVALIDPORT' });
  }
});

function fakeRes(status) {
  return { status, arrayBuffer: async () => new ArrayBuffer(0) };
}

test('health-probe resolves on 200 and retries through refusals', async () => {
  let calls = 0;
  const fetchImpl = async () => {
    calls += 1;
    if (calls < 3) throw Object.assign(new Error('connect ECONNREFUSED'), { code: 'ECONNREFUSED' });
    return fakeRes(calls < 6 ? 503 : 200); // refused, refused, 503s, then ready
  };
  const result = await waitForReadiness({
    origin: 'http://127.0.0.1:1', fetchImpl, intervalMs: 5, timeoutMs: 2000,
  });
  assert.equal(result.status, 200);
  assert.ok(calls >= 6);

  await assert.rejects(
    waitForReadiness({
      origin: 'http://127.0.0.1:1',
      fetchImpl: async () => { throw Object.assign(new Error('nope'), { code: 'ECONNREFUSED' }); },
      intervalMs: 5, timeoutMs: 30,
    }),
    error => error.code === 'READY_TIMEOUT',
  );
});

test('health-probe ignores a different service on the selected port, including migration responses', async () => {
  const responses = [
    fakeRes(200),
    { ...fakeRes(200), headers: new Headers({ 'x-multicc-gateway-pid': '88' }) },
    migrationRes({ state: 'failed', error: { message: 'wrong service' } }),
    { ...fakeRes(200), headers: new Headers({ 'x-multicc-gateway-pid': '77' }) },
  ];
  const result = await waitForReadiness({
    origin: 'http://127.0.0.1:1', expectedPid: 77, intervalMs: 1, timeoutMs: 1500,
    fetchImpl: async (_url, options) => {
      assert.equal(options.redirect, 'error');
      return responses.shift();
    },
  });
  assert.equal(result.status, 200);
  assert.equal(responses.length, 0);
});

function migrationRes(migration) {
  return { status: 503, headers: new Headers({ 'content-type': 'application/json' }),
    json: async () => ({ status: 'not_ready', phase: 'data-migration', migration }), arrayBuffer: async () => new ArrayBuffer(0) };
}

test('health-probe keeps waiting past its timeout while the task data upgrade reports progress', async () => {
  let calls = 0;
  const seen = [];
  const started = Date.now();
  const result = await waitForReadiness({
    origin: 'http://127.0.0.1:1', intervalMs: 5, timeoutMs: 40, onMigration: m => seen.push(m.percent),
    fetchImpl: async () => {
      calls += 1;
      // Well past timeoutMs: a plain 503 would already have timed out.
      return Date.now() - started < 200 ? migrationRes({ state: 'running', step: 'migrate', percent: Math.min(99, calls) }) : fakeRes(200);
    },
  });
  assert.equal(result.status, 200);
  assert.ok(seen.length > 3 && seen.every((p, i) => !i || p >= seen[i - 1]));

  // Still capped: a migration that never ends does not hold the window forever.
  await assert.rejects(waitForReadiness({ origin: 'http://127.0.0.1:1', intervalMs: 5, timeoutMs: 20, migrationTimeoutMs: 80,
    fetchImpl: async () => migrationRes({ state: 'running', step: 'vacuum', percent: 95 }) }), error => error.code === 'READY_TIMEOUT');
  // A failed upgrade is reported at once with its reason, not after the timeout.
  await assert.rejects(waitForReadiness({ origin: 'http://127.0.0.1:1', intervalMs: 5, timeoutMs: 5000,
    fetchImpl: async () => migrationRes({ state: 'failed', step: 'failed', percent: 0, error: { code: 'boom', message: 'boom: disk' } }) }),
  error => error.code === 'DATA_MIGRATION_FAILED' && /boom: disk/.test(error.message));
  // Waiting for disk space is not a failure: the server retries by itself.
  let spaceCalls = 0;
  const resumed = await waitForReadiness({ origin: 'http://127.0.0.1:1', intervalMs: 5, timeoutMs: 5000,
    fetchImpl: async () => (++spaceCalls < 4
      ? migrationRes({ state: 'failed', step: 'failed', percent: 0, error: { code: 'task_store_migration_needs_space', message: 'x', retrying: true } })
      : fakeRes(200)) });
  assert.equal(resumed.status, 200);
});

test('health-probe times out even when a gateway hangs during fetch or body consumption', async () => {
  for (const stallBody of [false, true]) {
    const fetchImpl = async (url, { signal }) => {
      const stalled = () => new Promise((_, reject) => {
        signal.addEventListener('abort', () => reject(signal.reason), { once: true });
      });
      if (!stallBody) return stalled();
      return { status: 200, arrayBuffer: stalled };
    };
    await assert.rejects(waitForReadiness({
      origin: 'http://127.0.0.1:1', intervalMs: 5, timeoutMs: 50, fetchImpl,
    }), { code: 'READY_TIMEOUT' });
  }
});

test('supervisor waits through advancing workspace recovery, stops on replay, and gates readiness on HTTP', async t => {
  // Three progress intervals exceed the supervisor's inactivity budget.
  const healthTimeoutMs = 5000;
  const progressIntervalMs = 2000;
  for (const stall of [false, true]) {
    const dir = tmpdir('workspace-boot-');
    const script = `
      let current = 0;
      function beginRecovery() {
        current = 1;
        const marker = '[multicc-workspace-startup] ';
        const row = (phase, completed, total = 4) => marker + JSON.stringify({phase, completed, total}) + '\\n';
        const emit = line => process.stdout.write(line);
        emit('x'.repeat(540) + row('worktrees', 4));
        emit(row('invalid', 1) + row('worktrees', 5));
        const first = row('reconcile', 1);
        emit(first.slice(0, 10));
        setTimeout(() => emit(first.slice(10) + row('history', 0) + row('reconcile', 1) + row('reconcile', 2, 5)), 20);
        setInterval(() => {
          if (!${stall} && current < 4) current++;
          emit(row('reconcile', current) + row('history', 3));
        }, ${progressIntervalMs});
      }
      const server = require('node:http').createServer((req, res) => {
        if (req.url === '/api/desktop-shutdown') { res.end(); setTimeout(() => process.exit(), 20); return; }
        if (req.url !== '/readyz') { res.writeHead(404).end(); return; }
        if (current === 0) beginRecovery();
        res.writeHead(current === 4 ? 200 : 503, { 'x-multicc-gateway-pid': String(process.pid) }).end();
      });
      server.listen(0, '127.0.0.1', () => process.send(server.address().port));
    `;
    // Boot the real fixture before starting the inactivity timer. Its first
    // HTTP probe starts recovery, after the supervisor has attached to stdout.
    const child = spawn(process.execPath, ['-e', script], {
      detached: process.platform !== 'win32', stdio: ['pipe', 'pipe', 'pipe', 'ipc'],
    });
    t.after(async () => {
      if (child.pid && child.exitCode === null && child.signalCode === null) {
        const closed = once(child, 'close');
        child.kill('SIGKILL');
        await closed;
      }
    });
    const boot = new AbortController();
    child.once('exit', (code, signal) => boot.abort(new Error('fixture exited: ' + (signal || code))));
    const [port] = await once(child, 'message', {
      signal: AbortSignal.any([boot.signal, AbortSignal.timeout(60_000)]),
    });
    assert.ok(Number.isInteger(port) && port > 0);
    const { sup, phases } = makeSupervisor({
      spawn(command, args, options) {
        if (command !== process.execPath) return spawn(command, args, options);
        assert.equal(options.env.MULTICC_WORKSPACE_STARTUP_PROGRESS, '1');
        assert.equal(options.env.PORT, String(port));
        return child;
      },
      args: ['-e', script], logsDir: dir, opts: { healthTimeoutMs, restartBackoffMs: 30_000 },
    });
    try {
      await sup.start({ port });
      const final = stall ? 'failed' : 'ready';
      await waitFor(() => phases.some(p => p.phase === final || p.phase === 'failed'), { timeoutMs: 20_000, what: final });
      assert.ok(phases.some(p => p.phase === final), JSON.stringify(phases));
      const recovery = phases.filter(p => p.phase === 'workspace-recovery').map(p => p.info.recovery);
      assert.deepEqual(recovery, (stall ? [1] : [1, 2, 3, 4]).map(completed => ({ phase: 'reconcile', completed, total: 4 })));
      if (stall) {
        assert.equal(sup.getState().failure.reason, 'not-ready');
        assert.ok(!phases.some(p => p.phase === 'ready'));
      }
    } finally {
      await sup.stop();
    }
  }
});

// ── unit: desktop-env ───────────────────────────────────────────────────────

test('desktop-env resolves packaged and dev layouts', () => {
  const packaged = desktopEnv.resolveDesktopEnv({
    isPackaged: true,
    resourcesPath: '/Applications/Resources',
    userData: '/Users/u/Library/Application Support/MultiCC',
  });
  assert.equal(packaged.serverDir, '/Applications/Resources/app-server');
  assert.equal(packaged.dataRoot, '/Users/u/Library/Application Support/MultiCC/data');
  assert.equal(packaged.memoryRoot, path.join(packaged.dataRoot, 'memories'));
  assert.equal(packaged.envFile, '/Users/u/Library/Application Support/MultiCC/multicc.env');
  assert.equal(packaged.logsDir, '/Users/u/Library/Application Support/MultiCC/logs');
  assert.equal(packaged.runtimeNode, undefined);
  assert.equal(packaged.launcherDir, undefined);

  const dev = desktopEnv.resolveDesktopEnv({ isPackaged: false, userData: '/ignored', repoRoot: '/repo' });
  assert.equal(dev.serverDir, '/repo');
  assert.equal(dev.dataRoot, '/repo/.desktop-dev-data');
  assert.equal(dev.envFile, '/repo/.desktop-dev-data/multicc.env');
  assert.equal(dev.runtimeNode, undefined);
  assert.equal(dev.launcherDir, undefined);
});

test('buildChildEnv: dotenv fills gaps, desktop knobs always win, pure-Rust env stays clean', () => {
  const layout = desktopEnv.resolveDesktopEnv({ isPackaged: true, resourcesPath: '/r', userData: '/u' });
  const env = desktopEnv.buildChildEnv({
    port: 3457,
    desktopEnv: layout,
    baseEnv: { PATH: '/bin', ELECTRON_RUN_AS_NODE: '1', HOST: '0.0.0.0', SOME_KEY: 'from-env' },
    dotenv: { SOME_KEY: 'from-dotenv', EMPTY_KEY: 'filled', ACCESS_TOKEN: 'abc' },
  });
  assert.equal(env.PORT, '3457');
  // HOST is not forced to loopback: the gateway applies the same network_policy
  // rules as source mode using process env and MULTICC_ENV_FILE.
  assert.equal(env.HOST, '0.0.0.0');
  assert.equal(env.MULTICC_DATA_DIR, layout.dataRoot);
  assert.equal(env.MULTICC_MEMORY_ROOT, layout.memoryRoot);
  assert.equal(env.MULTICC_ENV_FILE, layout.envFile);
  assert.equal(env.MULTICC_DESKTOP, '1');
  assert.equal(env.MULTICC_DESKTOP_SHELL, undefined, 'standalone-style children carry no shell marker');
  const stale = { MULTICC_RUST_ADDON: '/old/kernel.node', MULTICC_RUST_PREBUILT_DIR: '/old/prebuilt' };
  const packaged = desktopEnv.buildChildEnv({ port: 3457, desktopEnv: layout, baseEnv: stale });
  const kernels = path.join(layout.serverDir, 'native', 'prebuilt');
  assert.equal(packaged.MULTICC_RUST_PREBUILT_DIR, kernels);
  assert.equal(packaged.MULTICC_RUST_ADDON, undefined);
  const launch = desktopEnv.gatewayLaunch({ serverDir: layout.serverDir, packaged: true,
    env: { ...stale, MULTICC_GATEWAY_BIN: '/old/multicc-gateway' }, platform: 'darwin', arch: 'arm64', exists: () => true });
  assert.equal(launch.command, path.join(kernels, 'darwin-arm64', 'multicc-gateway'));
  const shellEnv = desktopEnv.buildChildEnv({
    port: 3457, desktopEnv: layout, baseEnv: { ...stale, MULTICC_DESKTOP_SHELL: 'stale' }, desktopShell: true,
  });
  assert.equal(shellEnv.MULTICC_DESKTOP_SHELL, '1');
  assert.equal(shellEnv.MULTICC_RESTART_EXACT_PORT, '1');
  assert.equal(shellEnv.MULTICC_RUST_PREBUILT_DIR, kernels);
  assert.equal(shellEnv.MULTICC_RUST_ADDON, undefined);
  // Launchers up to 2.10.0 marked their background child with an env var that
  // then leaked into the server and the web UI's update run, whose final
  // `multicc start` refused to detach and never returned.
  const leaked = desktopEnv.buildChildEnv({
    port: 3457, desktopEnv: layout, baseEnv: { MULTICC_STANDALONE_DETACHED: '1' }, dotenv: {},
  });
  assert.equal(leaked.MULTICC_STANDALONE_DETACHED, undefined, 'the launcher background marker never reaches the server');
  assert.equal(env.ELECTRON_RUN_AS_NODE, undefined);
  assert.equal(env.PATH, '/bin');
  // existing env wins over .env; empty slots get filled
  assert.equal(env.SOME_KEY, 'from-env');
  assert.equal(env.EMPTY_KEY, 'filled');
  assert.equal(env.ACCESS_TOKEN, 'abc');

  const dev = desktopEnv.resolveDesktopEnv({ isPackaged: false, userData: '/u', repoRoot: '/repo' });
  const devEnv = desktopEnv.buildChildEnv({ port: 1, desktopEnv: dev, desktopShell: true,
    baseEnv: { PATH: '/bin', ELECTRON_RUN_AS_NODE: '1' } });
  assert.equal(devEnv.ELECTRON_RUN_AS_NODE, undefined);
  assert.equal(devEnv.HOST, undefined, 'absent HOST stays unset so gateway resolves policy from multicc.env');
  assert.equal(devEnv.PATH, '/bin');

  assert.deepEqual(desktopEnv.resolveListenerHosts({}), { bindHost: '127.0.0.1', connectHost: '127.0.0.1' });
  assert.deepEqual(
    desktopEnv.resolveListenerHosts({ dotenv: { ACCESS_TOKEN: 'secret123' } }),
    { bindHost: '0.0.0.0', connectHost: '127.0.0.1' },
  );
  assert.deepEqual(
    desktopEnv.resolveListenerHosts({ dotenv: { ACCESS_TOKEN: 'secret123', MULTICC_ALLOW_REMOTE: '0' } }),
    { bindHost: '127.0.0.1', connectHost: '127.0.0.1' },
  );
  assert.deepEqual(
    desktopEnv.resolveListenerHosts({ dotenv: { HOST: '192.168.3.127', MULTICC_ALLOW_REMOTE: '1', ACCESS_TOKEN: 'secret123' } }),
    { bindHost: '192.168.3.127', connectHost: '192.168.3.127' },
  );
  assert.deepEqual(
    desktopEnv.resolveListenerHosts({ baseEnv: { HOST: '::', MULTICC_ALLOW_REMOTE: '1' } }),
    { bindHost: '::', connectHost: '[::1]' },
  );

  // Windows spells it Path, and a second PATH key would be a coin flip.
  const winEnv = desktopEnv.prependPathEntry({ Path: 'C:\\bin' }, 'C:\\runtime');
  assert.deepEqual(winEnv, { Path: ['C:\\runtime', 'C:\\bin'].join(path.delimiter) },
    'the existing spelling of PATH must be the one that gets written');
  assert.deepEqual(desktopEnv.prependPathEntry({ PATH: '/rt:/bin' }, '/rt'), { PATH: '/rt:/bin' },
    'an already-leading entry must not be duplicated');

  assert.deepEqual(desktopEnv.parseEnvFile('# c\nA=1\n\n  B = spaced \n'), { A: '1', B: 'spaced' });
});

test('the desktop launches the Rust backend from its build directory', () => {
  const serverDir = path.join(path.sep, 'srv', 'app-server');
  const prebuilt = path.join(serverDir, 'native', 'prebuilt', 'darwin-arm64', 'multicc-gateway');
  assert.equal(desktopEnv.gatewayBinary({ serverDir, env: {}, platform: 'darwin', arch: 'arm64' }), prebuilt);
  assert.equal(desktopEnv.gatewayBinary({ serverDir, env: {}, platform: 'win32', arch: 'x64' }),
    path.join(serverDir, 'native', 'prebuilt', 'win32-x64', 'multicc-gateway.exe'));
  assert.equal(desktopEnv.gatewayBinary({ serverDir, env: { MULTICC_RUST_PREBUILT_DIR: '/ci/prebuilt' },
    platform: 'linux', arch: 'x64' }), path.join('/ci/prebuilt', 'linux-x64', 'multicc-gateway'));
  assert.equal(desktopEnv.gatewayBinary({ serverDir, env: { MULTICC_GATEWAY_BIN: '/ci/rust/multicc-gateway' } }),
    path.resolve('/ci/rust/multicc-gateway'));

  const launch = desktopEnv.gatewayLaunch({ serverDir, env: {},
    platform: 'darwin', arch: 'arm64', exists: () => true });
  assert.deepEqual(launch, { command: prebuilt,
    args: ['serve', '--cwd', serverDir, '--stdin-lifeline'] });
  assert.throws(() => desktopEnv.gatewayLaunch({ serverDir, env: {},
    platform: 'darwin', arch: 'arm64', exists: () => false }),
  error => error.code === 'GATEWAY_MISSING' && error.message.includes(prebuilt));
});

// ── integration: backend-supervisor + fixture ───────────────────────────────

const FIXTURE_STARTUP_MS = 60_000;

async function waitForFixtureStartup(sup, phases, expected) {
  const outcome = () => phases.find(({ phase }) => phase === 'ready' || phase === 'failed');
  try {
    await waitFor(outcome, { timeoutMs: FIXTURE_STARTUP_MS + 5_000, what: 'fixture startup' });
  } catch (error) {
    throw new Error(error.message + '\n' + sup.getLogTail(), { cause: error });
  }
  assert.equal(outcome().phase, expected, sup.getLogTail());
}

test('supervisor: ready gate, graceful stop, whole tree cleaned up', async t => {
  const dir = tmpdir('desktop-sup-');
  const runtimeInfoFile = path.join(dir, 'desktop-runtime.json');
  const pidfile = path.join(dir, 'child.pid');
  const port = await reservePort();
  const { sup, phases } = makeSupervisor({
    env: { READY_DELAY_MS: '200', SPAWN_CHILD_PIDFILE: pidfile },
    logsDir: dir,
    runtimeInfoFile,
    opts: { healthTimeoutMs: FIXTURE_STARTUP_MS },
  });
  t.after(() => sup.stop());
  await sup.start({ port });
  await waitForFixtureStartup(sup, phases, 'ready');
  assert.equal(sup.getState().state, 'ready');
  assert.equal(sup.getState().origin, `http://127.0.0.1:${port}`);
  const live = JSON.parse(fs.readFileSync(runtimeInfoFile, 'utf8'));
  assert.ok(live.pid > 0);
  assert.equal(live.port, port);
  assert.equal((await httpGet(`${sup.getState().origin}/readyz`)).status, 200);

  const grandchildPid = Number(fs.readFileSync(pidfile, 'utf8'));
  assert.ok(pidAlive(grandchildPid), 'fixture grandchild should be alive');

  await sup.stop();
  assert.equal(sup.getState().state, 'stopped');
  await waitFor(() => !pidAlive(grandchildPid), { what: 'grandchild reaped' });
  assert.equal(fs.existsSync(runtimeInfoFile), false, 'runtime info cleared on clean stop');
  // logs landed on disk
  const logs = fs.readdirSync(dir).filter(f => f.startsWith('server-') && f.endsWith('.log'));
  assert.ok(logs.length >= 1, 'supervisor wrote a run log');
});

test('supervisor: classifies EADDRINUSE as port-in-use', async t => {
  const dir = tmpdir('desktop-port-');
  const port = await reservePort();
  const { sup, phases } = makeSupervisor({
    env: { PRINT_ADDRINUSE: '1' },
    logsDir: dir,
    runtimeInfoFile: path.join(dir, 'desktop-runtime.json'),
    opts: { healthTimeoutMs: FIXTURE_STARTUP_MS },
  });
  t.after(() => sup.stop());
  await sup.start({ port });
  await waitForFixtureStartup(sup, phases, 'failed');
  assert.equal(sup.getState().failure.reason, 'port-in-use', sup.getLogTail());
});

test('standalone supervisor adopts a verified requested restart port', async () => {
  const dir = tmpdir('desktop-restart-port-');
  const port = await reservePort();
  let target = await reservePort();
  while (target === port) target = await reservePort();
  const marker = path.join(dir, 'once');
  const { sup, phases } = makeSupervisor({
    env: { EXIT_AFTER_READY_MS: '1500', EXIT_CODE: '0', EXIT_ONCE_MARKER: marker },
    logsDir: dir,
    runtimeInfoFile: path.join(dir, 'desktop-runtime.json'),
    opts: { healthTimeoutMs: 10000, restartBackoffMs: 60, readRestartPort: () => desktopEnv.readRestartPort(dir) },
  });
  try {
    await sup.start({ port });
    await waitFor(() => phases.some(p => p.phase === 'ready'), { what: 'first ready' });
    fs.writeFileSync(path.join(dir, '.restart-generation'), 'fixture-generation');
    fs.writeFileSync(path.join(dir, '.restart-port'), `other:${target}`);
    assert.equal(desktopEnv.readRestartPort(dir), null, 'a stale port marker cannot redirect a restart');
    fs.writeFileSync(path.join(dir, '.restart-port'), `fixture-generation:${target}`);
    await waitFor(() => sup.getState().state === 'ready' && sup.getState().port === target, { timeoutMs: 12000, what: 'ready on requested port' });
    assert.equal(phases.find(p => p.phase === 'respawning').info.requested, true);
    assert.equal((await httpGet(`http://127.0.0.1:${target}/readyz`)).status, 200);
  } finally { await sup.stop(); fs.rmSync(dir, { recursive: true, force: true }); }
});

test('supervisor: crash-loop guard stops respawning', async () => {
  const dir = tmpdir('desktop-crash-');
  const port = await reservePort();
  const { sup, phases } = makeSupervisor({
    env: { EXIT_AFTER_READY_MS: '1', EXIT_CODE: '1' },
    logsDir: dir,
    runtimeInfoFile: path.join(dir, 'desktop-runtime.json'),
    opts: {
      healthTimeoutMs: 5_000,
      crashLoopThreshold: 3,
      crashLoopWindowMs: 60_000,
      restartBackoffMs: 60,
      maxRestartBackoffMs: 200,
    },
  });
  await sup.start({ port });
  await waitFor(() => phases.some(p => p.phase === 'failed'), { timeoutMs: 20_000, what: 'crash-loop failure' });
  assert.equal(sup.getState().failure.reason, 'crash-loop');
  const spawns = phases.filter(p => p.phase === 'starting').length;
  assert.equal(spawns, 3, 'exactly threshold-many attempts, no infinite loop');
  await sup.stop();
});

test('supervisor: respawns once after an abnormal exit and recovers', async () => {
  const dir = tmpdir('desktop-respawn-');
  const port = await reservePort();
  const { sup, phases } = makeSupervisor({
    env: { READY_DELAY_MS: '100', EXIT_AFTER_READY_MS: '400', EXIT_CODE: '1' },
    logsDir: dir,
    runtimeInfoFile: path.join(dir, 'desktop-runtime.json'),
    opts: {
      healthTimeoutMs: 10_000,
      crashLoopThreshold: 10,
      restartBackoffMs: 150,
      maxRestartBackoffMs: 300,
    },
  });
  await sup.start({ port });
  await waitFor(() => phases.filter(p => p.phase === 'ready').length >= 1, { what: 'first ready' });
  // first instance self-exits → supervisor respawns → ready again
  await waitFor(() => phases.filter(p => p.phase === 'ready').length >= 2, { timeoutMs: 20_000, what: 'ready after respawn' });
  assert.ok(phases.some(p => p.phase === 'respawning'));
  await sup.stop();
  assert.equal(sup.getState().state, 'stopped');
});

// The respawn above passes even when the restart timer is unref'd, because
// node:test's own handles keep this process's loop alive. MultiCC.app has no
// such luck: it runs the standalone launcher in the foreground, where the
// server child is the only live handle and `await new Promise(() => {})` holds
// nothing. An unref'd restart timer therefore ended the *process* — and with
// it the app — during the backoff window, so an exited server never came back
// (every /api/restart, every crash). Only a child process with an empty loop
// can see that, which is what the fixture is for.
test('supervisor: still respawns when the process holds nothing else', { timeout: 90_000 }, async () => {
  const dir = tmpdir('desktop-foreground-respawn-');
  const port = await reservePort();
  const run = spawnSync(process.execPath, [FOREGROUND_SUPERVISOR], {
    encoding: 'utf8',
    timeout: 60_000,
    env: {
      ...process.env,
      PORT: String(port),
      LOGS_DIR: dir,
      RUNTIME_INFO_FILE: path.join(dir, 'desktop-runtime.json'),
      READY_DELAY_MS: '50',
      // The server must die well after its own readiness probe, not right
      // after it: for a few seconds the probe's pooling socket and its
      // keep-alive timer are still ref'd, and that accident is enough to carry
      // an unref'd restart timer across a short backoff — the same masking that
      // let this ship. A real server runs for hours before it exits.
      EXIT_AFTER_READY_MS: '6000',
      EXIT_CODE: '1',
      READY_TARGET: '2',
      BACKOFF_MS: '200',
    },
  });
  const output = `${run.stdout || ''}${run.stderr || ''}`;
  assert.equal(run.status, 0, `foreground supervisor exited ${run.status} signal ${run.signal}:\n${output}`);
  assert.match(output, /RESPAWNED 2/, output);
  assert.equal((output.match(/^phase ready /gm) || []).length, 2, output);
});

test('supervisor: never-ready child is killed, failure reported with tail', async () => {
  const dir = tmpdir('desktop-notready-');
  const runtimeInfoFile = path.join(dir, 'desktop-runtime.json');
  const port = await reservePort();
  const { sup, phases } = makeSupervisor({
    env: { READY_DELAY_MS: String(10 * 60_000) }, // stays 503 essentially forever
    logsDir: dir,
    runtimeInfoFile,
    opts: { healthTimeoutMs: 1_200 },
  });
  await sup.start({ port });
  await waitFor(() => phases.some(p => p.phase === 'failed'), { timeoutMs: 15_000, what: 'not-ready failure' });
  assert.equal(sup.getState().failure.reason, 'not-ready');
  const st = sup.getState();
  // No zombie: the stuck child was torn down with the whole tree.
  await waitFor(() => !pidAlive(st.childPid), { what: 'stuck child killed' });
  await sup.waitForExit(2000);
  assert.equal(sup.getState().state, 'failed');
  assert.equal(phases.some(p => p.phase === 'respawning'), false);
  await sup.stop();
});

test('supervisor: async spawn failure has no probe or drain and logging failures stay recoverable', async t => {
  const dir = tmpdir('desktop-denied-');
  // Opening a directory as the log file fails asynchronously even as root.
  fs.mkdirSync(path.join(dir, 'server-1970-01-01T00-00-00-000Z.log'));
  const warnings = [];
  const requests = [];
  const { sup, phases } = makeSupervisor({
    command: path.join(dir, 'missing.exe'), logsDir: dir,
    opts: {
      now: () => 0, healthTimeoutMs: 100,
      logger: { error() {}, warn: text => warnings.push(text) },
      fetchImpl: async url => { requests.push(url); return fakeRes(200); },
    },
  });
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  await sup.start({ port: 39111 });
  await waitFor(() => warnings.length && sup.getState().state === 'failed');
  assert.match(warnings[0], /server log unavailable/);
  assert.equal(sup.getState().failure.reason, 'spawn-error');
  assert.equal(phases.filter(p => p.phase === 'failed').length, 1);
  await sup.stop();
  assert.deepEqual(requests, []);
});

test('supervisor: quitting during startup closes stdin without posting to an unverified port', async () => {
  const dir = tmpdir('desktop-quit-');
  const requests = [];
  const { sup } = makeSupervisor({
    args: ['-e', 'process.stdin.resume()'], logsDir: dir,
    opts: { drainGraceMs: 2000, fetchImpl: async url => { requests.push(url); return fakeRes(200); } },
  });
  await sup.start({ port: 39112 });
  await sup.stop();
  assert.equal(sup.getState().state, 'stopped');
  assert.deepEqual(requests, ['http://127.0.0.1:39112/readyz']);
});

test('supervisor: stop() after an already-exited never-ready child returns promptly', async () => {
  const dir = tmpdir('desktop-notready-stop-');
  const port = await reservePort();
  let captured = null;
  let exitedResolve;
  const exited = new Promise(resolve => { exitedResolve = resolve; });
  const { sup, phases } = makeSupervisor({
    env: { READY_DELAY_MS: String(10 * 60_000) }, // stays 503 essentially forever
    logsDir: dir,
    runtimeInfoFile: path.join(dir, 'desktop-runtime.json'),
    spawn: (cmd, args, opts) => {
      const child = spawn(cmd, args, opts);
      if (cmd === process.execPath) {
        captured = child;
        child.once('exit', () => exitedResolve());
      }
      return child;
    },
    opts: { healthTimeoutMs: 1_200, drainGraceMs: 20_000, restartBackoffMs: 60_000 },
  });
  await sup.start({ port });
  await waitFor(() => phases.some(p => p.phase === 'failed'), { timeoutMs: 15_000, what: 'not-ready failure' });
  assert.equal(sup.getState().failure.reason, 'not-ready');

  // Order matters: let the child's exit event land BEFORE stop() runs, which is
  // what ubuntu-latest does naturally and macOS usually does not. A signal
  // death leaves exitCode null forever and killed false (the tree is killed
  // with process.kill(-pid), not child.kill()), so a liveness check built on
  // those two fields mistakes the corpse for a live child and parks on the
  // drain grace timer — unref'd, so the loop drained with stop() still pending
  // and node:test cancelled the rest of this file.
  await Promise.race([exited, waitFor(() => captured && (captured.signalCode !== null || captured.exitCode !== null),
    { timeoutMs: 10_000, what: 'child exit' })]);
  if (process.platform === 'win32') {
    assert.notEqual(captured.exitCode, null, 'taskkill terminates the child with an exit code');
  } else {
    assert.equal(captured.signalCode, 'SIGKILL', 'tree kill is a signal death');
    assert.equal(captured.exitCode, null, 'signal death leaves exitCode null');
  }

  const startedAt = Date.now();
  await sup.stop();
  const elapsed = Date.now() - startedAt;
  assert.ok(elapsed < 5_000, `stop() must not park on the drain grace timer (took ${elapsed}ms)`);
  assert.equal(sup.getState().state, 'stopped');
});

// ── integration: orphan reclaim ─────────────────────────────────────────────

// ── integration: backend-supervisor + the Rust backend ──────────────────────

function gatewayTestEnv(dir) {
  return {
    HOME: dir,
    USERPROFILE: dir,
    HOST: '127.0.0.1',
    MULTICC_DESKTOP: '1',
    MULTICC_DESKTOP_SHELL: '1',
    MULTICC_RESTART_EXACT_PORT: '1',
    MULTICC_DATA_DIR: path.join(dir, 'data'),
    MULTICC_MEMORY_ROOT: path.join(dir, 'data', 'memories'),
    MULTICC_ENV_FILE: path.join(dir, 'multicc.env'),
    ASR_LOCAL: 'off',
  };
}

test('Rust backend: readiness, crash recovery and stop', { timeout: 150_000 }, async () => {
  const dir = tmpdir('desktop-gw-');
  const runtimeInfoFile = path.join(dir, 'desktop-runtime.json');
  const port = await reservePort();
  const { sup, phases } = makeSupervisor({
    ...desktopEnv.gatewayLaunch({ serverDir: ROOT }),
    env: gatewayTestEnv(dir),
    logsDir: dir,
    runtimeInfoFile,
    opts: { healthTimeoutMs: FIXTURE_STARTUP_MS, restartBackoffMs: 100 },
  });
  await sup.start({ port });
  try {
    await waitForFixtureStartup(sup, phases, 'ready');
    const gatewayPid = JSON.parse(fs.readFileSync(runtimeInfoFile, 'utf8')).pid;
    assert.equal(gatewayPid, sup.getState().childPid);
    process.kill(gatewayPid, 'SIGKILL');
    await waitFor(() => phases.filter(p => p.phase === 'ready').length === 2, {
      what: 'Rust backend ready after respawn', timeoutMs: FIXTURE_STARTUP_MS + 5_000,
    });
    const respawn = phases.find(p => p.phase === 'respawning');
    assert.equal(respawn.info.requested, false);
    const newPid = sup.getState().childPid;
    assert.notEqual(newPid, gatewayPid);
    assert.equal((await httpGet(`http://127.0.0.1:${port}/readyz`)).status, 200);
    await sup.stop();
    assert.equal(sup.getState().state, 'stopped');
    assert.equal(pidAlive(newPid), false);
    await assert.rejects(httpGet(`http://127.0.0.1:${port}/readyz`));
  } finally {
    await sup.stop();
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('Rust backend exits when its supervisor disappears', { timeout: 90_000 }, async () => {
  const dir = tmpdir('desktop-gw-lifeline-');
  const runtimeInfoFile = path.join(dir, 'desktop-runtime.json');
  const port = await reservePort();
  const host = spawn(process.execPath, [FOREGROUND_SUPERVISOR], {
    env: { ...process.env, ...gatewayTestEnv(dir), GATEWAY: '1', PORT: String(port), READY_TARGET: '99',
      LOGS_DIR: dir, RUNTIME_INFO_FILE: runtimeInfoFile },
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  let out = '';
  host.stdout.on('data', chunk => { out += chunk; });
  host.stderr.on('data', chunk => { out += chunk; });
  try {
    await waitFor(() => /phase ready/.test(out), { what: 'Rust backend ready', timeoutMs: FIXTURE_STARTUP_MS })
      .catch(error => { throw new Error(error.message + '\n' + out, { cause: error }); });
    const gatewayPid = JSON.parse(fs.readFileSync(runtimeInfoFile, 'utf8')).pid;
    host.kill('SIGKILL');
    await waitFor(() => !pidAlive(gatewayPid), { what: 'Rust backend exited after its parent died', timeoutMs: 15_000 });
    await assert.rejects(httpGet(`http://127.0.0.1:${port}/readyz`), 'the port is released');
  } finally {
    try { host.kill('SIGKILL'); } catch (_) {}
  }
});

test('orphan-reclaim: stale or changed PID and remote URLs cannot trigger an unrelated shutdown or tree kill', async t => {
  const dir = tmpdir('desktop-stale-');
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const infoFile = path.join(dir, 'runtime.json');
  const pid = process.ppid;
  for (const [origin, firstMatches, expected] of [
    ['http://example.org:5000', false, []],
    ['http://127.0.0.1:5000', false, ['GET']],
    ['http://[::1]:5000', true, ['GET', 'POST', 'GET']],
  ]) {
    fs.writeFileSync(infoFile, JSON.stringify({ pid, port: 5000, origin }));
    const actions = [];
    const result = await reclaimOrphan({
      infoFile, drainMs: 0, killWaitMs: 0,
      killTree: () => actions.push('KILL'),
      fetchImpl: async (url, options) => {
        actions.push(options.method || 'GET');
        assert.equal(options.redirect, 'error');
        const claimed = firstMatches && actions.length === 1 ? pid : pid + 1;
        return new Response('', { headers: { 'x-multicc-gateway-pid': String(claimed) } });
      },
    });
    assert.equal(result.reason, firstMatches ? 'unkillable' : 'stale');
    assert.deepEqual(actions, expected);
  }
});

test('orphan-reclaim: drains a live orphan and removes stale files', async () => {
  const dir = tmpdir('desktop-orphan-');
  // stale entries (dead pid / no pid) are cleaned without side effects
  const stale = path.join(dir, 'stale.json');
  fs.writeFileSync(stale, JSON.stringify({ pid: 999_999_999, port: 1, origin: 'http://127.0.0.1:1' }));
  const staleResult = await reclaimOrphan({ infoFile: stale, spawn });
  assert.equal(staleResult.reclaimed, false);
  assert.equal(staleResult.reason, 'stale');
  assert.equal(fs.existsSync(stale), false);

  // live orphan: a fixture server from a "crashed" previous app
  const port = await reservePort();
  const orphan = spawn(process.execPath, [FIXTURE], {
    env: { ...process.env, PORT: String(port), READY_DELAY_MS: '1' },
    stdio: 'ignore', detached: true,
  });
  orphan.unref();
  const origin = `http://127.0.0.1:${port}`;
  await waitFor(() => httpGet(`${origin}/readyz`).then(r => r.status === 200).catch(() => false),
    { what: 'orphan ready' });
  const infoFile = path.join(dir, 'runtime.json');
  fs.writeFileSync(infoFile, JSON.stringify({ pid: orphan.pid, port, origin }));

  const result = await reclaimOrphan({ infoFile, spawn });
  assert.equal(result.reclaimed, true);
  assert.equal(result.method, 'http-drain');
  await waitFor(() => !pidAlive(orphan.pid), { what: 'orphan exited' });
  assert.equal(fs.existsSync(infoFile), false);
});

// ── unit: release-artifacts ─────────────────────────────────────────────────

test('release-artifacts: name validation, digest-only sidecars, manifest', () => {
  const dir = tmpdir('desktop-rel-');
  const good = path.join(dir, 'multicc-desktop-1.6.8-macos-arm64.dmg');
  fs.writeFileSync(good, 'dmg-bytes');
  const deb = path.join(dir, 'multicc-desktop-1.6.8-linux-x64.deb');
  fs.writeFileSync(deb, 'deb-bytes');

  assert.equal(releaseArtifacts.validateArtifactName('multicc-desktop-1.6.8-macos-arm64.dmg', { platform: 'macos', version: '1.6.8' }).ok, true);
  assert.equal(releaseArtifacts.validateArtifactName('MultiCC-1.6.8.dmg').ok, false);
  assert.equal(releaseArtifacts.validateArtifactName('multicc-desktop-1.6.8-macos-arm64.exe').ok, false, 'wrong ext for platform');
  assert.equal(releaseArtifacts.validateArtifactName('multicc-desktop-1.6.9-linux-x64.deb', { version: '1.6.8' }).ok, false, 'version mismatch');

  const entries = releaseArtifacts.prepareReleaseAssets({ files: [good, deb], version: '1.6.8' });
  assert.equal(entries.length, 2);
  // digest-only sidecar — byte-identical convention to public/multicc.apk.sha256
  for (const e of entries) {
    const sidecar = fs.readFileSync(`${e.filePath}.sha256`, 'utf8');
    assert.equal(sidecar.trim(), e.digest);
    assert.match(sidecar, /^[0-9a-f]{64}\n$/);
  }
  const manifest = fs.readFileSync(path.join(dir, 'SHA256SUMS.txt'), 'utf8');
  assert.match(manifest, /^[0-9a-f]{64}  multicc-desktop-1\.6\.8-(linux-x64\.deb|macos-arm64\.dmg)\n[0-9a-f]{64}  multicc-desktop-1\.6\.8-(linux-x64\.deb|macos-arm64\.dmg)\n$/);

  // invalid names abort the whole asset set
  const bad = path.join(dir, 'MultiCC-Setup.exe');
  fs.writeFileSync(bad, 'x');
  assert.throws(() => releaseArtifacts.prepareReleaseAssets({ files: [bad], version: '1.6.8' }));
});

// ── staging script ──────────────────────────────────────────────────────────

function writeBundleFile(resources, rel, content = '') {
  const file = path.join(resources, rel);
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, content);
}

function nativeResourceFixture(resources) {
  writeBundleFile(resources, 'app-server/multicc-release.json', '{"version":"1.0.0"}');
  for (const page of ['air.html', 'chat.html']) writeBundleFile(resources, `app-server/public/${page}`);
  const header = Buffer.alloc(32);
  header.set([0x7f, 0x45, 0x4c, 0x46, 2, 1]);
  header.writeUInt16LE(0x3e, 18);
  for (const rel of [
    'multicc-standalone',
    'app-server/bin/multicc-gateway',
    'app-server/native/prebuilt/linux-x64/multicc-gateway',
    'app-server/native/prebuilt/linux-x64/multicc-writer',
    'app-server/native/prebuilt/linux-x64/multicc-cdpd',
    'app-server/native/prebuilt/linux-x64/multicc-remote',
    'app-server/native/prebuilt/linux-x64/restart-supervisor',
  ]) {
    writeBundleFile(resources, rel, header);
    fs.chmodSync(path.join(resources, rel), 0o755);
  }
  writeBundleFile(resources, 'bundle-manifest.json', JSON.stringify({
    platform: 'linux', arch: 'x64', backend: 'rust', nodeRuntime: 'none',
  }));
}

test('standalone-native-resources stages a pure-Rust server tree without APK or Node runtime', t => {
  const out = tmpdir('desktop-stage-native-');
  t.after(() => fs.rmSync(out, { recursive: true, force: true }));
  const prebuiltRoot = path.join(out, 'prebuilt');
  const fixture = path.join(out, 'fixture');
  nativeResourceFixture(fixture);
  const targetDir = path.join(prebuiltRoot, 'linux-x64');
  fs.cpSync(path.join(fixture, 'app-server/native/prebuilt/linux-x64'), targetDir, { recursive: true });
  fs.copyFileSync(path.join(fixture, 'multicc-standalone'), path.join(targetDir, 'multicc-standalone'));
  const resources = path.join(out, 'resources');
  const staged = path.join(resources, 'app-server');
  const prevPrebuilt = process.env.MULTICC_RUST_PREBUILT_DIR;
  process.env.MULTICC_RUST_PREBUILT_DIR = prebuiltRoot;
  try {
    nativeResources({ repoRoot: ROOT, resourcesDir: resources, out: staged, platform: 'linux', arch: 'x64', logger: { log() {} } });
  } finally {
    if (prevPrebuilt === undefined) delete process.env.MULTICC_RUST_PREBUILT_DIR;
    else process.env.MULTICC_RUST_PREBUILT_DIR = prevPrebuilt;
  }
  for (const must of [
    'public/air.html', 'public/chat.html', 'multicc-release.json',
    'scripts/setup-local-asr.sh', 'install-git.sh',
    'bin/multicc-gateway', 'native/prebuilt/linux-x64/multicc-gateway',
    'native/prebuilt/linux-x64/multicc-writer', 'native/prebuilt/linux-x64/restart-supervisor',
    'native/prebuilt/linux-x64/multicc-cdpd', 'native/prebuilt/linux-x64/multicc-remote',
  ]) {
    assert.ok(fs.existsSync(path.join(staged, must)), `staged tree missing ${must}`);
  }
  for (const forbidden of ['server.js', 'package.json', 'node_modules', 'public/multicc.apk']) {
    assert.equal(fs.existsSync(path.join(staged, forbidden)), false, `pure-Rust tree must not ship ${forbidden}`);
  }
  const relMeta = JSON.parse(fs.readFileSync(path.join(staged, 'multicc-release.json'), 'utf8'));
  assert.equal(relMeta.version, require(path.join(ROOT, 'package.json')).version);
});

test('packaged pure-Rust gate rejects missing binaries, wrong-target headers, and Node artifacts', t => {
  const resources = tmpdir('desktop-rust-gate-');
  t.after(() => fs.rmSync(resources, { recursive: true, force: true }));
  nativeResourceFixture(resources);
  assert.equal(verifyDesktopResources({ resourcesDir: resources, execute: false }).executed, false);

  const gateway = path.join(resources, 'app-server/native/prebuilt/linux-x64/multicc-gateway');
  const validHeader = fs.readFileSync(gateway);
  fs.rmSync(gateway);
  assert.throws(() => verifyDesktopResources({ resourcesDir: resources, execute: false }), /ENOENT|missing|平台或架构不匹配/);

  const macHeader = Buffer.alloc(32);
  macHeader.writeUInt32LE(0xfeedfacf, 0);
  macHeader.writeUInt32LE(0x01000007, 4);
  fs.writeFileSync(gateway, macHeader);
  fs.chmodSync(gateway, 0o755);
  assert.throws(() => verifyDesktopResources({ resourcesDir: resources, execute: false }), /平台或架构不匹配/);

  const arm64Elf = Buffer.alloc(32);
  arm64Elf.set([0x7f, 0x45, 0x4c, 0x46, 2, 1]);
  arm64Elf.writeUInt16LE(0xb7, 18);
  fs.writeFileSync(gateway, arm64Elf);
  fs.chmodSync(gateway, 0o755);
  assert.throws(() => verifyDesktopResources({ resourcesDir: resources, execute: false }), /平台或架构不匹配/);

  fs.writeFileSync(gateway, validHeader);
  fs.chmodSync(gateway, 0o755);
  writeBundleFile(resources, 'app-server/server.js', '// legacy');
  assert.throws(() => verifyDesktopResources({ resourcesDir: resources, execute: false }), /unexpected Node or server-side script/);
  fs.rmSync(path.join(resources, 'app-server/server.js'));

  writeBundleFile(resources, 'bundle-manifest.json', JSON.stringify({ platform: 'linux', arch: 'x64', backend: 'rust' }));
  assert.throws(() => verifyDesktopResources({ resourcesDir: resources, execute: false }), /nodeRuntime=none/);
});

test('extraResources preserves native backend files with the real electron-builder copier', async t => {
  let copier;
  try { copier = require(require.resolve('app-builder-lib/out/fileMatcher', { paths: [DESKTOP] })); }
  catch (error) {
    if (process.env.MULTICC_REQUIRE_BUILDER_TEST === '1') throw error;
    t.skip('desktop toolchain not installed; the desktop-release workflow requires this test');
    return;
  }
  const root = tmpdir('desktop-resource-copy-');
  try {
    const source = path.join(root, '.staging/resources');
    nativeResourceFixture(source);
    const pluginCore = 'app-server/plugins/chrome-proxy-launcher/bin/darwin-arm64/meow';
    const archive = fs.readFileSync(path.join(ROOT, 'plugins/chrome-proxy-launcher/bin/darwin-arm64/meow.gz'));
    writeBundleFile(source, `${pluginCore}.gz`, archive);
    const compressedData = require('node:zlib').gzipSync('plugin data, not an executable');
    writeBundleFile(source, 'app-server/plugins/chrome-proxy-launcher/bin/data.gz', compressedData);
    writeBundleFile(source, 'must-not-ship.txt', 'outside the declared resource trees');
    const options = { defaultSrc: root, globalOutDir: path.join(root, 'dist'),
      customBuildOptions: {}, macroExpander: value => value };
    const broken = path.join(root, 'broken');
    await copier.copyFiles(copier.getFileMatchers({ extraResources: [{
      from: '.staging/resources/app-server', to: 'app-server', filter: ['**/*'],
    }] }, 'extraResources', broken, options));
    assert.ok(fs.existsSync(path.join(broken, 'app-server/public/air.html')));
    assert.equal(fs.existsSync(path.join(broken, 'multicc-standalone')), false);

    const packaged = path.join(root, 'packaged');
    await copier.copyFiles(copier.getFileMatchers(require(path.join(DESKTOP, 'package.json')).build,
      'extraResources', packaged, options));
    assert.equal(verifyDesktopResources({ resourcesDir: packaged, execute: false }).dependencies.length, 0);
    const hook = require('../desktop/after-pack');
    const context = { appOutDir: packaged, arch: 1,
      packager: { getResourcesDir: dir => dir,
        platform: { nodeName: process.platform === 'win32' ? 'linux' : 'win32' } } };
    assert.equal(hook(context).executed, false, 'the packaging hook checks resources without executing a foreign target');
    assert.ok(fs.existsSync(path.join(packaged, `${pluginCore}.gz`)), 'other platforms keep compressed resources');
    hook({ ...context, arch: -1, packager: { ...context.packager, platform: { nodeName: 'darwin' } } });
    const plainCore = path.join(packaged, pluginCore);
    assert.deepEqual(fs.readFileSync(plainCore), require('node:zlib').gunzipSync(archive));
    assert.equal(fs.existsSync(`${plainCore}.gz`), false, 'notarization must not find an unsigned archived executable');
    assert.deepEqual(fs.readFileSync(path.join(source, `${pluginCore}.gz`)), archive,
      'only the packaged copy is expanded; standalone staging and source remain intact');
    assert.deepEqual(fs.readFileSync(path.join(packaged, 'app-server/plugins/chrome-proxy-launcher/bin/data.gz')), compressedData);
    if (process.platform !== 'win32') assert.ok(fs.statSync(plainCore).mode & 0o111);
    const { walkAsync } = require(require.resolve('@electron/osx-sign', { paths: [DESKTOP] }));
    assert.ok((await walkAsync(packaged)).includes(plainCore), 'the real macOS signer must discover the expanded executable');
    hook({ ...context, arch: -1, packager: { ...context.packager, platform: { nodeName: 'darwin' } } });
    assert.deepEqual(fs.readFileSync(plainCore), require('node:zlib').gunzipSync(archive), 'repeated preparation is safe');
    assert.throws(() => hook({ ...context, appOutDir: broken }), /ENOENT|missing/);
    assert.equal(fs.existsSync(path.join(packaged, 'must-not-ship.txt')), false);
    assert.equal(fs.existsSync(path.join(packaged, 'app-server/app-server')), false);
  } finally { fs.rmSync(root, { recursive: true, force: true }); }
});

// ── static: security posture, purity, packaging, workflow, icon ─────────────

// A clean macOS home has to compile both Swift architectures without a module cache.
const stagingDeadline = process.platform === 'darwin' ? 480_000 : 180_000;
test('desktop-stage-standalone stages the same Resources tree a package ships', { timeout: stagingDeadline + 15_000 }, async () => {
  const out = tmpdir('desktop-stage-res-');
  const prebuiltRoot = path.join(out, 'prebuilt');
  const targetDir = path.join(prebuiltRoot, 'linux-x64');
  const fixture = path.join(out, 'fixture');
  nativeResourceFixture(fixture);
  fs.cpSync(path.join(fixture, 'app-server/native/prebuilt/linux-x64'), targetDir, { recursive: true });
  fs.copyFileSync(path.join(fixture, 'multicc-standalone'), path.join(targetDir, 'multicc-standalone'));
  const staged = path.join(out, 'staged');
  const res = spawnSync(process.execPath, [path.join(ROOT, 'scripts', 'desktop-stage-standalone.js'),
    '--out', staged, '--platform', 'linux', '--arch', 'x64', '--no-verify'],
  { env: { ...process.env, MULTICC_RUST_PREBUILT_DIR: prebuiltRoot, MULTICC_REQUIRE_RUST_BUNDLE: '0' },
    encoding: 'utf8', timeout: stagingDeadline });
  assert.equal(res.status, 0, `staging failed: ${res.stderr}`);
  for (const must of ['app-server/public/air.html', 'app-server/multicc-release.json',
    'app-server/native/prebuilt/linux-x64/multicc-gateway', 'multicc-standalone', 'bundle-manifest.json']) {
    assert.ok(fs.existsSync(path.join(staged, must)), `staged resources missing ${must}`);
  }
  assert.equal(fs.existsSync(path.join(staged, 'runtime')), false);
  const manifest = JSON.parse(fs.readFileSync(path.join(staged, 'bundle-manifest.json'), 'utf8'));
  assert.equal(manifest.name, 'multicc-standalone');
  assert.equal(manifest.version, require(path.join(ROOT, 'package.json')).version);
  assert.equal(manifest.nodeRuntime, 'none');
  // The bundle root is a package thing: inside an .app those paths do not
  // exist, so the desktop tree must not carry a half-valid copy of them.
  for (const bundleOnly of ['multicc', 'multicc.cmd', 'MultiCC.app']) {
    assert.equal(fs.existsSync(path.join(staged, bundleOnly)), false, `${bundleOnly} belongs to a package, not the shell`);
  }
});

test('window-layout: Windows drive and UNC pages with reserved URL characters stay inside the shell', () => {
  const { shellPages, withinDirectory } = require('../desktop/lib/window-layout');
  for (const dir of [String.raw`C:\用户\安装 100%#\assets`, String.raw`\\Server\Shared\用户 #1\assets`]) {
    const pages = shellPages(dir, true);
    const splash = pages.splash({ lang: 'zh-CN' });
    const error = pages.error({ message: 'C:#% & ?中文' });
    assert.ok(pages.allows(splash));
    assert.ok(pages.allows(error));
    assert.equal(new URL(error).searchParams.get('message'), 'C:#% & ?中文');
    assert.equal(new URL(splash).hash, '');
    assert.equal(pages.allows(splash.replace('/assets/', '/assets-other/')), false);
    assert.equal(pages.allows(splash.replace('splash.html', 'index.html')), false);
    assert.equal(withinDirectory(dir, dir + '\\app.log', path.win32), true);
    assert.equal(withinDirectory(dir, dir + '-backup', path.win32), false);
    assert.equal(withinDirectory(dir, 'D:\\other', path.win32), false);
  }
});

test('window-layout: high scaling and unplugging a display keep the window inside the work area', () => {
  const { windowSize, fitBounds } = require('../desktop/lib/window-layout');
  const small = { x: 0, y: 40, width: 911, height: 472 };
  assert.deepEqual(windowSize(small), { width: 911, height: 472, minWidth: 911, minHeight: 472 });
  assert.deepEqual(windowSize({ width: 1920, height: 1080 }), { width: 1440, height: 900, minWidth: 980, minHeight: 620 });
  assert.deepEqual(fitBounds({ x: -1920, y: -500, width: 1440, height: 900 }, small), small);
  const second = { x: -1920, y: 0, width: 1920, height: 1020 };
  const bounds = { x: -1500, y: 20, width: 1050, height: 720 };
  assert.deepEqual(fitBounds(bounds, second), bounds);
});

test('main.js: hardened window, single instance, local-only navigation', () => {
  const src = fs.readFileSync(path.join(DESKTOP, 'main.js'), 'utf8');
  assert.match(src, /requestSingleInstanceLock/);
  assert.match(src, /contextIsolation:\s*true/);
  assert.match(src, /nodeIntegration:\s*false/);
  assert.match(src, /sandbox:\s*true/);
  assert.doesNotMatch(src, /webSecurity:\s*false/);
  assert.match(src, /setWindowOpenHandler/);
  assert.match(src, /will-navigate/);
  assert.match(src, /setPermissionRequestHandler/);
  assert.match(src, /setPermissionCheckHandler/);
  assert.match(src, /isOwnMicrophoneRequest/);
  assert.match(src, /mediaTypes\.includes\('audio'\)/);
  assert.match(src, /shell\.openExternal/);
  assert.match(src, /before-quit/, 'teardown hook exists');
  assert.doesNotMatch(src, /loadURL\(\s*['"]https?:\/\/(?!127\.0\.0\.1)/, 'no remote page loads');
  assert.match(src, /gatewayLaunch\(\{ serverDir: desktopEnv\.serverDir, packaged: app\.isPackaged/);
  assert.doesNotMatch(src, /serverEntry|runtimeNode|process\.execPath/);
  assert.match(src, /missing-backend/);
});

test('preload.js: minimal bridge, no privileged requires', () => {
  const src = fs.readFileSync(path.join(DESKTOP, 'preload.js'), 'utf8');
  const requires = [...src.matchAll(/require\((['"])(.+?)\1\)/g)].map(m => m[2]);
  assert.deepEqual(requires, ['electron']);
  assert.match(src, /contextBridge\.exposeInMainWorld/);
  // Comments may name modules while explaining the rule; code may not.
  const code = src.replace(/^\s*\/\/.*$/gm, '');
  for (const forbidden of ['fs', 'child_process', 'net', 'http', 'remote']) {
    assert.doesNotMatch(code, new RegExp(`\\b${forbidden}\\b`), `preload must not touch ${forbidden}`);
  }
});

test('desktop/lib stays electron-free (testable under plain Node)', () => {
  for (const name of fs.readdirSync(path.join(DESKTOP, 'lib'))) {
    if (!name.endsWith('.js')) continue;
    const src = fs.readFileSync(path.join(DESKTOP, 'lib', name), 'utf8');
    assert.doesNotMatch(src, /require\((['"])electron\1\)/, `${name} must not import electron`);
  }
});

test('desktop packaging config: pinned versions, stable names, user-scope installers', () => {
  const rootPkg = require(path.join(ROOT, 'package.json'));
  const pkg = require(path.join(DESKTOP, 'package.json'));
  assert.equal(pkg.version, rootPkg.version, 'desktop version tracks the root package');
  assert.equal(pkg.devDependencies.electron, '44.1.1', 'electron pinned exactly: its bundled Node 24 is the storage runtime');
  assert.equal(pkg.devDependencies['electron-builder'], '^26.16.1',
    'electron-builder 26.16.1 fixes CSC_LINK temporary-keychain password handling (#10101)');
  const b = pkg.build;
  assert.equal(b.asar, true);
  assert.equal(b.afterPack, 'after-pack.js', 'local installer builds must also validate copied dependencies');
  assert.equal(pkg.main, 'main.js');
  assert.deepEqual(b.files.sort(), ['assets/**/*', 'lib/**/*', 'main.js', 'package.json', 'preload.js'].sort());
  // The app ships a whole standalone Resources tree, staged by the same builder
  // that produces multicc-standalone-*.tar.gz. A missing entry here is an
  // installer with no server (or no runtime to run it on).
  // electron-builder skips root node_modules in every directory mapping, so
  // app-server must be nested under the source instead of being its root.
  assert.deepEqual(b.extraResources, [{ from: '.staging/resources', to: '.',
    filter: ['app-server/**/*', 'multicc-standalone', 'multicc-standalone.exe', 'bundle-manifest.json'] }]);
  assert.match(pkg.scripts['stage:resources'], /desktop-stage-standalone\.js/,
    'the staging step must be the standalone tree, not a bare app-server copy');
  assert.doesNotMatch(pkg.scripts.dist, /stage:server/,
    'the desktop build must not keep a second, drifting server staging path');
  assert.match(b.mac.artifactName, /multicc-desktop-\$\{version\}-macos-\$\{arch\}/);
  assert.match(b.win.artifactName, /multicc-desktop-\$\{version\}-windows-\$\{arch\}/);
  // Linux expands ${arch} to the distro spelling (deb -> amd64, AppImage ->
  // x86_64), which fails release-artifacts.js ARTIFACT_NAME_RE and contradicts
  // docs/desktop.md, so the pattern spells x64 — and must stay x64-only.
  assert.match(b.linux.artifactName, /multicc-desktop-\$\{version\}-linux-x64\.\$\{ext\}/);
  for (const t of b.linux.target) {
    assert.deepEqual(t.arch, ['x64'], 'linux artifactName hardcodes x64');
  }
  assert.ok(pkg.homepage, 'electron-builder aborts the deb target without a project homepage');
  assert.equal(b.mac.identity, null, 'unsigned by default; CI overrides with secrets');
  const ignoreAgent = b.mac.signIgnore.map(pattern => new RegExp(pattern));
  const agentPath = '/MultiCC.app/Contents/Resources/app-server/scripts/macos-agent/prebuilt/MultiCC Agent.app';
  assert.ok(ignoreAgent.some(pattern => pattern.test(agentPath)));
  assert.ok(ignoreAgent.some(pattern => pattern.test(`${agentPath}/Contents/MacOS/MultiCCAgent`)),
    'the outer signer must preserve the pre-signed app and its executable');
  assert.equal(b.nsis.oneClick, true);
  assert.equal(b.nsis.perMachine, false, 'per-user install needs no admin rights');
  assert.ok(b.publish === null || b.publish === undefined, 'no auto-update publisher');
  // electron-builder validates the whole config on every runner, so one bad
  // TargetConfiguration — `target` names a single format, never a list — aborts
  // all three builds before anything is packaged.
  for (const platform of ['mac', 'win', 'linux']) {
    for (const t of b[platform].target) {
      assert.equal(typeof t.target, 'string', `${platform}: one format per target entry`);
      assert.ok(Array.isArray(t.arch) && t.arch.every(a => typeof a === 'string'),
        `${platform}: arch must be a list of strings`);
    }
  }
  assert.deepEqual(b.linux.target.map(t => t.target).sort(), ['AppImage', 'deb']);
  assert.deepEqual(b.mac.target.flatMap(t => t.arch).sort(), ['arm64', 'x64']);
  assert.deepEqual(b.win.target.flatMap(t => t.arch), ['x64']);
});

test('macOS Agent release staging refuses missing identities and stale signed bundles', () => {
  const { prebuildMacosAgent } = require('../scripts/standalone-bundle');
  const dir = tmpdir('multicc-release-signing-');
  const out = path.join(dir, 'scripts', 'macos-agent', 'prebuilt');
  fs.mkdirSync(path.join(out, 'MultiCC Agent.app'), { recursive: true });
  fs.writeFileSync(path.join(out, 'release-signature-required'), '1');
  const oldIdentity = process.env.MULTICC_AGENT_RELEASE_IDENTITY;
  const oldRequired = process.env.MULTICC_AGENT_REQUIRE_RELEASE_SIGNATURE;
  try {
    delete process.env.MULTICC_AGENT_RELEASE_IDENTITY;
    process.env.MULTICC_AGENT_REQUIRE_RELEASE_SIGNATURE = '1';
    assert.throws(() => prebuildMacosAgent({ serverDir: dir, hostPlatform: 'darwin' }), /identity is required/);
    assert.equal(fs.existsSync(path.join(out, 'MultiCC Agent.app')), false);
    assert.equal(fs.existsSync(path.join(out, 'release-signature-required')), false);
    process.env.MULTICC_AGENT_RELEASE_IDENTITY = 'not-a-fingerprint';
    assert.throws(() => prebuildMacosAgent({ serverDir: dir, hostPlatform: 'darwin' }), /invalid Agent signing identity/);
  } finally {
    if (oldIdentity === undefined) delete process.env.MULTICC_AGENT_RELEASE_IDENTITY;
    else process.env.MULTICC_AGENT_RELEASE_IDENTITY = oldIdentity;
    if (oldRequired === undefined) delete process.env.MULTICC_AGENT_REQUIRE_RELEASE_SIGNATURE;
    else process.env.MULTICC_AGENT_REQUIRE_RELEASE_SIGNATURE = oldRequired;
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('macOS Agent staging reuses cached prebuilt binary only when source hash matches', { skip: process.platform === 'win32' }, () => {
  const crypto = require('node:crypto');
  const { prebuildMacosAgent } = require('../scripts/standalone-bundle');
  const dir = tmpdir('multicc-agent-cache-');
  const agentDir = path.join(dir, 'scripts', 'macos-agent');
  const cacheDir = path.join(dir, 'agent-cache');
  fs.mkdirSync(agentDir, { recursive: true });
  fs.mkdirSync(path.join(cacheDir, 'MultiCC Agent.app'), { recursive: true });
  const files = ['MultiCCAgent.swift', 'LidBrightnessBridge.h', 'LidBrightnessBridge.m', 'MultiCCAgentH264.swift', 'AgentPermissions.swift', 'MultiCCAgentRemoteInput.swift', 'MultiCCAgentVision.swift'];
  const hash = crypto.createHash('sha256');
  for (const file of files) {
    const content = `// fixture ${file}\n`;
    fs.writeFileSync(path.join(agentDir, file), content);
    hash.update(content);
  }
  const sum = hash.digest('hex');
  fs.writeFileSync(path.join(agentDir, 'build.sh'), '#!/bin/sh\nexit 99\n', { mode: 0o755 });
  fs.writeFileSync(path.join(cacheDir, 'MultiCCAgent'), '#!/bin/sh\necho cached\n', { mode: 0o755 });
  fs.writeFileSync(path.join(cacheDir, 'source.sha256'), `${sum}\n`);
  fs.writeFileSync(path.join(cacheDir, 'release-signature-required'), '1\n');
  const oldCache = process.env.MULTICC_PREBUILT_MACOS_AGENT_DIR;
  const oldIdentity = process.env.MULTICC_AGENT_RELEASE_IDENTITY;
  const oldRequired = process.env.MULTICC_AGENT_REQUIRE_RELEASE_SIGNATURE;
  try {
    delete process.env.MULTICC_AGENT_RELEASE_IDENTITY;
    delete process.env.MULTICC_AGENT_REQUIRE_RELEASE_SIGNATURE;
    process.env.MULTICC_PREBUILT_MACOS_AGENT_DIR = cacheDir;
    const res = prebuildMacosAgent({ serverDir: dir, hostPlatform: 'darwin', logger: { log() {} } });
    assert.equal(res.reused, true);
    assert.equal(res.sum, sum);
    const out = path.join(agentDir, 'prebuilt');
    assert.equal(fs.readFileSync(path.join(out, 'source.sha256'), 'utf8').trim(), sum);
    assert.equal(fs.existsSync(path.join(out, 'MultiCC Agent.app')), false);
    assert.equal(fs.existsSync(path.join(out, 'release-signature-required')), false);

    // Changing any source file invalidates the cache and falls through to build.sh.
    fs.writeFileSync(path.join(agentDir, files[0]), '// modified\n');
    assert.throws(() => prebuildMacosAgent({ serverDir: dir, hostPlatform: 'darwin', logger: { log() {} } }), /exit 99/);
  } finally {
    if (oldCache === undefined) delete process.env.MULTICC_PREBUILT_MACOS_AGENT_DIR;
    else process.env.MULTICC_PREBUILT_MACOS_AGENT_DIR = oldCache;
    if (oldIdentity === undefined) delete process.env.MULTICC_AGENT_RELEASE_IDENTITY;
    else process.env.MULTICC_AGENT_RELEASE_IDENTITY = oldIdentity;
    if (oldRequired === undefined) delete process.env.MULTICC_AGENT_REQUIRE_RELEASE_SIGNATURE;
    else process.env.MULTICC_AGENT_REQUIRE_RELEASE_SIGNATURE = oldRequired;
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('desktop-release workflow: three native runners, publishes before Android, secrets only as env', () => {
  const wf = fs.readFileSync(path.join(ROOT, '.github', 'workflows', 'desktop-release.yml'), 'utf8');
  for (const os of ['macos-26', 'windows-latest', 'ubuntu-24.04', 'ubuntu-24.04-arm']) {
    assert.ok(wf.includes(os), `matrix must include ${os}`);
  }
  assert.match(wf, /tags:\s*\['v\*\.\*\.\*'\]/);
  assert.match(wf, /workflow_dispatch:/);
  assert.match(wf, /--publish never/);
  assert.match(wf, /node-version: 22/);
  // Storage is the SQLite inside Node itself (node:sqlite, Node 22.16+), and
  // Electron 44 ships Node 24 — nothing is compiled against Electron's ABI any
  // more, so every rebuild step must stay gone. Re-adding one would mean a
  // native addon crept back into the shipped tree.
  assert.doesNotMatch(wf, /electron-rebuild/);
  assert.doesNotMatch(wf, /ELECTRON_VERSION/);
  // The arch gate must tolerate a platform with no optional ASR prebuild.
  assert.match(wf, /--allow-none/);
  assert.match(wf, /gh release upload/);
  // Comments explain the rule; the steps themselves must follow it.
  const wfCode = wf.replace(/^\s*#.*$/gm, '');
  assert.match(wfCode, /gh release create[^\n]+--notes-file/, '桌面与 standalone 创建 Release');
  assert.match(wfCode, /desktop-out\/\*[\s\S]*?gh release upload|gh release upload[\s\S]*?desktop-out\/\*/, '并发上传全部 desktop-out 资产');
  assert.doesNotMatch(wfCode, /Wait for the APK/, '桌面发布不等待移动端');
  // Secrets may only appear in env: mappings — never inside run: scripts, where
  // an echo would leak them into logs.
  for (const line of wf.split('\n')) {
    if (line.includes('${{ secrets.')) {
      assert.match(line, /^\s+[A-Z_]+:\s*\$\{\{ secrets\./, `secret outside env mapping: ${line.trim()}`);
    }
  }
  assert.match(wf, /desktop-release-assets\.js/);
  assert.match(wf, /SIGNING-STATUS/, 'unsigned state must be explicit');
  const packageJob = wf.match(/^  build:\n[\s\S]+?(?=^  release:)/m)?.[0];
  assert.ok(packageJob);
  assert.match(packageJob, /MULTICC_AGENT_SIGNING_REQUIRED: \$\{\{ github\.event_name == 'push' && '1' \|\| '0' \}\}/);
  assert.match(packageJob, /MACOSX_DEPLOYMENT_TARGET=11\.0/);
  assert.match(packageJob, /scripts\/check-macos-minos\.js --max 11\.0/);
  assert.match(packageJob, /setup-release-signing\.sh/);
  assert.match(packageJob, /Remove macOS Agent signing keychain\s+if: always\(\).*matrix\.platform/);
  assert.match(packageJob, /hdiutil attach[\s\S]*?verify-release-agent\.sh "\$dmg_agent"/);
  assert.match(packageJob, /tar -xzf[^\n]+\n\s+bash scripts\/macos-agent\/verify-release-agent\.sh/);
  // One staged app-server tree belongs to one arch: the x64 dmg once shipped an
  // arm64 native ASR binary because a single tree (staged on the arm64 runner)
  // served both mac dmgs. Staging/packaging per arch plus the arch gate is what
  // makes that impossible, so pin all three.
  assert.match(wf, /arch="\$\{\{ matrix\.arch \}\}"/);
  assert.match(wf, /--arch "\$arch" --platform "\$\{\{ matrix\.native_platform \}\}"/);
  assert.match(wf, /scripts\/native-arch\.js/);
  assert.match(wf, /--expect-arch "\$arch"/);
  // The desktop app stages the standalone Resources tree (server + pinned
  // runtime + launcher), so the dmg and the tarball ship the same product.
  assert.match(wf, /scripts\/desktop-stage-standalone\.js/);
  assert.match(wf, /--out \.staging\/resources/);
  assert.match(wf, /--root \.staging\/resources\/app-server/);
  assert.match(wf, /--no-verify/,
    'a cross-arch target cannot boot its runtime, and only that half may be skipped');
  // And the packaged bundle has to be checked, not just the staging dir: a bad
  // extraResources mapping builds an installer whose window shows an error page.
  assert.match(wf, /packaged app carries the Rust backend/);
  assert.match(wf, /desktop-verify-resources\.js[\s\S]*--resources "\$app_resources"/,
    'dependency verification must inspect the packaged app, after resource copying');
  assert.match(wf, /dependency_verify_flags\+=\(--no-execute\)/);
  assert.match(wf, /MULTICC_REQUIRE_BUILDER_TEST: '1'/,
    'the real copier regression must run in desktop CI, not silently skip');
  assert.doesNotMatch(wf, /desktop-bundle-server\.js/,
    'the desktop build must not stage a bare app-server without its runtime');
  // `--mac --x64` does NOT pin the arch: desktop/package.json declares `arch`
  // per target, and an explicit config arch list wins over the CLI flag
  // (electron-builder 26.15.3: `--mac --x64` still yields arm64+x64, which
  // would put the last staged tree into both dmgs). Only the `target:arch`
  // form builds exactly one arch per pass.
  assert.match(wf, /--mac "dmg:\$arch"/);
  assert.doesNotMatch(wf, /electron-builder .*"--\$arch"/);
  // Standalone packages are the primary distribution form (install.sh and
  // install.ps1 download exactly these) and are built by the same workflow, so they must
  // land on the same release; a failed build blocks publishing instead of
  // shipping a half-populated Release.
  assert.match(wf, /scripts\/standalone-bundle\.js/);
  assert.match(wf, /needs: \[core-tests, clean-install, rust-kernels, build\]/);
  const service = packageJob.match(/- name: Assemble the Rust production service[\s\S]+?(?=- uses: actions\/upload-artifact@v4)/)?.[0];
  assert.ok(service);
  assert.doesNotMatch(service, /cargo build/);
  assert.match(service, /stage-rust-runtime\.sh/);
  assert.match(service, /production-workers\.py/);
  assert.doesNotMatch(service, /actions\/setup-node|npm (?:ci|install|start)/);
  assert.match(wf, /multicc-standalone-\$\{VERSION\}-darwin-x64\.tar\.gz/);
  assert.match(wf, /multicc-standalone-\$\{VERSION\}-linux-arm64\.tar\.gz/);
  assert.match(wf, /multicc-standalone-\$\{VERSION\}-win32-x64\.zip/);
  assert.match(wf, /Smoke the Windows one-click installer/);
  // Either straight from PowerShell, or through the Node starter that keeps the
  // runner's output pipes away from the detached launcher.
  assert.match(
    wf,
    /\.\/install\.ps1 -From \$archive|'-File','install\.ps1','-From',process\.env\.MULTICC_INSTALL_SMOKE_ARCHIVE/,
    'the Windows runner must execute the same native installer users receive'
  );
});

test('desktop icon is a square PNG of at least 512px', () => {
  const icon = fs.readFileSync(path.join(DESKTOP, 'build', 'icon.png'));
  assert.equal(icon.readUInt32BE(0).toString(16), '89504e47', 'PNG magic');
  const width = icon.readUInt32BE(16);
  const height = icon.readUInt32BE(20);
  assert.ok(width >= 512 && height >= 512, `icon too small: ${width}x${height}`);
  assert.equal(width, height, 'electron-builder wants a square source icon');
});

test('check-macos-minos parses thin/universal vtool output and enforces the macOS floor', () => {
  const minos = require(path.join(ROOT, 'scripts', 'check-macos-minos.js'));
  assert.equal(minos.compareVersions('10.14', '11.0') < 0, true);
  assert.equal(minos.compareVersions('11.0', '11.0'), 0);
  assert.equal(minos.compareVersions('26.0', '11.0') > 0, true);

  const universalOut = [
    '/tmp/MultiCCAgent (architecture arm64):',
    'Load command 10',
    '      cmd LC_BUILD_VERSION',
    ' platform MACOS',
    '    minos 11.0',
    '      sdk 26.0',
    '     tool LD',
    '  version 1200.0',
    '/tmp/MultiCCAgent (architecture x86_64):',
    'Load command 10',
    '      cmd LC_BUILD_VERSION',
    ' platform MACOS',
    '    minos 11.0',
    '      sdk 26.0',
  ].join('\n');
  const parsed = minos.parseVtoolOutput(universalOut);
  assert.deepEqual(parsed, [
    { arch: 'arm64', cmd: 'LC_BUILD_VERSION', minos: '11.0', sdk: '26.0' },
    { arch: 'x86_64', cmd: 'LC_BUILD_VERSION', minos: '11.0', sdk: '26.0' },
  ]);

  const legacyOut = [
    'Load command 8',
    '      cmd LC_VERSION_MIN_MACOSX',
    '  version 10.15',
    '      sdk 15.0',
  ].join('\n');
  assert.deepEqual(minos.parseVtoolOutput(legacyOut), [
    { arch: 'single', cmd: 'LC_VERSION_MIN_MACOSX', minos: '10.15', sdk: '15.0' },
  ]);

  const silent = { log() {}, error() {} };
  const fakeRunOk = () => ({ status: 0, stdout: universalOut, stderr: '' });
  const res = minos.verifyMacosMinos({ files: [__filename], maxVersion: '11.0', run: fakeRunOk, logger: silent });
  assert.equal(res.length, 1);

  const tooHighOut = universalOut.replace('minos 11.0', 'minos 26.0');
  const fakeRunFail = () => ({ status: 0, stdout: tooHighOut, stderr: '' });
  assert.throws(
    () => minos.verifyMacosMinos({ files: [__filename], maxVersion: '11.0', run: fakeRunFail, logger: silent }),
    /macOS minos exceeds 11\.0: .*\[arm64\] minos 26\.0 > max 11\.0/
  );
});

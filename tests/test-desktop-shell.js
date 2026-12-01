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
  PortUnavailableError, findFreePort, probePort, selectPort,
} = require(path.join(DESKTOP, 'lib', 'port-chooser.js'));
const { waitForReadiness } = require(path.join(DESKTOP, 'lib', 'health-probe.js'));
const { MACOS_AGENT_FILES, POWERD_FILES, LINUX_AGENT_FILES, WINDOWS_AGENT_FILES } = require(path.join(ROOT, 'scripts', 'desktop-bundle-server.js'));
const desktopEnv = require(path.join(DESKTOP, 'lib', 'desktop-env.js'));
const { createBackendSupervisor } = require(path.join(DESKTOP, 'lib', 'backend-supervisor.js'));
const { reclaimOrphan, pidAlive } = require(path.join(DESKTOP, 'lib', 'orphan-reclaim.js'));
const releaseArtifacts = require(path.join(DESKTOP, 'lib', 'release-artifacts.js'));
const { verifyServerDependencies, verifyDesktopResources } = require('../scripts/desktop-verify-resources');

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
        res.writeHead(current === 4 ? 200 : 503).end();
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
  assert.equal(packaged.serverEntry, '/Applications/Resources/app-server/server.js');
  assert.equal(packaged.dataRoot, '/Users/u/Library/Application Support/MultiCC/data');
  assert.equal(packaged.memoryRoot, path.join(packaged.dataRoot, 'memories'));
  assert.equal(packaged.envFile, '/Users/u/Library/Application Support/MultiCC/multicc.env');
  assert.equal(packaged.logsDir, '/Users/u/Library/Application Support/MultiCC/logs');
  // The shell wraps a standalone tree: the server runs on the runtime staged
  // next to it, never on Electron's own Node (desktop/main.js spawns this path).
  assert.equal(packaged.runtimeNode, '/Applications/Resources/runtime/bin/node');
  assert.equal(packaged.electronRuntime, false);
  assert.equal(packaged.launcherDir, '/Applications/Resources/launcher');

  const dev = desktopEnv.resolveDesktopEnv({ isPackaged: false, userData: '/ignored', repoRoot: '/repo' });
  assert.equal(dev.serverEntry, '/repo/server.js');
  assert.equal(dev.dataRoot, '/repo/.desktop-dev-data');
  assert.equal(dev.envFile, '/repo/.desktop-dev-data/multicc.env');
  // A checkout has no staged runtime, so dev keeps using the Electron binary.
  assert.equal(dev.runtimeNode, process.execPath);
  assert.equal(dev.electronRuntime, true);
  assert.equal(dev.launcherDir, null);
});

test('desktop-env resolves the runtime path the bundle actually writes', () => {
  const bundleScript = require(path.join(ROOT, 'scripts', 'standalone-bundle.js'));
  for (const platform of ['darwin', 'linux', 'win32']) {
    assert.equal(desktopEnv.runtimeNodeIn('/r', platform), bundleScript.runtimeNodePath('/r', platform),
      `${platform}: the shell and the bundle builder must agree on where node lives`);
  }
});

test('buildChildEnv: dotenv fills gaps, desktop knobs always win, bundled runtime first on PATH', () => {
  const layout = desktopEnv.resolveDesktopEnv({ isPackaged: true, resourcesPath: '/r', userData: '/u' });
  const env = desktopEnv.buildChildEnv({
    port: 3457,
    desktopEnv: layout,
    baseEnv: { PATH: '/bin', ELECTRON_RUN_AS_NODE: '1', HOST: '0.0.0.0', SOME_KEY: 'from-env' },
    dotenv: { SOME_KEY: 'from-dotenv', EMPTY_KEY: 'filled', ACCESS_TOKEN: 'abc' },
  });
  assert.equal(env.PORT, '3457');
  // Loopback bind is pinned — a copied-in .env cannot widen the surface.
  assert.equal(env.HOST, '127.0.0.1');
  assert.equal(env.MULTICC_DATA_DIR, layout.dataRoot);
  assert.equal(env.MULTICC_MEMORY_ROOT, layout.memoryRoot);
  assert.equal(env.MULTICC_ENV_FILE, layout.envFile);
  assert.equal(env.MULTICC_DESKTOP, '1');
  // No file tree can tell this shell from a standalone install (both stage
  // app-server/ + runtime/ + launcher/), so the backend carries an explicit
  // marker; the standalone launcher calls the same module without it.
  assert.equal(env.MULTICC_DESKTOP_SHELL, undefined, 'standalone-style children carry no shell marker');
  const stale = { MULTICC_RUST_ADDON: '/old/kernel.node', MULTICC_RUST_PREBUILT_DIR: '/old/prebuilt' };
  const packaged = desktopEnv.buildChildEnv({ port: 3457, desktopEnv: layout, baseEnv: stale });
  const kernels = path.join(layout.serverDir, 'native', 'prebuilt');
  assert.equal(packaged.MULTICC_RUST_PREBUILT_DIR, kernels);
  assert.equal(packaged.MULTICC_RUST_ADDON, path.join(kernels, `${process.platform}-${process.arch}`, 'multicc_core.node'));
  const launch = desktopEnv.gatewayLaunch({ serverEntry: layout.serverEntry, node: layout.runtimeNode,
    packaged: true, env: stale, platform: 'darwin', arch: 'arm64', exists: () => true });
  assert.equal(launch.command, path.join(kernels, 'darwin-arm64', 'multicc-gateway'));
  const shellEnv = desktopEnv.buildChildEnv({
    port: 3457, desktopEnv: layout, baseEnv: { MULTICC_DESKTOP_SHELL: 'stale' }, dotenv: {}, desktopShell: true,
  });
  assert.equal(shellEnv.MULTICC_DESKTOP_SHELL, '1');
  // Launchers up to 2.10.0 marked their background child with an env var that
  // then leaked into the server and the web UI's update run, whose final
  // `multicc start` refused to detach and never returned.
  const leaked = desktopEnv.buildChildEnv({
    port: 3457, desktopEnv: layout, baseEnv: { MULTICC_STANDALONE_DETACHED: '1' }, dotenv: {},
  });
  assert.equal(leaked.MULTICC_STANDALONE_DETACHED, undefined, 'the launcher background marker never reaches the server');
  // The child is the staged Node runtime, not the Electron binary: the flag
  // that turns Electron into Node must not leak into a real Node process.
  assert.equal(env.ELECTRON_RUN_AS_NODE, undefined, 'packaged children run the bundled runtime');
  // ...and that runtime leads PATH, so session CLIs use the same Node.
  assert.equal(env.PATH, `${path.dirname(layout.runtimeNode)}${path.delimiter}/bin`);
  // existing env wins over .env; empty slots get filled
  assert.equal(env.SOME_KEY, 'from-env');
  assert.equal(env.EMPTY_KEY, 'filled');
  assert.equal(env.ACCESS_TOKEN, 'abc');

  // Dev mode has no staged runtime: the child IS the Electron binary, so it
  // needs the flag — and there is no bin/ dir to put on PATH.
  const dev = desktopEnv.resolveDesktopEnv({ isPackaged: false, userData: '/u', repoRoot: '/repo' });
  const devEnv = desktopEnv.buildChildEnv({ port: 1, desktopEnv: dev, baseEnv: { PATH: '/bin' }, dotenv: {} });
  assert.equal(devEnv.ELECTRON_RUN_AS_NODE, '1');
  assert.equal(devEnv.PATH, '/bin');

  // Windows spells it Path, and a second PATH key would be a coin flip.
  const winEnv = desktopEnv.prependPathEntry({ Path: 'C:\\bin' }, 'C:\\runtime');
  assert.deepEqual(winEnv, { Path: ['C:\\runtime', 'C:\\bin'].join(path.delimiter) },
    'the existing spelling of PATH must be the one that gets written');
  assert.deepEqual(desktopEnv.prependPathEntry({ PATH: '/rt:/bin' }, '/rt'), { PATH: '/rt:/bin' },
    'an already-leading entry must not be duplicated');

  assert.deepEqual(desktopEnv.parseEnvFile('# c\nA=1\n\n  B = spaced \n'), { A: '1', B: 'spaced' });
});

test('the front door is found where the native module is, and a missing one refuses to launch', () => {
  const serverDir = path.join(path.sep, 'srv', 'app-server');
  const prebuilt = path.join(serverDir, 'native', 'prebuilt', 'darwin-arm64', 'multicc-gateway');
  assert.equal(desktopEnv.gatewayBinary({ serverDir, env: {}, platform: 'darwin', arch: 'arm64' }), prebuilt);
  assert.equal(desktopEnv.gatewayBinary({ serverDir, env: {}, platform: 'win32', arch: 'x64' }),
    path.join(serverDir, 'native', 'prebuilt', 'win32-x64', 'multicc-gateway.exe'));
  // Same precedence as src/native/binding.js: an explicit addon, then a prebuilt dir.
  assert.equal(desktopEnv.gatewayBinary({ serverDir, env: { MULTICC_RUST_ADDON: '/cache/x/darwin-arm64/multicc_core.node' },
    platform: 'darwin', arch: 'arm64' }), path.resolve('/cache/x/darwin-arm64/multicc-gateway'));
  assert.equal(desktopEnv.gatewayBinary({ serverDir, env: { MULTICC_RUST_PREBUILT_DIR: '/ci/prebuilt' },
    platform: 'linux', arch: 'x64' }), path.join('/ci/prebuilt', 'linux-x64', 'multicc-gateway'));

  const entry = path.join(serverDir, 'server.js');
  const launch = desktopEnv.gatewayLaunch({ serverEntry: entry, node: '/rt/node', env: {},
    platform: 'darwin', arch: 'arm64', exists: () => true });
  assert.deepEqual(launch, { command: prebuilt,
    args: ['serve', '--cwd', serverDir, '--stdin-lifeline', '--node', '/rt/node', entry] });
  const noNodeLaunch = desktopEnv.gatewayLaunch({ serverEntry: entry, node: '/rt/node', env: { MULTICC_NO_NODE: '1' },
    platform: 'darwin', arch: 'arm64', exists: () => true });
  assert.deepEqual(noNodeLaunch, { command: prebuilt,
    args: ['serve', '--cwd', serverDir, '--stdin-lifeline', '--no-node'] });
  assert.throws(() => desktopEnv.gatewayLaunch({ serverEntry: entry, node: '/rt/node', env: {},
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
  await sup.stop();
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
      captured = child;
      child.once('exit', () => exitedResolve());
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
  await Promise.race([exited, waitFor(() => captured && captured.signalCode !== null, { timeoutMs: 10_000, what: 'child exit' })]);
  assert.equal(captured.signalCode, 'SIGKILL', 'tree kill is a signal death');
  assert.equal(captured.exitCode, null, 'signal death leaves exitCode null');

  const startedAt = Date.now();
  await sup.stop();
  const elapsed = Date.now() - startedAt;
  assert.ok(elapsed < 5_000, `stop() must not park on the drain grace timer (took ${elapsed}ms)`);
  assert.equal(sup.getState().state, 'stopped');
});

// ── integration: orphan reclaim ─────────────────────────────────────────────

// ── integration: backend-supervisor + the real Rust front door ──────────────
// Production never starts server.js directly (docs/gateway.md §8). These run the
// real multicc-gateway built next to the native module (CI builds it in the
// same step as the module).

function gatewayLaunchForFixture() {
  const launch = desktopEnv.gatewayLaunch({ serverEntry: FIXTURE, node: process.execPath, env: { ...process.env, MULTICC_COMPAT_HOST: '1' } });
  return { command: launch.command, args: launch.args };
}

const GATEWAY_TEST_ENV = { MULTICC_GATEWAY_BACKOFF_SCALE: '0.01', MULTICC_GATEWAY_UPSTREAM_WAIT_MS: '5000' };

test('front door: ready through it, a Node crash is relaunched by it, stop drains the whole tree', async () => {
  const dir = tmpdir('desktop-gw-');
  const runtimeInfoFile = path.join(dir, 'desktop-runtime.json');
  const pidfile = path.join(dir, 'child.pid');
  const port = await reservePort();
  const { sup, phases } = makeSupervisor({
    ...gatewayLaunchForFixture(),
    env: { ...GATEWAY_TEST_ENV, SPAWN_CHILD_PIDFILE: pidfile, EXIT_AFTER_READY_MS: '200', EXIT_CODE: '1',
      EXIT_ONCE_MARKER: path.join(dir, 'crashed') },
    logsDir: dir,
    runtimeInfoFile,
    opts: { healthTimeoutMs: 15_000 },
  });
  await sup.start({ port });
  let stopped = false;
  try {
  await waitFor(() => phases.some(p => p.phase === 'ready'), { what: 'ready phase', timeoutMs: 15_000 });
  const gatewayPid = JSON.parse(fs.readFileSync(runtimeInfoFile, 'utf8')).pid;
  assert.equal(gatewayPid, sup.getState().childPid, 'the supervised process is the front door');
  await waitFor(() => /node exited with 1; scheduling a restart/.test(sup.getLogTail()),
    { what: 'front door relaunching node', timeoutMs: 10_000 });
  await waitFor(async () => (await httpGet(`http://127.0.0.1:${port}/readyz`).catch(() => ({}))).status === 200,
    { what: 'relaunched node serving through the front door', timeoutMs: 10_000 });
  assert.equal(phases.filter(p => p.phase === 'respawning').length, 0,
    'a Node crash is the front door\'s to fix; the supervisor never saw it');
  assert.ok(pidAlive(gatewayPid));
  const grandchildPid = Number(fs.readFileSync(pidfile, 'utf8'));

  await sup.stop();
  stopped = true;
  assert.equal(sup.getState().state, 'stopped');
  assert.equal(pidAlive(gatewayPid), false, 'the front door exits when Node drains');
  await waitFor(() => !pidAlive(grandchildPid), { what: 'grandchild reaped' });
  await assert.rejects(httpGet(`http://127.0.0.1:${port}/readyz`), 'nothing listens after stop');
  } finally {
    if (!stopped) await sup.stop();
  }
});

test('front door: a clean Node exit (desktop /api/restart) is handed back to the supervisor', async () => {
  const dir = tmpdir('desktop-gw-restart-');
  const port = await reservePort();
  const { sup, phases } = makeSupervisor({
    ...gatewayLaunchForFixture(),
    // Well after the supervisor's own readiness probe (every 400ms): only an
    // exit from a server it already saw ready counts as a requested restart.
    env: { ...GATEWAY_TEST_ENV, EXIT_AFTER_READY_MS: '1500', EXIT_CODE: '0', EXIT_ONCE_MARKER: path.join(dir, 'restarted') },
    logsDir: dir,
    runtimeInfoFile: path.join(dir, 'desktop-runtime.json'),
    opts: { healthTimeoutMs: 15_000, restartBackoffMs: 100 },
  });
  await sup.start({ port });
  try {
    await waitFor(() => phases.filter(p => p.phase === 'ready').length >= 2,
      { what: 'second ready after the requested restart', timeoutMs: 15_000 });
    const respawn = phases.find(p => p.phase === 'respawning');
    assert.equal(respawn.info.code, 0, JSON.stringify(respawn.info));
    assert.equal(respawn.info.requested, true, 'a clean exit after ready is a requested restart, not a crash');
    assert.match(sup.getLogTail(), /node exited with 0 on its own; stopping/);
  } finally {
    await sup.stop();
  }
});

test('front door: killing the supervising process takes the front door and Node down with it', { timeout: 60_000 }, async () => {
  const dir = tmpdir('desktop-gw-lifeline-');
  const runtimeInfoFile = path.join(dir, 'desktop-runtime.json');
  const pidfile = path.join(dir, 'child.pid');
  const port = await reservePort();
  const host = spawn(process.execPath, [FOREGROUND_SUPERVISOR], {
    env: { ...process.env, ...GATEWAY_TEST_ENV, GATEWAY: '1', MULTICC_COMPAT_HOST: '1', PORT: String(port), READY_TARGET: '99',
      LOGS_DIR: dir, RUNTIME_INFO_FILE: runtimeInfoFile, SPAWN_CHILD_PIDFILE: pidfile },
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  let out = '';
  host.stdout.on('data', chunk => { out += chunk; });
  host.stderr.on('data', chunk => { out += chunk; });
  try {
    await waitFor(() => /phase ready/.test(out), { what: `ready behind the front door\n${out}`, timeoutMs: 15_000 });
    const gatewayPid = JSON.parse(fs.readFileSync(runtimeInfoFile, 'utf8')).pid;
    const grandchildPid = Number(fs.readFileSync(pidfile, 'utf8'));
    // No stop(), no signal handler: the supervising process just vanishes.
    host.kill('SIGKILL');
    await waitFor(() => !pidAlive(gatewayPid), { what: 'front door gone after its parent died', timeoutMs: 15_000 });
    await waitFor(() => !pidAlive(grandchildPid), { what: 'Node drained (it reaps its grandchild)', timeoutMs: 15_000 });
    await assert.rejects(httpGet(`http://127.0.0.1:${port}/readyz`), 'the port is released');
  } finally {
    try { host.kill('SIGKILL'); } catch (_) {}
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

test('desktop-bundle-server stages a runnable server tree without the APK', { timeout: 120_000 }, () => {
  const out = tmpdir('desktop-stage-');
  const res = spawnSync(process.execPath, [path.join(ROOT, 'scripts', 'desktop-bundle-server.js'),
    '--out', path.join(out, 'app-server'), '--no-install'], { encoding: 'utf8' });
  assert.equal(res.status, 0, `staging failed: ${res.stderr}`);
  const staged = path.join(out, 'app-server');
  for (const must of ['server.js', 'src/paths/index.js', 'public/air.html', 'public/chat.html',
    'scripts/multicc-router-mcp.js',
    // The offline fallback the voice panel names when the in-app download keeps
    // failing. Without it in the bundle, on-device ASR is unreachable on every
    // standalone install — the exact hole this file exists to close.
    'scripts/setup-local-asr.sh',
    // The portable-git installer the one-click fix and install.sh run on a Mac
    // without the Command Line Tools (src/portable-git.js looks for it here).
    'install-git.sh',
    'src/native/binding.js', 'src/native/voice-ports.js', 'src/native/cdpd-ports.js', 'src/native/ops-process-ports.js',
    'src/native/detached-client-entry.js', 'src/native/ios-udid-ports.js', 'src/native/doctor-http-ports.js',
    'plugins/bridges/telegram-client-adapter.js',
    'skills/multicc-artifact/references/registration-rule.md',
    'package.json', ...MACOS_AGENT_FILES, ...POWERD_FILES, ...LINUX_AGENT_FILES, ...WINDOWS_AGENT_FILES]) {
    assert.ok(fs.existsSync(path.join(staged, must)), `staged tree missing ${must}`);
  }
  for (const retired of ['src/voice/qwen-audio-installer.js', 'src/network/sdk-bridges.js', 'plugins/cron/cron-tasks.js', 'plugins/cron/fanout-migration.js', 'plugins/utils/git-push.js']) {
    assert.equal(fs.existsSync(path.join(staged, retired)), false, `retired Node implementation was packaged: ${retired}`);
  }
  assert.match(fs.readFileSync(path.join(staged, 'src/native/binding.js'), 'utf8'), /native\.cronTasksApi/);
  assert.match(fs.readFileSync(path.join(staged, 'src/native/binding.js'), 'utf8'), /getNative\(\)\.sdkBridgesApi/);
  // The macOS agent installer is run by the server at startup, the powerd
  // installer is run inside the one admin prompt 「关盖运行」 raises, and the ASR
  // fetcher is run by hand: all three must stay executable or they would
  // silently do nothing.
  for (const sh of [...MACOS_AGENT_FILES, ...POWERD_FILES, ...LINUX_AGENT_FILES, ...WINDOWS_AGENT_FILES, 'scripts/setup-local-asr.sh', 'install-git.sh']
    .filter(f => f.endsWith('.sh'))) {
    assert.ok(fs.statSync(path.join(staged, sh)).mode & 0o100, `${sh} must stay executable`);
  }
  // server.js requires every plugins/* module unconditionally at boot; a tree
  // without them dies before /readyz (caught for real by the local smoke run).
  const rootPlugins = require('child_process').execFileSync(
    'git', ['ls-files', 'plugins'], { cwd: ROOT }).toString().trim().split('\n').filter(Boolean);
  for (const rel of rootPlugins) {
    assert.ok(fs.existsSync(path.join(staged, rel)), `staged tree missing ${rel}`);
  }
  assert.equal(fs.existsSync(path.join(staged, 'public', 'multicc.apk')), false, '62MB APK must not ship inside desktop bundles');
  const pkg = JSON.parse(fs.readFileSync(path.join(staged, 'package.json'), 'utf8'));
  assert.ok(pkg.optionalDependencies['sherpa-onnx-node'], 'sherpa becomes optional (graceful ASR degrade)');
  assert.equal(pkg.dependencies['sherpa-onnx-node'], undefined);
  assert.equal(pkg.dependencies['@iarna/toml'], undefined, 'the packaged server uses the native Grok config writer');
  assert.equal(pkg.version, require(path.join(ROOT, 'package.json')).version);
  const { builtinMemoryRules } = require(path.join(staged, 'src/native/binding'));
  for (const [key, reference] of [
    ['DOCS_REGISTRY_RULE', 'multicc-artifact/references/registration-rule.md'],
    ['SECRET_VAULT_RULE', 'multicc-secrets/references/secret-vault-rule.md'],
    ['SHARED_FILES_RULE', 'multicc-workspaces/references/shared-files-rule.md'],
  ]) {
    assert.equal(builtinMemoryRules[key], fs.readFileSync(path.join(staged, 'skills', reference), 'utf8').trim());
  }
});

// A stub repo root is enough for the staging script: it copies these entries and
// only reaches the runtime sanity gate after a successful install.
function stubRepoRoot(dir) {
  fs.writeFileSync(path.join(dir, 'package.json'),
    `${JSON.stringify({ name: 'stub', version: '1.0.0', dependencies: {} }, null, 2)}\n`);
  for (const rel of ['server.js', 'src/paths/index.js', 'public/chat.html', 'public/air.html',
    'scripts/multicc-router-mcp.js', 'scripts/setup-local-asr.sh', 'install-git.sh',
    'src/native/binding.js', 'src/native/voice-ports.js', 'src/native/cdpd-ports.js', 'src/native/ops-process-ports.js',
    'src/native/detached-client-entry.js', 'src/native/ios-udid-ports.js', 'src/native/doctor-http-ports.js', ...MACOS_AGENT_FILES, ...POWERD_FILES, ...LINUX_AGENT_FILES, ...WINDOWS_AGENT_FILES,
    'plugins/bridges/telegram-client-adapter.js',
    'skills/multicc-artifact/references/registration-rule.md',
    'native/core/src/task_planning_status.json']) {
    const file = path.join(dir, rel);
    fs.mkdirSync(path.dirname(file), { recursive: true });
    fs.writeFileSync(file, '');
  }
  const planningAsset = 'native/core/src/task_planning_status.json';
  fs.mkdirSync(path.dirname(path.join(dir, planningAsset)), { recursive: true });
  fs.copyFileSync(path.join(__dirname, '..', planningAsset), path.join(dir, planningAsset));
  return dir;
}

function stageWithStubNpm(body, extraArgs = []) {
  const root = stubRepoRoot(tmpdir('desktop-stage-root-'));
  // These tests exercise npm behavior, including failures. Supply the native
  // staging prerequisite for every target so a missing addon cannot hide npm.
  const fixtureEnv = {};
  {
    const platformIndex = extraArgs.indexOf('--platform');
    const archIndex = extraArgs.indexOf('--arch');
    const platform = platformIndex < 0 ? process.platform : extraArgs[platformIndex + 1];
    const arch = archIndex < 0 ? process.arch : extraArgs[archIndex + 1];
    const prebuilt = path.join(root, 'fixture-prebuilt');
    const dir = path.join(prebuilt, `${platform}-${arch}`);
    fs.mkdirSync(dir, { recursive: true });
    const header = Buffer.alloc(32);
    if (platform === 'darwin') {
      header.writeUInt32LE(0xfeedfacf, 0);
      header.writeUInt32LE(arch === 'arm64' ? 0x0100000c : 0x01000007, 4);
    } else {
      header.set([0x7f, 0x45, 0x4c, 0x46, 2, 1]);
      header.writeUInt16LE(arch === 'arm64' ? 0xb7 : 0x3e, 18);
    }
    fs.writeFileSync(path.join(dir, 'multicc_core.node'), header);
    fixtureEnv.MULTICC_RUST_PREBUILT_DIR = prebuilt;
  }
  const bin = tmpdir('desktop-stage-bin-');
  const npm = path.join(bin, process.platform === 'win32' ? 'npm.cmd' : 'npm');
  fs.writeFileSync(npm, `#!/bin/sh\n${body}\n`);
  fs.chmodSync(npm, 0o755);
  return spawnSync(process.execPath, [path.join(ROOT, 'scripts', 'desktop-bundle-server.js'),
    '--out', path.join(root, 'staged'), '--repo-root', root, '--install', ...extraArgs], {
    encoding: 'utf8',
    env: { ...process.env, ...fixtureEnv, PATH: [bin, ...process.env.PATH.split(path.delimiter)].join(path.delimiter) },
  });
}

test('desktop-bundle-server stages for the target arch, not the build host', { timeout: 60_000 }, () => {
  if (process.platform === 'win32') return; // the stub npm is a POSIX shell script
  const { parseArgs, crossArchNpmEnv } = require(path.join(ROOT, 'scripts', 'desktop-bundle-server.js'));
  assert.equal(parseArgs(['--arch', 'x64', '--platform', 'darwin']).arch, 'x64');
  assert.deepEqual(crossArchNpmEnv({ arch: 'x64', platform: 'darwin' }), {
    npm_config_arch: 'x64', npm_config_cpu: 'x64', npm_config_platform: 'darwin', npm_config_os: 'darwin',
  });
  assert.deepEqual(crossArchNpmEnv({}), {}, 'no target flags must leave the host defaults alone');
  // A typo has to fail here: --arch arn64 would quietly stage for the host and
  // put the host's architecture into the x64 dmg again.
  const bad = spawnSync(process.execPath,
    [path.join(ROOT, 'scripts', 'desktop-bundle-server.js'), '--arch', 'arn64'], { encoding: 'utf8' });
  assert.equal(bad.status, 2);
  assert.match(bad.stderr, /unsupported --arch arn64/);

  // npm's own view of the target is the --os/--cpu flag pair; the npm_config_*
  // environment is what the optional prebuilt packages (sherpa-onnx) resolve
  // against, and what keeps a cross-arch build from staging the host's binary.
  const staged = stageWithStubNpm(
    'mkdir -p node_modules/express\n'
    + 'echo "ARGS:$@"; env | grep -E "^npm_config_(os|cpu|arch|platform)=" | sort',
    ['--arch', 'x64', '--platform', 'darwin']);
  assert.equal(staged.status, 0, staged.stderr);
  assert.match(staged.stdout, /ARGS:install --omit=dev --no-audit --no-fund --os=darwin --cpu=x64/);
  for (const key of ['npm_config_arch=x64', 'npm_config_cpu=x64',
    'npm_config_platform=darwin', 'npm_config_os=darwin']) {
    assert.match(staged.stdout, new RegExp(`^${key}$`, 'm'), `${key} must reach the staged npm`);
  }
});

test('desktop-bundle-server names why npm did not complete', { timeout: 60_000 }, () => {
  if (process.platform === 'win32') return; // the stub npm is a POSIX shell script
  const killed = stageWithStubNpm('kill -TERM $$');
  assert.equal(killed.status, 1);
  // Signal death leaves status null; "failed with status null" named no cause and
  // sent three desktop release runs chasing an OOM that never happened.
  assert.match(killed.stderr, /npm install never completed \(killed by signal SIGTERM\)/);
  const exited = stageWithStubNpm('exit 3');
  assert.equal(exited.status, 1);
  assert.match(exited.stderr, /npm install failed with status 3/);
});

test('desktop-bundle-server spawns npm through a shell on Windows', () => {
  const src = fs.readFileSync(path.join(ROOT, 'scripts', 'desktop-bundle-server.js'), 'utf8');
  // Node >= 20.12 rejects .cmd/.bat without shell: true, so windows-latest never
  // even started the install. Only that runner can exercise it; pin the source.
  assert.match(src, /const win = process\.platform === 'win32';/);
  assert.match(src, /shell: win,/);
});

// ── gates: MULTICC_DESKTOP server-side behavior ─────────────────────────────

function writeBundleFile(resources, rel, content = '') {
  const file = path.join(resources, rel);
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, content);
}

function dependencyFixture(resources) {
  writeBundleFile(resources, 'app-server/server.js');
  writeBundleFile(resources, 'app-server/package.json', JSON.stringify({ dependencies: {
    'cli-provider-router': '0.5.1',
  } }));
  writeBundleFile(resources, 'app-server/node_modules/@iarna/toml/index.js',
    'exports.parse = () => ({ value: 1 });');
  writeBundleFile(resources, 'app-server/node_modules/cli-provider-router/index.js',
    "require('@iarna/toml'); exports.API_VERSION = '1.1.0';");
  for (const rel of ['launcher/standalone-cli.js', 'launcher/standalone-launcher.js']) {
    writeBundleFile(resources, rel);
  }
  // Labelled ELF header for non-executing copier/architecture tests only.
  // The executing smoke below replaces it with a real host addon.
  writeBundleFile(resources, 'bundle-manifest.json', JSON.stringify({ platform: 'linux', arch: 'x64' }));
  const header = Buffer.alloc(32);
  header.set([0x7f, 0x45, 0x4c, 0x46, 2, 1]);
  header.writeUInt16LE(0x3e, 18);
  writeBundleFile(resources, 'app-server/native/prebuilt/linux-x64/multicc_core.node', header);
  const nodeBin = process.platform === 'win32' ? 'runtime/node.exe' : 'runtime/bin/node';
  writeBundleFile(resources, nodeBin);
  return path.join(resources, nodeBin);
}

test('packaged dependency gate rejects missing modules and build-host fallback resolution', t => {
  const resources = tmpdir('desktop-deps-');
  t.after(() => fs.rmSync(resources, { recursive: true, force: true }));
  dependencyFixture(resources);
  const server = path.join(resources, 'app-server');
  assert.equal(verifyServerDependencies(server).length, 1);
  fs.rmSync(path.join(server, 'node_modules/cli-provider-router'), { recursive: true });
  assert.throws(() => verifyServerDependencies(server), /cli-provider-router.*missing/);
  // A development checkout can make a broken installed tree appear healthy:
  // Node searches ancestors. Such a package must never satisfy this gate.
  // Use a fresh tree because Node caches successful resolutions from above.
  const fallback = tmpdir('desktop-deps-fallback-');
  t.after(() => fs.rmSync(fallback, { recursive: true, force: true }));
  dependencyFixture(fallback);
  fs.rmSync(path.join(fallback, 'app-server/node_modules/cli-provider-router'), { recursive: true });
  writeBundleFile(fallback, 'node_modules/cli-provider-router/index.js', "exports.API_VERSION = '1.1.0';");
  assert.throws(() => verifyServerDependencies(path.join(fallback, 'app-server')), /cli-provider-router.*outside its node_modules/);
});

test('packaged dependency gate checks cross-arch trees and detects transitive load failures', t => {
  const resources = tmpdir('desktop-deps-smoke-');
  t.after(() => fs.rmSync(resources, { recursive: true, force: true }));
  const runtime = dependencyFixture(resources);
  assert.equal(verifyDesktopResources({ resourcesDir: resources, execute: false }).executed, false);
  writeBundleFile(resources, 'bundle-manifest.json', JSON.stringify({ platform: process.platform, arch: process.arch }));
  const { stageRustKernels } = require('../scripts/stage-rust-kernels');
  const rustFile = stageRustKernels({ repoRoot: ROOT, out: path.join(resources, 'app-server'), logger: { log() {} } });
  fs.cpSync(path.join(ROOT, 'src/native'), path.join(resources, 'app-server/src/native'), { recursive: true });
  assert.ok(fs.existsSync(path.join(resources, 'app-server/src/native/sqlite-ports.js')), 'packaged native ports include SQLite');
  if (process.platform === 'win32') fs.copyFileSync(process.execPath, runtime);
  else {
    // Homebrew Node relies on dylibs relative to its real executable; copying
    // just that executable to a temp tree cannot run it on macOS.
    fs.unlinkSync(runtime);
    fs.symlinkSync(process.execPath, runtime);
  }
  assert.equal(verifyDesktopResources({ resourcesDir: resources }).executed, true);
  // A host addon must not mask a broken packaged addon.
  const binary = fs.readFileSync(rustFile);
  const hostAddon = path.join(resources, 'host-addon.node');
  fs.writeFileSync(hostAddon, binary);
  // Retain the platform/CPU header, but invalidate the loader's file type.
  const damaged = Buffer.from(binary);
  if (process.platform === 'darwin') damaged.writeUInt32LE(0, 12);
  else if (process.platform === 'win32') damaged.writeUInt16LE(0, damaged.readUInt32LE(0x3c) + 24);
  else damaged.writeUInt16LE(0, 16);
  fs.writeFileSync(rustFile, damaged);
  const result = spawnSync(process.execPath, ['-e',
    'require(process.argv[1]).verifyDesktopResources({resourcesDir:process.argv[2]})',
    path.join(ROOT, 'scripts/desktop-verify-resources.js'), resources], {
    encoding: 'utf8', env: { ...process.env, MULTICC_RUST_ADDON: hostAddon },
  });
  assert.notEqual(result.status, 0);
  assert.match(result.stderr, /smoke failed:[\s\S]*Rust SQLite/);
  fs.writeFileSync(rustFile, binary);
  writeBundleFile(resources, 'app-server/node_modules/cli-provider-router/index.js',
    "require('./missing-transitive'); exports.API_VERSION = '1.1.0';");
  assert.throws(() => verifyDesktopResources({ resourcesDir: resources }), /smoke failed:[\s\S]*missing-transitive/);
  fs.rmSync(path.join(resources, 'app-server/node_modules/@iarna/toml'), { recursive: true });
  writeBundleFile(resources, 'app-server/node_modules/cli-provider-router/index.js',
    "require('@iarna/toml'); exports.API_VERSION = '1.1.0';");
  assert.throws(() => verifyDesktopResources({ resourcesDir: resources }), /smoke failed:[\s\S]*@iarna\/toml/);
});

test('packaged Rust gate rejects missing and wrong-target addons without executing them', t => {
  const resources = tmpdir('desktop-rust-gate-');
  t.after(() => fs.rmSync(resources, { recursive: true, force: true }));
  dependencyFixture(resources);
  const rustFile = path.join(resources, 'app-server/native/prebuilt/linux-x64/multicc_core.node');
  fs.rmSync(rustFile);
  assert.throws(() => verifyDesktopResources({ resourcesDir: resources, execute: false }), /missing Rust SQLite/);
  const header = Buffer.alloc(32);
  header.writeUInt32LE(0xfeedfacf, 0); header.writeUInt32LE(0x01000007, 4);
  fs.writeFileSync(rustFile, header);
  assert.throws(() => verifyDesktopResources({ resourcesDir: resources, execute: false }), /平台或架构不匹配/);
  header.fill(0); header.set([0x7f, 0x45, 0x4c, 0x46, 2, 1]); header.writeUInt16LE(0xb7, 18);
  fs.writeFileSync(rustFile, header);
  assert.throws(() => verifyDesktopResources({ resourcesDir: resources, execute: false }), /平台或架构不匹配/);
});

test('extraResources preserves server dependencies with the real electron-builder copier', async t => {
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
    dependencyFixture(source);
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
    assert.ok(fs.existsSync(path.join(broken, 'app-server/server.js')));
    assert.equal(fs.existsSync(path.join(broken, 'app-server/node_modules')), false,
      'the old config copies code but silently drops the entire dependency directory');
    assert.throws(() => verifyServerDependencies(path.join(broken, 'app-server')), /missing/);

    const packaged = path.join(root, 'packaged');
    await copier.copyFiles(copier.getFileMatchers(require(path.join(DESKTOP, 'package.json')).build,
      'extraResources', packaged, options));
    assert.equal(verifyDesktopResources({ resourcesDir: packaged, execute: false }).dependencies.length, 1);
    const hook = require('../desktop/after-pack');
    const context = { appOutDir: packaged, arch: 1,
      packager: { getResourcesDir: dir => dir,
        platform: { nodeName: process.platform === 'win32' ? 'linux' : 'win32' } } };
    assert.equal(hook(context).dependencies.length, 1, 'local packaging runs the gate too');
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
    assert.throws(() => hook({ ...context, appOutDir: broken }), /missing/);
    assert.equal(fs.existsSync(path.join(packaged, 'must-not-ship.txt')), false);
    assert.equal(fs.existsSync(path.join(packaged, 'app-server/app-server')), false);
  } finally { fs.rmSync(root, { recursive: true, force: true }); }
});

function fakeApp() {
  const handlers = {};
  return {
    handlers,
    app: {
      post: (p, h) => { handlers[`POST ${p}`] = h; },
      get: (p, h) => { handlers[`GET ${p}`] = h; },
    },
  };
}

function fakeRouteRes() {
  const res = { statusCode: 200, body: null };
  res.status = c => { res.statusCode = c; return res; };
  res.json = b => { res.body = b; return res; };
  return res;
}

function withEnv(vars, fn) {
  const saved = {};
  return async () => {
    for (const [k, v] of Object.entries(vars)) { saved[k] = process.env[k]; if (v === undefined) delete process.env[k]; else process.env[k] = v; }
    try { await fn(); } finally {
      for (const [k, v] of Object.entries(saved)) { if (v === undefined) delete process.env[k]; else process.env[k] = v; }
    }
  };
}

test('restart route: desktop waits for Rust supervisor before requesting respawn', withEnv({ MULTICC_DESKTOP: '1' }, async () => {
  const { createServerRestartRoute } = require(path.join(ROOT, 'src', 'native', 'binding.js')).serverRestartRoute;
  let exited = null;
  const spawns = [];
  const { app, handlers } = fakeApp();
  createServerRestartRoute({
    chatSessions: new Map(),
    spawn: (...a) => { spawns.push(a); return { on: () => {}, unref: () => {} }; },
    rootDir: ROOT,
    scheduleRestart: async () => ({ mode: 'desktop' }),
    getShuttingDown: () => false,
    desktopExit: reason => { exited = reason; },
  }).mountRoutes(app);

  const res = fakeRouteRes();
  handlers['POST /api/restart']({ id: 'r1' }, res);
  await new Promise(r => setTimeout(r, 350));
  assert.equal(res.statusCode, 202);
  assert.equal(res.body.mode, 'desktop');
  assert.equal(exited, 'restart');
  assert.equal(spawns.length, 0, 'no detached /bin/bash re-launcher in desktop mode');

  // second call while the scheduled exit is pending → 409 debounce
  const res2 = fakeRouteRes();
  handlers['POST /api/restart']({ id: 'r2' }, res2);
  assert.equal(res2.statusCode, 409);

  const res3 = fakeRouteRes();
  handlers['POST /api/desktop-shutdown']({ id: 'r3' }, res3);
  assert.equal(res3.statusCode, 202);
}));

test('desktop-shutdown route: 404 outside desktop mode, 409 while already shutting down', withEnv({ MULTICC_DESKTOP: undefined }, async () => {
  const { createServerRestartRoute } = require(path.join(ROOT, 'src', 'native', 'binding.js')).serverRestartRoute;
  let shuttingDown = false;
  const { app, handlers } = fakeApp();
  createServerRestartRoute({
    chatSessions: new Map(), spawn: () => ({}), rootDir: ROOT,
    getShuttingDown: () => shuttingDown,
    desktopExit: () => { shuttingDown = true; },
  }).mountRoutes(app);
  const res = fakeRouteRes();
  handlers['POST /api/desktop-shutdown']({ id: 'r1' }, res);
  assert.equal(res.statusCode, 404, 'route must not exist for non-desktop installs');

  // same construction, desktop on: first call 202, second (already draining) 409
  const { app: app2, handlers: h2 } = fakeApp();
  let sd = false;
  createServerRestartRoute({
    chatSessions: new Map(), spawn: () => ({}), rootDir: ROOT,
    getShuttingDown: () => sd,
    desktopExit: () => { sd = true; },
    isDesktopMode: () => true,
  }).mountRoutes(app2);
  const ok = fakeRouteRes();
  h2['POST /api/desktop-shutdown']({ id: 'r2' }, ok);
  await new Promise(r => setImmediate(r));
  assert.equal(ok.statusCode, 202);
  const conflict = fakeRouteRes();
  h2['POST /api/desktop-shutdown']({ id: 'r3' }, conflict);
  assert.equal(conflict.statusCode, 409);
}));

test('update route: desktop installs refuse git-based self-update', withEnv({ MULTICC_DESKTOP: '1' }, async () => {
  const { createUpdateRoute } = require(path.join(ROOT, 'src', 'native', 'binding')).updateRoute;
  const { app, handlers } = fakeApp();
  createUpdateRoute({
    chatSessions: new Map(), spawn: () => ({}), rootDir: ROOT, getShuttingDown: () => false,
  }).mountRoutes(app);
  const res = fakeRouteRes();
  handlers['POST /api/update']({ id: 'u1', body: {} }, res);
  assert.equal(res.statusCode, 409);
  assert.equal(res.body.code, 'DESKTOP_UPDATE_UNSUPPORTED');
}));

test('update route: a desktop shell staging the standalone tree still reports kind "desktop" and refuses', withEnv({ MULTICC_DESKTOP: '1', MULTICC_DESKTOP_SHELL: '1' }, async () => {
  // The packaged app really does carry launcher/ + runtime/ (that is how it
  // runs the same server a standalone install ships), so the old layout-only
  // detection saw "standalone" and ran install.sh with --dir <folder holding
  // MultiCC.app>. The shell marker is what keeps that from happening.
  const base = tmpdir('multicc-desktop-shell-');
  const resources = path.join(base, 'MultiCC.app', 'Contents', 'Resources');
  const rootDir = path.join(resources, 'app-server');
  fs.mkdirSync(path.join(resources, 'launcher'), { recursive: true });
  fs.mkdirSync(path.join(resources, 'runtime', 'bin'), { recursive: true });
  fs.writeFileSync(path.join(resources, 'launcher', 'standalone-cli.js'), '');
  fs.writeFileSync(path.join(resources, 'runtime', 'bin', 'node'), '', { mode: 0o755 });

  const { createUpdateRoute } = require(path.join(ROOT, 'src', 'native', 'binding')).updateRoute;
  const { app, handlers } = fakeApp();
  const spawned = [];
  createUpdateRoute({
    chatSessions: new Map(),
    spawn: (...args) => { spawned.push(args); return { unref() {}, on() {}, pid: 1 }; },
    rootDir,
    getShuttingDown: () => false,
  }).mountRoutes(app);

  const status = fakeRouteRes();
  handlers['GET /api/update/status']({ id: 's1' }, status);
  assert.equal(status.body.kind, 'desktop');

  const res = fakeRouteRes();
  handlers['POST /api/update']({ id: 'u1', body: {} }, res);
  assert.equal(res.statusCode, 409);
  assert.equal(res.body.code, 'DESKTOP_UPDATE_UNSUPPORTED');
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(spawned.length, 0, 'install.sh must never run from inside the desktop shell');
}));

test('host-env honors MULTICC_ENV_FILE for read and write', withEnv({ MULTICC_ENV_FILE: undefined }, async () => {
  const dir = tmpdir('desktop-envfile-');
  const file = path.join(dir, 'multicc.env');
  process.env.MULTICC_ENV_FILE = file;
  const hostEnv = require(path.join(ROOT, 'src', 'native', 'binding')).hostEnv;
  assert.equal(hostEnv.envPath(), file);
  hostEnv.writeEnvFile({ VAPID_PUBLIC_KEY: 'pub-1' });
  assert.equal(fs.readFileSync(file, 'utf8').trim(), 'VAPID_PUBLIC_KEY=pub-1');
  assert.equal(hostEnv.readEnvFile().VAPID_PUBLIC_KEY, 'pub-1');
  hostEnv.writeEnvFile({ VAPID_PUBLIC_KEY: 'pub-2' });
  assert.equal(hostEnv.readEnvFile().VAPID_PUBLIC_KEY, 'pub-2');
  fs.writeFileSync(file, '# keep\nDUP=first\n\n  DUP = second  \nREMOVE=yes\n');
  assert.equal(hostEnv.readEnvFile().DUP, 'second');
  const parentMode = fs.statSync(dir).mode & 0o777;
  hostEnv.writeEnvFile({ DUP: 'both', REMOVE: null, ADDED: 42 });
  assert.equal(fs.readFileSync(file, 'utf8'), '# keep\nDUP=both\nDUP=both\nADDED=42\n');
  if (process.platform !== 'win32') {
    assert.equal(fs.statSync(dir).mode & 0o777, parentMode);
    assert.equal(fs.statSync(file).mode & 0o777, 0o600);
  }
}));

// ── static: security posture, purity, packaging, workflow, icon ─────────────

// A clean macOS home has to compile both Swift architectures without a module cache.
const stagingDeadline = process.platform === 'darwin' ? 480_000 : 180_000;
test('desktop-stage-standalone stages the same Resources tree a package ships', { timeout: stagingDeadline + 15_000 }, async () => {
  const out = tmpdir('desktop-stage-res-');
  const child = spawn(process.execPath, [path.join(ROOT, 'scripts', 'desktop-stage-standalone.js'),
    '--out', out, '--no-install', '--no-runtime'], { detached: process.platform !== 'win32', stdio: ['ignore', 'pipe', 'pipe'] });
  let stderr = '', expired = false;
  child.stderr.on('data', chunk => { stderr += chunk; });
  child.stdout.resume();
  const res = await new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      expired = true;
      if (process.platform === 'win32') spawnSync('taskkill', ['/PID', String(child.pid), '/T', '/F'], { stdio: 'ignore' });
      else { try { process.kill(-child.pid, 'SIGKILL'); } catch (_) {} }
    }, stagingDeadline);
    child.once('error', error => { clearTimeout(timer); reject(error); });
    child.once('close', status => { clearTimeout(timer); resolve({ status, stderr }); });
  });
  assert.equal(expired, false, `desktop staging exceeded ${stagingDeadline} ms: ${stderr.slice(-2000)}`);
  assert.equal(res.status, 0, `staging failed: ${res.stderr}`);
  for (const must of ['app-server/server.js', 'app-server/public/air.html',
    'launcher/standalone-launcher.js', 'launcher/standalone-cli.js',
    'launcher/lib/backend-supervisor.js', 'launcher/lib/desktop-env.js',
    'bundle-manifest.json']) {
    assert.ok(fs.existsSync(path.join(out, must)), `staged resources missing ${must}`);
  }
  assert.equal(fs.existsSync(path.join(out, 'runtime')), false, '--no-runtime stages no runtime');
  const manifest = JSON.parse(fs.readFileSync(path.join(out, 'bundle-manifest.json'), 'utf8'));
  assert.equal(manifest.name, 'multicc-standalone');
  assert.equal(manifest.version, require(path.join(ROOT, 'package.json')).version);
  assert.equal(manifest.nodeRuntime, 'none');
  // The bundle root is a package thing: inside an .app those paths do not
  // exist, so the desktop tree must not carry a half-valid copy of them.
  for (const bundleOnly of ['multicc', 'multicc.cmd', 'MultiCC.app']) {
    assert.equal(fs.existsSync(path.join(out, bundleOnly)), false, `${bundleOnly} belongs to a package, not the shell`);
  }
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
  assert.match(src, /shell\.openExternal/);
  assert.match(src, /before-quit/, 'teardown hook exists');
  assert.doesNotMatch(src, /loadURL\(\s*['"]https?:\/\/(?!127\.0\.0\.1)/, 'no remote page loads');
  // The shell runs the staged standalone tree: its backend child is the
  // bundled runtime, and a packaged app without one is a broken build rather
  // than a reason to silently fall back to Electron's Node.
  assert.match(src, /gatewayLaunch\(\{ serverEntry: desktopEnv\.serverEntry, node: desktopEnv\.runtimeNode/,
    'the backend runs behind the Rust front door, on the runtime staged inside the app');
  assert.doesNotMatch(src, /node: process\.execPath/,
    'Electron\'s own Node is not the server runtime in a packaged app');
  assert.doesNotMatch(src, /execPath:/, 'nothing starts server.js without the front door');
  assert.match(src, /missing-runtime/, 'a packaged app with no bundled runtime must say so');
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
    filter: ['app-server/**/*', 'runtime/**/*', 'launcher/**/*', 'bundle-manifest.json'] }]);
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

test('desktop-release workflow: three native runners, publishes before Android, secrets only as env', () => {
  const wf = fs.readFileSync(path.join(ROOT, '.github', 'workflows', 'desktop-release.yml'), 'utf8');
  for (const os of ['macos-latest', 'windows-latest', 'ubuntu-latest']) {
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
  assert.match(wfCode, /gh release create.*desktop-out\/\*/, '桌面与 standalone 一起创建 Release');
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
  // One staged app-server tree belongs to one arch: the x64 dmg once shipped an
  // arm64 native ASR binary because a single tree (staged on the arm64 runner)
  // served both mac dmgs. Staging/packaging per arch plus the arch gate is what
  // makes that impossible, so pin all three.
  assert.match(wf, /for arch in \$\{\{ matrix\.archs \}\}/);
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
  assert.match(wf, /packaged app carries the standalone tree/);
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
  assert.match(wf, /needs: \[core-tests, clean-install, rust-kernels, build, standalone, service\]/);
  const service = wf.slice(wf.indexOf('  service:\n'), wf.indexOf('  standalone:\n'));
  assert.match(service, /cargo build --locked --release/);
  assert.match(service, /stage-rust-runtime\.sh/);
  assert.match(service, /production-workers\.py/);
  assert.doesNotMatch(service, /actions\/setup-node|npm (?:ci|install|start)/);
  assert.match(wf, /multicc-standalone-\$\{VERSION\}-darwin-x64\.tar\.gz/);
  assert.match(wf, /multicc-standalone-\$\{VERSION\}-linux-arm64\.tar\.gz/);
  assert.match(wf, /multicc-standalone-\$\{VERSION\}-win32-x64\.zip/);
  assert.match(wf, /Smoke the Windows one-click installer/);
  assert.match(wf, /\.\/install\.ps1 -From \$archive/,
    'the Windows runner must execute the same native installer users receive');
});

test('desktop icon is a square PNG of at least 512px', () => {
  const icon = fs.readFileSync(path.join(DESKTOP, 'build', 'icon.png'));
  assert.equal(icon.readUInt32BE(0).toString(16), '89504e47', 'PNG magic');
  const width = icon.readUInt32BE(16);
  const height = icon.readUInt32BE(20);
  assert.ok(width >= 512 && height >= 512, `icon too small: ${width}x${height}`);
  assert.equal(width, height, 'electron-builder wants a square source icon');
});

#!/usr/bin/env node
'use strict';

// Boot an extracted standalone bundle through the same entry a user runs.
// The build host's Node runs this smoke driver only.
const fs = require('fs');
const net = require('net');
const os = require('os');
const path = require('path');
const { spawnSync } = require('child_process');

const DEFAULT_TIMEOUT_MS = 120_000;

function parseArgs(argv) {
  const args = { bundle: null, timeoutMs: DEFAULT_TIMEOUT_MS, keepData: false, help: false };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === '--bundle') args.bundle = argv[++i];
    else if (arg === '--timeout-ms') args.timeoutMs = Number.parseInt(argv[++i], 10);
    else if (arg === '--keep-data') args.keepData = true;
    else if (arg === '--help' || arg === '-h') args.help = true;
    else { console.error(`unknown argument: ${arg}`); process.exit(2); }
  }
  if (!args.bundle) { console.error('--bundle <dir> is required'); process.exit(2); }
  return args;
}

// macOS keeps Resources inside the .app; every other platform has Resources/ at
// the bundle root. Both are what the wrapper scripts next to them point at.
function resolveBundleLayout(bundleDir) {
  const appResources = path.join(bundleDir, 'MultiCC.app', 'Contents', 'Resources');
  const resources = fs.existsSync(appResources) ? appResources : path.join(bundleDir, 'Resources');
  const win = process.platform === 'win32';
  const entry = path.join(bundleDir, win ? 'multicc.cmd' : 'multicc');
  return { resources, entry, win };
}

// A port of our own. The default 3000 may be served by another MultiCC on this
// machine (a dev box, a second bundle) — and then "the server answered after
// we stopped it" is a statement about that other server, not about this bundle.
function pickPort() {
  return new Promise((resolve, reject) => {
    const probe = net.createServer();
    probe.unref();
    probe.once('error', reject);
    probe.listen(0, '127.0.0.1', () => {
      const { port } = probe.address();
      probe.close(() => resolve(port));
    });
  });
}

function pidAlive(pid) {
  if (!Number.isInteger(pid) || pid <= 0) return false;
  try { process.kill(pid, 0); return true; }
  catch (error) { return error && error.code === 'EPERM'; }
}

function runLauncher({ entry, win, args, env, timeoutMs }) {
  const options = { encoding: 'utf8', cwd: path.dirname(entry), env, timeout: timeoutMs };
  return win
    ? spawnSync(process.env.ComSpec || 'cmd.exe', ['/d', '/c', path.basename(entry), ...args], options)
    : spawnSync(entry, args, options);
}

async function waitForReady({ infoFile, deadlineMs, fetchImpl = fetch }) {
  let last = null;
  while (Date.now() < deadlineMs) {
    let info = null;
    try { info = JSON.parse(fs.readFileSync(infoFile, 'utf8')); } catch (_) {}
    if (info && info.origin) {
      try {
        const res = await fetchImpl(`${info.origin}/readyz`, { cache: 'no-store', signal: AbortSignal.timeout(2_000) });
        await res.arrayBuffer();
        if (res.status === 200) return info;
        last = `readyz ${res.status}`;
      } catch (error) { last = error.message; }
    }
    await new Promise(resolve => setTimeout(resolve, 500));
  }
  throw new Error(`the bundle never became ready${last ? ` (last: ${last})` : ''}`);
}

async function smokeBundle({ bundleDir, timeoutMs = DEFAULT_TIMEOUT_MS, keepData = false, logger = console } = {}) {
  const layout = resolveBundleLayout(bundleDir);
  fs.accessSync(layout.entry);
  require('./standalone-native-resources').auditNativeResources(layout.resources);

  // Data goes to a throwaway home: the smoke must not read or write the real
  // user's sessions, and removing it proves the bundle keeps state outside
  // its own (read-only) tree.
  const home = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-standalone-smoke-'));
  // Do not autostart the detached per-user cdpd daemon into this throwaway home:
  // on Windows its cwd/lock inside <home>\.multicc\cdpd keeps fs.rmSync(home)
  // failing with EBUSY after the server itself has stopped cleanly.
  const env = {
    ...process.env,
    HOME: home,
    USERPROFILE: home,
    MULTICC_STANDALONE_HOME: home,
    MULTICC_CDP_AUTOSTART: '0',
    ACCESS_TOKEN: 'standalone-smoke-access-token',
  };
  const infoFile = path.join(home, 'desktop-runtime.json');
  const result = { home, origin: null, steps: [] };
  const record = step => { result.steps.push(step); logger.log(`[standalone-smoke] ${step}`); };

  try {
    const port = await pickPort();
    record(`start on port ${port}`);
    const started = runLauncher({
      ...layout, args: ['start', '--no-open', '--port', String(port)], env, timeoutMs,
    });
    if (started.status !== 0) {
      throw new Error(`--start failed (${started.status}): ${(started.stderr || started.stdout || '').trim()}`);
    }

    const info = await waitForReady({ infoFile, deadlineMs: Date.now() + timeoutMs });
    result.origin = info.origin;
    record(`ready at ${info.origin} (pid ${info.pid})`);

    const chat = await fetch(`${info.origin}/chat.html`, { cache: 'no-store', redirect: 'manual', headers: { authorization: 'Bearer standalone-smoke-access-token' } });
    await chat.arrayBuffer();
    if (chat.status !== 200) throw new Error(`the web UI did not load: HTTP ${chat.status}`);
    record('web UI served');

    const status = runLauncher({ ...layout, args: ['status', '--json'], env, timeoutMs });
    const state = status.status === 0 ? JSON.parse(status.stdout) : {};
    if (state.running !== true || state.pid !== info.pid || state.dataDir !== home) {
      throw new Error(`--status did not report a running server: ${(status.stdout || '').trim()}`);
    }
    record('status reports running');

    const stopped = runLauncher({ ...layout, args: ['stop'], env, timeoutMs });
    if (stopped.status !== 0) {
      throw new Error(`--stop failed (${stopped.status}): ${(stopped.stderr || stopped.stdout || '').trim()}`);
    }
    const after = runLauncher({ ...layout, args: ['status', '--json'], env, timeoutMs });
    if (after.status !== 0 || JSON.parse(after.stdout).running !== false) {
      throw new Error(`the server is still running after --stop: ${(after.stdout || '').trim()}`);
    }
    // Both halves matter: the supervisor must agree it stopped, and the process
    // it was supervising must be gone (a status file that forgets a live server
    // is exactly the "stop did nothing" bug this smoke exists for).
    const exited = () => !pidAlive(info.pid) && !pidAlive(state.launcherPid);
    for (let i = 0; i < 30 && !exited(); i += 1) {
      await new Promise(resolve => setTimeout(resolve, 100));
    }
    if (!exited()) throw new Error(`launcher ${state.launcherPid} or gateway ${info.pid} survived stop`);
    try {
      await fetch(`http://127.0.0.1:${port}/readyz`, { cache: 'no-store', signal: AbortSignal.timeout(2_000) });
      throw new Error(`port ${port} still answers /readyz after --stop`);
    } catch (error) {
      if (/still answers/.test(error.message)) throw error;
    }
    record('stopped cleanly');
    result.ok = true;
    return result;
  } finally {
    // A failed readiness probe can leave the supervisor retrying forever.
    // Stop our private instance while its pid and control files still exist.
    if (!result.ok) runLauncher({ ...layout, args: ['stop'], env, timeoutMs });
    if (!keepData) fs.rmSync(home, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
  }
}

function main(argv = process.argv.slice(2)) {
  const args = parseArgs(argv);
  if (args.help) {
    console.log('usage: standalone-smoke.js --bundle <bundle-dir> [--timeout-ms <n>] [--keep-data]');
    return 0;
  }
  return smokeBundle({
    bundleDir: path.resolve(args.bundle),
    timeoutMs: args.timeoutMs,
    keepData: args.keepData,
  }).then(result => {
    console.log(`[standalone-smoke] PASS — ${result.steps.join(' → ')}`);
    return 0;
  }).catch(error => {
    console.error(`[standalone-smoke] FAIL — ${error.message}`);
    return 1;
  });
}

if (require.main === module) {
  main().then(code => { if (code) process.exit(code); });
}

module.exports = { main, parseArgs, resolveBundleLayout, smokeBundle, waitForReady };

'use strict';

const assert = require('node:assert/strict');
const test = require('node:test');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { EventEmitter } = require('node:events');
const { spawnSync } = require('node:child_process');
const {
  RESTART_EXEC_COMMAND,
  RESTART_SHELL_COMMAND,
  preflightRestart,
  writeRestartScript,
  scheduleDetachedRestart,
  resolveRestartBinaries,
  requestRustRestart,
} = require('../src/native/binding').serverRestart;

test('restart request asynchronously sends its configuration over stdin and returns the exit status', async () => {
  const child = new EventEmitter();
  child.stdin = new EventEmitter();
  let input;
  child.stdin.end = value => { input = JSON.parse(value); };
  let executable, argumentsUsed, optionsUsed;
  const result = requestRustRestart({ binary: '/fixture/supervisor', origin: 'http://127.0.0.1:3000',
    expectedPids: [42], port: 3000, token: 'fixture-token', spawn: (binary, args, options) => {
      executable = binary; argumentsUsed = args; optionsUsed = options; return child;
    } });
  assert.equal(executable, '/fixture/supervisor');
  assert.deepEqual(argumentsUsed, ['--request']);
  assert.deepEqual(optionsUsed.stdio, ['pipe', 'inherit', 'inherit']);
  assert.deepEqual(input, { origin: 'http://127.0.0.1:3000', expected_pids: [42], port: 3000, token: 'fixture-token' });
  child.emit('close', 0);
  assert.equal(await result, 0);

  const failedChild = new EventEmitter();
  failedChild.stdin = new EventEmitter();
  failedChild.stdin.end = () => {};
  const failed = requestRustRestart({ binary: '/fixture/supervisor', origin: 'http://127.0.0.1:3000',
    expectedPids: [42], spawn: () => failedChild });
  failedChild.emit('close', 7);
  assert.equal(await failed, 7, 'the caller receives a failed supervisor exit status');
});

function createReadableManager() {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-restart-contract-'));
  const manager = path.join(root, 'multicc');
  fs.writeFileSync(manager, '#!/bin/bash\nprintf "%s" "$1" > restart-result\n', { mode: 0o600 });
  return { root, manager };
}

function createChild() {
  const child = new EventEmitter();
  child.unrefCount = 0;
  child.unref = () => { child.unrefCount += 1; };
  return child;
}

test('restart command explicitly invokes bash and does not require an executable manager bit', () => {
  assert.match(RESTART_EXEC_COMMAND, /exec \.\/multicc restart/);
  assert.match(RESTART_EXEC_COMMAND, /exec \/bin\/bash \.\/multicc restart/);
  assert.equal(RESTART_SHELL_COMMAND, 'sleep 2 && ' + RESTART_EXEC_COMMAND);

  const { root, manager } = createReadableManager();
  assert.equal((fs.statSync(manager).mode & 0o111), 0, 'fixture intentionally has no executable bit');
  const result = spawnSync('/bin/sh', ['-c', RESTART_EXEC_COMMAND], { cwd: root, encoding: 'utf8' });
  assert.equal(result.status, 0, result.stderr);
  assert.equal(fs.readFileSync(path.join(root, 'restart-result'), 'utf8'), 'restart');
});

test('preflight rejects a missing, non-file, or unreadable manager before spawn', () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-restart-preflight-'));
  assert.throws(
    () => preflightRestart({ rootDir: root }),
    error => error && error.code === 'RESTART_MANAGER_MISSING',
  );

  const fakeBase = {
    constants: { R_OK: 4, X_OK: 1 },
    statSync(target) {
      if (target === '/bin/bash') return { isFile: () => true };
      return { isFile: () => false };
    },
    accessSync() {},
  };
  assert.throws(
    () => preflightRestart({ rootDir: '/srv/multicc', fsImpl: fakeBase }),
    error => error && error.code === 'RESTART_MANAGER_INVALID',
  );

  const unreadable = {
    ...fakeBase,
    statSync() { return { isFile: () => true }; },
    accessSync(target, mode) {
      if (target.endsWith('/multicc') && mode === this.constants.R_OK) {
        const error = new Error('permission denied');
        error.code = 'EACCES';
        throw error;
      }
    },
  };
  assert.throws(
    () => preflightRestart({ rootDir: '/srv/multicc', fsImpl: unreadable }),
    error => error && error.code === 'RESTART_MANAGER_UNREADABLE',
  );
});

test('preflight requires an executable regular-file bash', () => {
  const fakeFs = {
    constants: { R_OK: 4, X_OK: 1 },
    statSync(target) {
      return { isFile: () => target !== '/bin/bash' };
    },
    accessSync() {},
  };
  assert.throws(
    () => preflightRestart({ rootDir: '/srv/multicc', fsImpl: fakeFs }),
    error => error && error.code === 'RESTART_BASH_INVALID',
  );

  fakeFs.statSync = () => ({ isFile: () => true });
  fakeFs.accessSync = (target, mode) => {
    if (target === '/bin/bash' && mode === fakeFs.constants.X_OK) throw new Error('not executable');
  };
  assert.throws(
    () => preflightRestart({ rootDir: '/srv/multicc', fsImpl: fakeFs }),
    error => error && error.code === 'RESTART_BASH_UNUSABLE',
  );
});

test('server composition returns 202 scheduled and resets debounce on scheduling failure', () => {
  // The Rust owner retains scheduling, rollback and the response contract.
  const routeSrc = fs.readFileSync(path.join(__dirname, '..', 'native', 'addon', 'src', 'server_restart_route.rs'), 'utf8');
  const hostSrc = fs.readFileSync(path.join(__dirname, '..', 'server.js'), 'utf8');
  assert.match(routeSrc, /dep\(p, c"scheduleRestart"\)\?\.call_plain\(&\[options\]\)/);
  assert.match(routeSrc, /c"catch"[\s\S]*?failure\(p, a\[0\], false\)/);
  assert.match(routeSrc, /fn failure[\s\S]*?c"scheduled", flag\(p, false\)[\s\S]*?reply\(\s*p,\s*503/);
  assert.match(routeSrc, /if let Err\(error\) = scheduled \{\s*return failure\(p, caught_value\(p, error\)\?, true\)/);
  assert.match(routeSrc, /reply\(\s*p,\s*202[\s\S]*?"ok"[\s\S]*?"scheduled"[\s\S]*?"activeStreaming"[\s\S]*?"mode"[\s\S]*?"restartId"[\s\S]*?"supervisorPid"/);
  assert.match(hostSrc, /createServerRestartRoute\(\{[\s\S]*?rootDir:\s*__dirname/);
  // Negative safety net: neither host nor route may resurrect the old shell-string form.
  const combined = hostSrc + '\n' + routeSrc;
  assert.equal(combined.includes("sleep 2 && ./multicc restart"), false);
  assert.equal(combined.includes("spawn('/bin/sh', ['-c', 'sleep 2"), false);
});

test('restart route rejects a changed gateway identity before scheduling', () => {
  const { createServerRestartRoute } = require('../src/native/binding').serverRestartRoute;
  let handler, scheduled = false;
  const app = { post(path, fn) { if (path === '/api/restart') handler = fn; } };
  createServerRestartRoute({ chatSessions: new Map(), spawn() {}, rootDir: '/tmp',
    getShuttingDown: () => false, desktopExit() {}, scheduleRestart() { scheduled = true; } }).mountRoutes(app);
  const res = { status(code) { this.code = code; return this; }, json(body) { this.body = body; return this; } };
  handler({ id: 'fixture', body: { expectedPid: process.ppid + 1 } }, res);
  assert.equal(res.code, 409);
  assert.equal(res.body.code, 'RESTART_IDENTITY_CHANGED');
  assert.equal(scheduled, false);
});

test('native restart owner matches the frozen batch27 lifecycle with isolated fake ports', async () => {
  const legacy = require('./helpers/frozen-batch35-platform/load').loadFile(require.resolve('./helpers/frozen-server-restart-route-batch27'));
  const native = require('../src/native/binding').serverRestartRoute;
  const saved = { now: Date.now, timeout: global.setTimeout, immediate: global.setImmediate };
  async function scenario(api, kind) {
    let clock = 1000000;
    Date.now = () => clock;
    const trace = [], timers = [], pending = [], handlers = {};
    global.setTimeout = (fn, ms) => { trace.push(['timer', ms]); timers.push(fn); };
    global.setImmediate = fn => { trace.push(['immediate']); timers.push(fn); };
    let shuttingDown = false;
    const deps = {
      chatSessions: new Map([
        ['active', { isStreaming: true, lastStreamAt: clock - 599999 }],
        ['boundary', { isStreaming: true, lastStreamAt: clock - 600000 }],
        ['idle', { isStreaming: false, lastStreamAt: clock }], ['null', null],
        ['future', { isStreaming: true, lastStreamAt: clock + 1 }],
      ]),
      spawn() { throw new Error('must never launch a process'); },
      rootDir: '/fixture/root', dataDir: '/fixture/data',
      getPort: () => { trace.push(['port']); return 3000; },
      getHost: () => '::1', getShuttingDown: () => shuttingDown,
      isDesktopMode: () => kind !== 'non-desktop',
      desktopExit(reason) { trace.push(['exit', reason]); if (kind === 'exit-error') throw new Error('exit failed'); },
      log: { log: (...args) => trace.push(['log', ...args]), error: (...args) => trace.push(['error', ...args]) },
      scheduleRestart(options) {
        assert.equal(options.spawn, deps.spawn);
        assert.equal(options.env, process.env);
        trace.push(['schedule', options.rootDir, options.dataDir, options.port, options.targetPort, options.host]);
        if (kind === 'sync-error') throw Object.assign(new Error('failed'), { code: 'RESTART_FIXTURE' });
        if (kind === 'invalid-code') throw Object.assign(new Error('failed'), { code: 'BAD_CODE' });
        return new Promise((resolve, reject) => pending.push({ resolve, reject }));
      },
    };
    if (kind === 'unwired') delete deps.desktopExit;
    if (api === native) {
      deps.bindHost = deps.getHost();
      delete deps.getHost;
    }
    const runtime = api.createServerRestartRoute(deps);
    assert.equal(runtime.mountRoutes({ post(path, fn) { trace.push(['mount', path]); handlers[path] = fn; } }), undefined);
    function request(body, path = '/api/restart') {
      const res = { status(code) { trace.push(['status', code]); return this; },
        json(value) { trace.push(['json', value]); return this; } };
      const returned = handlers[path]({ id: 'fixture', body }, res);
      trace.push(['return', returned === res ? 'response' : returned]);
    }
    const flush = async () => { for (let i = 0; i < 5; i++) await Promise.resolve(); };
    if (kind === 'validation') {
      for (const port of [null, false, '3000', 0, 65536, 1.5, NaN, Infinity]) request({ port });
      request({ expectedPid: String(process.ppid) });
      shuttingDown = true;
      request({ port: 0 });
    } else if (['desktop', 'non-desktop'].includes(kind)) {
      request({}, '/api/desktop-shutdown');
      timers.splice(0).forEach(fn => fn());
      shuttingDown = true;
      request({}, '/api/desktop-shutdown');
    } else {
      request(kind === 'target-port' ? { port: 65535, expectedPid: process.ppid } : {});
      if (pending.length) {
        request({}); // debounce before handshake
        if (kind === 'stale-failure') {
          clock += 90000;
          request({}); // strict TTL: still debounced
          clock += 1;
          request({}); // retry now owns the flag
          pending[0].reject(new Error('old failed'));
          await flush();
          request({}); // stale rejection cannot clear the newer flag
          pending[1].resolve({ mode: 'source', generation: 'new', supervisorPid: 42 });
        } else if (kind === 'async-error') {
          pending[0].reject(Object.assign(new Error('failed'), { code: 'RESTART_FIXTURE' }));
          await flush();
          request({}); // rejection restores admission
          pending[1].resolve({ mode: 'source', generation: 'retry', supervisorPid: 42 });
        } else {
          pending[0].resolve({ mode: 'source', generation: 'first', supervisorPid: 42 });
        }
        await flush();
        timers.splice(0).forEach(fn => fn());
        request({}); // success retains debounce
      } else {
        request({}); // sync failure and unwired admission can retry
      }
    }
    return trace;
  }
  try {
    for (const kind of ['validation', 'unwired', 'sync-error', 'invalid-code', 'async-error',
      'success', 'target-port', 'stale-failure', 'exit-error', 'desktop', 'non-desktop']) {
      assert.deepEqual(await scenario(native, kind), await scenario(legacy, kind), kind);
    }
  } finally {
    Date.now = saved.now;
    global.setTimeout = saved.timeout;
    global.setImmediate = saved.immediate;
  }
});

test('detached scheduler preflights, preserves lifecycle options and unreferences the child', () => {
  const { root } = createReadableManager();
  const calls = [];
  const child = createChild();
  const logs = [];
  const result = scheduleDetachedRestart({
    spawn(command, args, options) {
      calls.push({ command, args, options });
      return child;
    },
    rootDir: root,
    env: { MARKER: 'yes' },
    log: { log: (...args) => logs.push(args), error() {} },
  });
  assert.equal(result, child);
  assert.equal(calls.length, 1);
  assert.equal(calls[0].command, '/bin/sh');
  assert.equal(calls[0].args.length, 1);
  const script = calls[0].args[0];
  assert.match(fs.readFileSync(script, 'utf8'), /sleep 2/);
  assert.match(fs.readFileSync(script, 'utf8'), /exec \.\/multicc restart/);
  assert.equal(calls[0].options.detached, true);
  assert.equal(calls[0].options.cwd, root);
  assert.equal(calls[0].options.env.MARKER, 'yes');
  assert.equal(calls[0].options.env.MULTICC_NODE, process.execPath);
  assert.equal(calls[0].options.stdio[0], 'ignore');
  assert.equal(calls[0].options.stdio[1], calls[0].options.stdio[2]);
  assert.equal(child.unrefCount, 1);
  assert.match(logs[0][0], /scheduled/);
});

test('detached scheduler reports a nonzero exit exactly once', () => {
  const { root } = createReadableManager();
  const child = createChild();
  const failures = [];
  const errors = [];
  scheduleDetachedRestart({
    spawn: () => child,
    rootDir: root,
    onFailure: error => failures.push(error),
    log: { log() {}, error: (...args) => errors.push(args) },
  });

  child.emit('exit', 126, null);
  child.emit('error', new Error('late duplicate'));
  assert.equal(failures.length, 1);
  assert.equal(failures[0].code, 'RESTART_CHILD_EXIT');
  assert.equal(failures[0].exitCode, 126);
  assert.match(failures[0].message, /exit 126/);
  assert.equal(errors.length, 1);
});

test('detached scheduler propagates synchronous spawn failure to the HTTP boundary', () => {
  const { root } = createReadableManager();
  assert.throws(() => scheduleDetachedRestart({
    spawn() { throw new Error('spawn unavailable'); },
    rootDir: root,
    log: { log() {}, error() {} },
  }), /spawn unavailable/);
});

test('generated delayed script invokes the manual entry safely in a quoted directory', t => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "multicc-restart ' $() "));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  fs.writeFileSync(path.join(root, 'multicc'), '#!/bin/sh\nprintf "%s" "$1" > restart-result\n', { mode: 0o700 });
  const { scriptPath } = writeRestartScript(root);
  assert.equal(fs.statSync(scriptPath).mode & 0o777, 0o700);
  const started = Date.now();
  const result = spawnSync('/bin/sh', [scriptPath], { cwd: os.tmpdir(), encoding: 'utf8', timeout: 30000 });
  assert.ifError(result.error);
  assert.equal(result.status, 0, result.stderr);
  assert.ok(Date.now() - started >= 1800);
  assert.equal(fs.readFileSync(path.join(root, 'restart-result'), 'utf8'), 'restart');
});

test('resolveRestartBinaries falls back when the startup rust-source cache dir was pruned', t => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-restart-fallback-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const target = `${process.platform}-${process.arch}`;
  const supervisor = process.platform === 'win32' ? 'restart-supervisor.exe' : 'restart-supervisor';
  const gateway = process.platform === 'win32' ? 'multicc-gateway.exe' : 'multicc-gateway';
  const prunedAddon = path.join(root, 'data', 'rust-source', 'old-pruned', target, 'multicc_core.node');

  const releaseDir = path.join(root, 'native', 'target', 'release');
  fs.mkdirSync(releaseDir, { recursive: true });
  fs.writeFileSync(path.join(releaseDir, supervisor), '#!/bin/sh\n', { mode: 0o755 });
  fs.writeFileSync(path.join(releaseDir, gateway), '#!/bin/sh\n', { mode: 0o755 });

  // Desktop/standalone mode never leaves its packaged addon directory.
  assert.throws(
    () => resolveRestartBinaries({ addon: prunedAddon, rootDir: root, dataDir: root, mode: 'desktop' }),
    error => error && error.code === 'ENOENT',
  );

  // Source mode falls back to native/target/release when no rust-source cache survives.
  assert.deepEqual(
    resolveRestartBinaries({ addon: prunedAddon, rootDir: root, dataDir: root, mode: 'source' }),
    { binary: path.join(releaseDir, supervisor), gateway: path.join(releaseDir, gateway) },
  );

  // Source mode prefers the newest intact rust-source directory that includes multicc-gateway.
  const newerPartial = path.join(root, 'data', 'rust-source', 'partial-new', target);
  fs.mkdirSync(newerPartial, { recursive: true });
  fs.writeFileSync(path.join(newerPartial, supervisor), '#!/bin/sh\n', { mode: 0o755 });

  const intact = path.join(root, 'data', 'rust-source', 'intact-hash', target);
  fs.mkdirSync(intact, { recursive: true });
  fs.writeFileSync(path.join(intact, supervisor), '#!/bin/sh\n', { mode: 0o755 });
  fs.writeFileSync(path.join(intact, gateway), '#!/bin/sh\n', { mode: 0o755 });

  assert.deepEqual(
    resolveRestartBinaries({ addon: prunedAddon, rootDir: root, dataDir: root, mode: 'source' }),
    { binary: path.join(intact, supervisor), gateway: path.join(intact, gateway) },
  );
});

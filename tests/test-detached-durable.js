'use strict';

const assert = require('node:assert/strict');
const fs = require('fs');
const os = require('os');
const path = require('path');
const test = require('node:test');
const { createDetached, DONE_MARKER } = require('../src/native/binding').detached;

function fixture(t) {
  const dataDir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-detached-data-'));
  t.after(() => fs.rmSync(dataDir, { recursive: true, force: true }));
  const spawned = [];
  const killed = [];
  const adapter = createDetached({
    baseDir: path.join(dataDir, 'detached'),
    now: () => 1_700_000_000_000,
    spawnImpl(command, args, options) {
      spawned.push({ command, args, options });
      return { pid: 43210, unref() {} };
    },
    isProcessAlive: pid => pid === 43210,
    killImpl(pid, signal) { killed.push({ pid, signal }); },
  });
  return { dataDir, adapter, spawned, killed };
}

test('fixed detached id is launch-idempotent and every durable artifact is private', t => {
  const { adapter, spawned } = fixture(t);
  const first = adapter.launch({
    id: 'd_fixed_1234', command: 'printf done', cwd: os.tmpdir(), label: 'fixture',
  });
  const paths = adapter.jobPaths(first.id);
  assert.equal(spawned.length, 1);
  assert.equal(fs.statSync(adapter.BASE_DIR).mode & 0o777, 0o700);
  assert.equal(fs.statSync(paths.dir).mode & 0o777, 0o700);
  assert.equal(fs.statSync(paths.metaPath).mode & 0o777, 0o600);
  assert.equal(fs.statSync(paths.logPath).mode & 0o777, 0o600);

  // Emulate the wrapper's exclusive start claim. A replacement server sees
  // this file and never launches the command body a second time.
  fs.writeFileSync(paths.startedPath, '', { mode: 0o600 });
  fs.writeFileSync(paths.pidPath, '43210\n', { mode: 0o600 });
  const duplicate = adapter.launch({
    id: 'd_fixed_1234', command: 'printf done', cwd: os.tmpdir(), label: 'fixture',
  });
  assert.equal(duplicate.reused, true);
  assert.equal(spawned.length, 1);

  assert.throws(
    () => adapter.launch({ id: 'd_fixed_1234', command: 'different', cwd: os.tmpdir() }),
    error => error.code === 'DETACHED_ID_CONFLICT' && error.statusCode === 409,
  );
});

test('completion marker and process ownership are reconstructed from disk', t => {
  const { adapter, killed } = fixture(t);
  const job = adapter.launch({
    id: 'd_recover_1234', command: 'build', cwd: os.tmpdir(), label: 'recover',
  });
  const paths = adapter.jobPaths(job.id);
  fs.writeFileSync(paths.startedPath, '', { mode: 0o600 });
  fs.writeFileSync(paths.pidPath, '43210\n', { mode: 0o600 });
  assert.equal(adapter.status(job.id).running, true);

  const cancelled = adapter.cancel(job.id);
  assert.equal(cancelled.ok, true);
  assert.deepEqual(killed, [{ pid: -43210, signal: 'SIGTERM' }]);

  fs.writeFileSync(paths.logPath, 'line one\nfinal output\n', { mode: 0o600 });
  fs.writeFileSync(paths.donePath, `${DONE_MARKER} exit=7\n`, { mode: 0o600 });
  const rebuilt = createDetached({
    baseDir: adapter.BASE_DIR,
    isProcessAlive: () => false,
  });
  const status = rebuilt.status(job.id);
  assert.equal(status.done, true);
  assert.equal(status.exitCode, 7);
  assert.equal(status.running, false);
  assert.match(status.logTail, /final output/);
  assert.equal(fs.statSync(paths.donePath).mode & 0o777, 0o600);
});

test('launch falls back to $HOME when the recorded workspace was deleted', t => {
  const dataDir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-detached-data-'));
  t.after(() => fs.rmSync(dataDir, { recursive: true, force: true }));
  const spawned = [];
  const adapter = createDetached({
    baseDir: path.join(dataDir, 'detached'),
    spawnImpl(command, args, options) {
      spawned.push({ command, args, options });
      return { pid: 43211, unref() {}, on() {} };
    },
  });
  const gone = path.join(dataDir, 'unavailable-workspaces', 'task-gone');
  const job = adapter.launch({ id: 'd_stale_cwd', command: 'echo hi', cwd: gone });
  assert.equal(spawned.length, 1);
  assert.equal(spawned[0].options.cwd, os.homedir(),
    'spawn must not use a deleted workspace as cwd (ENOENT would follow)');
  assert.equal(adapter.status(job.id).cwd, gone,
    'meta keeps the logical workspace for audit; only the spawn cwd falls back');
});

test('an async spawn error on the detached child never crashes the server', t => {
  const dataDir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-detached-data-'));
  t.after(() => fs.rmSync(dataDir, { recursive: true, force: true }));
  let errorHandler = null;
  const adapter = createDetached({
    baseDir: path.join(dataDir, 'detached'),
    spawnImpl() {
      return {
        pid: 43212,
        unref() {},
        on(event, handler) { if (event === 'error') errorHandler = handler; },
      };
    },
  });
  const job = adapter.launch({ id: 'd_spawn_fail', command: 'echo hi', cwd: os.tmpdir() });
  assert.equal(typeof errorHandler, 'function', 'launch must subscribe to child error events');
  assert.doesNotThrow(() => errorHandler(Object.assign(new Error('spawn /bin/sh ENOENT'), {
    code: 'ENOENT', errno: -2, syscall: 'spawn /bin/sh', path: '/bin/sh',
  })), 'the recorded error must be consumed, not thrown as unhandled');
  assert.equal(job.id, 'd_spawn_fail');
});

// Independent batch-30 oracle. Only its binding import was relocated; its
// decisions and shell wrapper are frozen at the pre-migration source.
const frozenDetached = require('./helpers/frozen-b30/detached');
test('native detached owner matches frozen recovery, failure and process-port behavior', t => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-detached-diff-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  function run(create) {
    fs.rmSync(root, { recursive: true, force: true });
    const events = [];
    let failure = '';
    const portFs = Object.create(fs);
    portFs.openSync = (...args) => {
      events.push(['open', ...args]);
      if (failure === 'open' && args[1] === 'a') throw new Error('log open failed');
      return fs.openSync(...args);
    };
    portFs.writeFileSync = (...args) => {
      if (failure === 'write') throw new Error('meta write failed');
      return fs.writeFileSync(...args);
    };
    portFs.closeSync = fd => { events.push(['close']); return fs.closeSync(fd); };
    const adapter = create({ baseDir: root, fsImpl: portFs, now: () => 123,
      isProcessAlive: pid => pid === 43210,
      killImpl(pid, signal) { events.push(['kill', pid, signal]); if (pid < 0) throw new Error('group gone'); },
      spawnImpl(command, args, options) {
        events.push(['spawn', command, args, { ...options, env: '<env>', stdio: ['ignore', '<fd>', '<fd>'] }]);
        if (failure === 'spawn') throw new Error('spawn failed');
        return { pid: 43210, unref() { events.push(['unref']); }, on(event, fn) {
          events.push(['on', event]); assert.equal(typeof fn, 'function');
        } };
      },
    });
    const results = [];
    function capture(fn) {
      try { const value = fn(); assert.ok(!(value instanceof Promise)); results.push(value); }
      catch (e) { results.push({ error: e.message, code: e.code, statusCode: e.statusCode }); }
    }
    capture(() => Object.isFrozen(adapter));
    capture(() => Object.keys(adapter));
    capture(() => adapter.jobPaths('../bad'));
    capture(() => adapter.launch({ id: 'd_empty1', command: '  ' }));
    capture(() => adapter.cancel('d_absent'));
    capture(() => adapter.list());
    const spec = { id: 'd_fixed1', command: "echo 'hello'; exit 7", cwd: os.tmpdir(), label: 'label' };
    capture(() => adapter.launch(spec));
    const paths = adapter.jobPaths(spec.id);
    capture(() => adapter.status(spec.id));
    capture(() => Object.keys(adapter.status(spec.id)));
    fs.writeFileSync(paths.startedPath, ''); fs.writeFileSync(paths.pidPath, '43210\n');
    capture(() => adapter.launch({ ...spec, label: 'ignored' }));
    capture(() => adapter.launch({ ...spec, command: 'conflict' }));
    capture(() => adapter.cancel(spec.id));
    fs.writeFileSync(paths.logPath, 'x'.repeat(3001) + '😀tail');
    fs.writeFileSync(paths.donePath, 'exit=-17');
    capture(() => adapter.status(spec.id));
    fs.writeFileSync(paths.donePath, `${DONE_MARKER} exit=7`);
    capture(() => adapter.status(spec.id));
    capture(() => adapter.cancel(spec.id));
    fs.mkdirSync(path.join(root, 'd_invalid!')); // list ignores malformed IDs
    capture(() => adapter.list(-1)); capture(() => adapter.list());
    capture(() => adapter.buildPollCmd("a'b", 'done path'));
    const quoted = name => ({ toString() { events.push(['quote', name]); return name + '\ud800'; } });
    capture(() => adapter.buildPollCmd(quoted('log'), quoted('done')));
    for (const fail of ['write', 'open', 'spawn']) {
      failure = fail;
      const id = `d_failure_${fail}`;
      capture(() => adapter.launch({ ...spec, id }));
      capture(() => adapter.status(id));
      const p = adapter.jobPaths(id);
      results.push({ meta: fs.readFileSync(p.metaPath, 'utf8'), started: fs.existsSync(p.startedPath),
        mode: fs.statSync(p.metaPath).mode & 0o777 });
      failure = '';
      capture(() => adapter.launch({ ...spec, id }));
    }
    return { events, results };
  }
  assert.deepEqual(run(createDetached), run(frozenDetached.createDetached));
});

'use strict';
// Independent seed-tree oracles; live production adapters are never the expected side.
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const crypto = require('node:crypto');
const binding = require('../src/native/binding');
const oracle = require('./helpers/frozen-batch35-chat/load.cjs');
const tick = () => new Promise(resolve => setImmediate(resolve));
const old = name => oracle()('src/' + name + '.js');

test('batch35 chat owners are retired and every oracle retains its seed bytes', () => {
  const frozen = path.join(__dirname, 'helpers/frozen-batch35-chat');
  for (const entry of require('./helpers/frozen-batch35-chat/manifest.json').targets) {
    assert.equal(fs.existsSync(path.join(__dirname, '..', entry.path)), false, entry.path);
    assert.equal(crypto.createHash('sha256').update(fs.readFileSync(path.join(frozen, entry.path))).digest('hex'), entry.sha256);
  }
});

test('routing keeps text hashes and unknown-tier answers independently frozen', () => {
  const previous = old('chat/auto-provider-routing');
  for (const value of [undefined, null, '', ' hello ', '中文😀', 42, ['x']]) {
    assert.equal(binding.autoProviderRouting.textHash(value), previous.textHash(value));
  }
  for (const routing of [null, {}, { onUnknown: 'strong', tiers: ['weak', 'strong'] }]) {
    assert.deepEqual(binding.autoProviderRouting.unknownTier(routing, { ok: false }), previous.unknownTier(routing, { ok: false }));
  }
});

test('ledger Stop confirmation, stale epochs and duplicate frames match the independent owner', async () => {
  async function exercise(api) {
    const scheduled = [], transitions = [];
    const ledger = api.createTurnLedger({ now: () => 2000, schedule: fn => scheduled.push(fn),
      confirmTurnEnd: async () => 'confirmed', onTransition: event => transitions.push(event) });
    const frames = [
      { event: 'SessionStart' }, { event: 'UserPromptSubmit', turnId: 'turn1' },
      { event: 'PermissionRequest', turnId: 'turn1' }, { event: 'PostToolUse', turnId: 'turn1' },
      { event: 'Stop', turnId: 'turn1' }, { event: 'Stop', turnId: 'old' },
    ].map((event, i) => ({ v: 1, sessionId: 's', cli: 'claude', epoch: 1, eventId: String(i), ts: i + 100, ...event }));
    const answers = frames.map(frame => ledger.apply(frame));
    answers.push(ledger.apply(frames[1]));
    while (scheduled.length) { scheduled.shift()(); await tick(); }
    return { answers, transitions, snapshot: ledger.snapshot('s'), record: ledger.record('s') };
  }
  assert.deepEqual(await exercise(binding.turnLedgerOwner), await exercise(old('turn-ledger/ledger')));
});

test('task goal resolution prefers the binding and writes through the unique writer', () => {
  function exercise(api) {
    const writes = [];
    const records = new Map([['legacy', { kind: 'chat', taskState: { taskId: 't', goalState: 'interact', classifyState: 'D' } }],
      ['bound', { kind: 'chat', taskBoundTaskId: 't', taskState: { taskId: 'different', goalState: 'interact', classifyState: 'D' } }]]);
    const deps = { records, chatSessions: new Map(), getTaskState: r => r.taskState, setTaskState: (id, patch) => writes.push([id, patch]) };
    const facts = api.markTaskAchievedFacts(deps, ' t ');
    const result = api.markTaskAchieved(deps, 't');
    return { facts, result, writes: writes.map(([id, patch]) => [id, { ...patch, goalStateManualAt: typeof patch.goalStateManualAt }]) };
  }
  assert.deepEqual(exercise(binding.taskGoal), exercise(old('routes/task-goal')));
});

test('admin assistant extraction and cutoff preserve string/structured distinctions', () => {
  const previous = old('routes/session-admin-host');
  const messages = [{ role: 'assistant', content: 'first answer longer than twenty characters', ts: 1 },
    { role: 'assistant', content: [{ type: 'text', text: 'second answer longer than twenty characters' }], ts: 2 }];
  for (const name of ['assistantText', 'latestAssistant', 'latestStringAssistant']) {
    for (const value of [null, [], messages, messages[1]]) {
      assert.deepEqual(binding.sessionAdminRoute[name](value), previous[name](value));
    }
  }
});

test('hook configurations and the stable authorized path preserve the frozen contract', () => {
  const previous = old('turn-ledger/hook-install');
  assert.match(binding.turnHookInstaller.WRAPPER_SOURCE, /multicc-turn-hook\.gateway/);
  let actual;
  for (const api of [binding.turnHookInstaller, previous]) {
    const installer = api.createHookInstaller({ binDir: '/isolated/test hooks' });
    if (api === previous) {
      assert.equal(installer.wrapperPath, actual.wrapperPath);
      assert.deepEqual(installer.claudeSettings({ retained: true }), actual.claude);
      assert.deepEqual(installer.codexConfigArgs(), actual.codex);
    } else actual = { wrapperPath: installer.wrapperPath, claude: installer.claudeSettings({ retained: true }), codex: installer.codexConfigArgs() };
  }
});

test('handoff scans yield workers while retaining frozen collection and pure decisions', async t => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'batch35-handoff-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  fs.writeFileSync(path.join(root, 'notes.md'), 'notes 中文');
  fs.writeFileSync(path.join(root, '.hidden'), 'private');
  const a = binding.handoffEnv.createHandoffEnvService({ maxFileBytes: 1024 });
  const b = old('session/handoff-env').createHandoffEnvService({ maxFileBytes: 1024 });
  assert.deepEqual(await a.readScopeFiles(root), b.readScopeFiles(root));
  for (const name of ['safeRelativePath', 'safeMemoryFileName', 'matchableSkillName', 'normalizeRepoRemote']) {
    for (const value of [null, '', 'one', 'a/../b', '../../x', 'git@host:owner/repo.git', 'https://host/owner/repo.git']) {
      assert.deepEqual(a[name](value), b[name](value), name + '/' + value);
    }
  }
});

test('process identity, parent protection and selection keep frozen facts without OS reads', () => {
  const previous = old('server-processes');
  const cfg = { rootDir: '/isolated', entry: '/isolated/server.js', execPath: process.execPath };
  const rows = [
    { pid: 100, ppid: 1, born: 'one', command: '/isolated/multicc-gateway serve --cwd /isolated' },
    { pid: 101, ppid: 100, born: 'two', command: process.execPath + ' server.js' },
    { pid: 102, ppid: 1, born: 'three', command: process.execPath + ' --eval other.js' },
  ];
  for (const row of rows) for (const name of ['isServer', 'isGatewayRoot', 'isPendingRestarter']) {
    assert.equal(binding.serverProcesses[name](row, cfg, () => '/isolated', rows), previous[name](row, cfg, () => '/isolated', rows));
  }
  assert.deepEqual([...binding.serverProcesses.descendants(rows, [rows[0]]).values()], [...previous.descendants(rows, [rows[0]]).values()]);
});

test('SDK resident queues retain per-turn models and finish only after send acknowledgement', { timeout: 5000 }, async () => {
  async function exercise(api) {
    const trace = [];
    const sdk = api.createSdkStream({ binary: '/isolated/claude', createLane: callback => ({
      alive: true, pid: 0,
      async start() { trace.push('start'); return JSON.stringify({ argv: [] }); },
      async setModel(model) { trace.push('model:' + model); },
      async sendUser(line) {
        const input = JSON.parse(line); trace.push('send:' + input.message.content[0].text);
        callback(['message', JSON.stringify({ type: 'result', subtype: 'success', result: input.message.content[0].text }), '']);
        await tick(); trace.push('ack');
      },
      closeInput() { this.alive = false; callback(['exit', '0', '{}']); },
      kill() {}, stderrTail() { return ''; },
    }) });
    const cfg = { sessionId: 'fbe1c005-a3f3-4444-a3a1-000000000001', cwd: os.tmpdir(), env: {}, sdkOptions: { model: 'one' } };
    sdk.ensure('s', cfg);
    const first = sdk.send('s', 'first', () => trace.push('event')).then(v => { trace.push('done:first'); return v.result; });
    sdk.ensure('s', { ...cfg, sdkOptions: { model: 'two' } });
    const second = sdk.send('s', 'second', () => trace.push('event')).then(v => { trace.push('done:second'); return v.result; });
    const result = await Promise.all([first, second]);
    await sdk.close('s');
    return { result, trace, closing: sdk.isClosing('s') };
  }
  assert.deepEqual(await exercise(binding.claudeSdkStream), await exercise(old('chat/claude-sdk-stream')));
});

test('chat oracle loads JSON helper dependencies with independent caches', () => {
  const first = oracle(), second = oracle();
  const manifestPath = 'tests/helpers/frozen-runtime-batch22/manifest.json';
  const manifest = first(manifestPath);
  assert.deepEqual(manifest, JSON.parse(fs.readFileSync(path.join(__dirname, '..', manifestPath), 'utf8')));
  assert.strictEqual(first(manifestPath), manifest);
  assert.notStrictEqual(second(manifestPath), manifest);
  assert.equal(typeof first('tests/helpers/frozen-runtime-batch22/load.js').load, 'function');
});

test('router admits sends before same-turn cancellation when no close barrier exists', async () => {
  async function exercise(api) {
    const trace = [];
    let cancelled = false, rejectPending;
    const lane = {
      ensure() {},
      status: () => ({ alive: true, busy: false, queued: 0 }),
      send(_name, text) {
        trace.push('send:' + text);
        // A wrongly deferred send resolves instead of hanging the regression.
        if (cancelled) return Promise.resolve('escaped cancellation');
        return new Promise((_resolve, reject) => { rejectPending = reject; });
      },
      cancel() {
        trace.push('cancel');
        cancelled = true;
        rejectPending?.(Object.assign(new Error('cancelled'), { code: 'SDK_INTERRUPTED' }));
      },
    };
    const router = api.createStreamRouter(lane, lane, lane);
    router.ensure('s', { cwd: '/isolated', sdkOptions: {} });
    const pending = router.send('s', 'queued').then(
      value => ['resolved', value], error => ['rejected', error.code, error.message]);
    const beforeCancel = [...trace];
    router.cancel('s');
    return { beforeCancel, result: await pending, trace };
  }
  const frozen = await exercise(old('chat/stream-router'));
  assert.deepEqual(frozen, {
    beforeCancel: ['send:queued'],
    result: ['rejected', 'SDK_INTERRUPTED', 'cancelled'],
    trace: ['send:queued', 'cancel'],
  });
  assert.deepEqual(await exercise(binding.streamRouter), frozen);
});

test('router backend choice and codex cold-session facts match independently frozen factories', async () => {
  async function exercise(routerApi, appApi) {
    const app = appApi.createCodexAppStream();
    const router = routerApi.createStreamRouter(app, app, app);
    router.ensure('s', { cmd: '/isolated/codex', cwd: '/isolated', env: {}, streamBackend: 'app-server' });
    const status = router.status('s');
    const recycled = router.recycle('s');
    await router.closeAndWait('s');
    return { status, recycled };
  }
  assert.deepEqual(await exercise(binding.streamRouter, binding.codexAppStream),
    await exercise(old('chat/stream-router'), old('chat/codex-app-stream')));
});

test('process identity reads cwd only for candidate rows and preserves baseline lookup order', () => {
  const config = { rootDir: '/fixture/repo', entry: '/fixture/repo/server.js', execPath: '/usr/bin/node' };
  const record = (pid, command, ppid = 9) => ({ pid, ppid, born: 'fixture', command });
  function exercise(api) {
    const trace = [], out = [];
    const read = pid => { trace.push(pid); return '/fixture/repo'; };
    const forbidden = () => { throw new Error('non-candidate cwd lookup'); };
    for (const row of [record(process.pid, '/usr/bin/node server.js'), record(1, '/sbin/launchd'),
      record(80, '/usr/bin/python other.py'), record(81, '/bin/multicc-gateway --version'),
      record(82, '/usr/bin/node -e server.js')]) {
      assert.equal(api.isGatewayRoot(row, config, forbidden), false);
      assert.equal(api.isServer(row, config, forbidden), false);
    }
    out.push(api.isServer(record(83, '/usr/bin/node /fixture/repo/server.js'), config, forbidden));
    out.push(api.isServer(record(84, '/usr/bin/node server.js'), config, read));
    const parent = record(85, '/bin/multicc-gateway serve --cwd /fixture/repo');
    out.push(api.isServer(record(86, '/usr/bin/node /fixture/repo/server.js', 85), config, read, [parent]));
    out.push(api.isServer(parent, config, read, { find() { throw new Error('gateway must not search its parent'); } }));
    const error = new Error('candidate cwd exception');
    assert.throws(() => api.isGatewayRoot(parent, config, () => { throw error; }), value => value === error);
    return { out, trace };
  }
  const expected = exercise(old('server-processes'));
  assert.deepEqual(expected, { out: [true, true, false, true], trace: [84, 85, 85] });
  assert.deepEqual(exercise(binding.serverProcesses), expected);
});

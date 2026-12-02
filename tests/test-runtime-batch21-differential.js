'use strict';
// The frozen source is the oracle. All effects use injected handles or a private fixture.
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const os = require('node:os');
const crypto = require('node:crypto');
const { EventEmitter } = require('node:events');
const binding = require('../src/native/binding');
const current = binding.signalPorts;
const { load } = require('./helpers/frozen-runtime-batch21/load');
const manifest = require('./helpers/frozen-runtime-batch21/manifest.json');
const { assertTestDir } = require('../src/native/binding').appPaths;
const scratch = assertTestDir(fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-b21-diff-')));
test.after(() => fs.rmSync(assertTestDir(scratch), { recursive: true, force: true }));
const quiet = { warn() {}, error() {}, log() {}, info() {} };
const capture = work => { try { return { value: work() }; } catch (e) { return { error: e.message, name: e.name }; } };
const clone = value => structuredClone(value);
async function compare(name, exercise) { assert.deepEqual(await exercise(current[name]), await exercise(load(name)), name); }

test('B21 retires exactly ten SHA-verified original modules and exports the same API', () => {
  assert.equal(Object.keys(manifest.sources).length, 10);
  for (const [source, sha] of Object.entries(manifest.sources)) {
    assert.equal(crypto.createHash('sha256').update(fs.readFileSync(path.join(__dirname, 'helpers/frozen-runtime-batch21', source))).digest('hex'), sha);
    assert.equal(fs.existsSync(path.join(__dirname, '..', source)), false, source);
    const name = manifest.apis[source];
    assert.deepEqual(Object.keys(current[name]).sort(), Object.keys(load(name)).sort(), name);
    for (const key of Object.keys(current[name])) {
      if (typeof current[name][key] === 'function') assert.equal(current[name][key].length, load(name)[key].length, `${name}.${key}`);
    }
  }
});

test('attribution parser preserves trust gates, malformed JSON, aliases and UTF-16 bounds', () => {
  const old = load('attribution'), api = current.attribution;
  const inputs = [undefined, null, '', '任务：整理 {name}\n阶段：实现中', 'goal: 目标\nphase: done', '{bad', '[]',
    '```json\n{"taskName":"改造😀","phase":"验证中"}\n```', '<think>hidden</think>{"taskName":"两字"}',
    '<｜end▁of▁thinking｜>目标：保存结果\nphase: wrapping', ...['same', 'new', 'NEW', '', null].flatMap(relation =>
      ['done', '已完成', 'toString', 'invalid', null].map(phase => JSON.stringify({ relation, phase, taskName: '😀'.repeat(40),
        taskId: 't1', relatedTaskId: 't2', goalState: ' INTERACT ', contextRelevance: 'low', splitTaskName: '拆分任务',
        relevanceReason: '原因'.repeat(160), directoryHint: { dirId: 'd2', reason: '测试目录' }, memory_candidate: null })))];
  const options = [{}, { fallbackTaskId: 't0', allowedTaskIds: ['t1', 't2'], allowedDirIds: ['d2'], currentDirId: 'd1' },
    { fallbackTaskId: 't2', allowedTaskIds: ['t1'], allowedDirIds: new Set(['d1']), firstTurn: true },
    { firstTurn: true, allowedDirIds: ['d2'], currentDirId: 'd2' }];
  for (const input of inputs) for (const opts of options) {
    assert.deepEqual(capture(() => api.parseTaskAttribution(input, opts)), capture(() => old.parseTaskAttribution(input, opts)));
  }
  for (const hint of [null, [], 5, { dirId: ' d2 ', reason: ' 理由 ' }, { dirId: 'd2', reason: '' }]) {
    for (const opts of options) for (const relation of ['new', 'same']) assert.deepEqual(api.parseDirectoryHint(hint, { ...opts, relation }), old.parseDirectoryHint(hint, { ...opts, relation }));
  }
});

test('attribution prompt bytes, candidate slots and conversation boundaries match', () => {
  const api = current.attribution, old = load('attribution');
  const directories = Array.from({ length: 35 }, (_, i) => ({ id: `d${i}`, name: '目录😀'.repeat(20), path: `/work/${i}/long/path` }));
  for (const recentTasks of [[], [{ taskId: 't1', taskName: '改造' }, { taskId: 't2' }]]) {
    for (const identityLocked of [false, true]) for (const firstTurn of [false, true]) {
      for (const relatedTasks of [[], [{ taskId: 't3', taskName: '历史任务', snippet: '命中原文' }]]) {
        const opts = { recentTasks, relatedTasks, identityLocked, firstTurn, directories, currentDirId: 'd1', currentTaskId: 't1', provisionalTaskId: 'candidate' };
        assert.equal(api.buildTaskAttributionSystemPrompt(opts), old.buildTaskAttributionSystemPrompt(opts));
      }
    }
  }
  assert.equal(api.buildTaskAttributionSystemPrompt(), old.buildTaskAttributionSystemPrompt());
  const history = Array.from({ length: 26 }, (_, i) => ({ role: i % 2 ? 'assistant' : 'user', taskId: `t${i % 3}`, content: `内容😀${i}`, taskName: i % 4 ? '目标' : '' }));
  for (const source of [null, [], history, [...history, null]]) {
    for (const reply of ['', '额外回答', history.at(-1).content]) assert.equal(api.buildTaskAttributionConversation(source, reply), old.buildTaskAttributionConversation(source, reply));
    for (const limit of [0, 1, 3, 8]) assert.deepEqual(api.recentTaskContext(source, { limit }), old.recentTaskContext(source, { limit }));
  }
  for (const source of [directories, new Map(directories.map(d => [d.id, d])), [null, ...directories]]) assert.deepEqual(api.directoryEntries(source), old.directoryEntries(source));
  for (const userText of ['', '是', '搜索原生模块', '😀'.repeat(401)]) assert.equal(api.attributionQueryText({ userText, replyText: '答复'.repeat(300) }), old.attributionQueryText({ userText, replyText: '答复'.repeat(300) }));
});

test('message relevance floors and score ties precede exclusions', () => {
  const docs = new Map([['a', { taskId: 'a', title: '甲任务', updatedAt: 3 }], ['b', { taskId: 'b', title: '乙任务', updatedAt: 5 }], ['c', { taskId: 'c', title: '丙任务', updatedAt: 4 }]]);
  const board = { tasks: { a: { refs: [{ sessionId: 's' }, { sessionId: 'a' }] }, b: { refs: [{ sessionId: 's' }, { sessionId: 'b' }] }, c: { refs: [{ sessionId: 'c' }] } } };
  const index = { docs }, hits = [{ sessionId: 's', score: 10, text: '最佳' }, { sessionId: 'a', score: 3, snippet: { text: 'too weak' } }, { sessionId: 'c', score: 10, text: '并列' }];
  assert.deepEqual([...current.attribution.sessionTaskMap(board, index)], [...load('attribution').sessionTaskMap(board, index)]);
  for (const limit of [0, 1, 5]) for (const exclusions of [new Set(), new Set(['b'])]) assert.deepEqual(current.attribution.messageRelatedTasks(board, index, { hits, limit, exclusions }), load('attribution').messageRelatedTasks(board, index, { hits, limit, exclusions }));
});

test('liveness ownership, probe eligibility and verdict precedence match', async () => {
  await compare('liveness', async api => {
    const out = [];
    for (const cli of ['claude', 'codex']) for (const busy of [undefined, false, true]) for (const streaming of [false, true]) {
      let at = 1_000_000, probes = 0;
      const cs = { isStreaming: streaming, lastStreamAt: at - 240000, currentTask: { phase: 'done' }, claudeProc: { killed: false, exitCode: null, signalCode: null, pid: 4 } };
      const l = api.createLivenessRuntime({ now: () => at, records: new Map([['s', { cli }]]), chatSessions: new Map([['s', cs]]), chatStreamStatus: () => busy === undefined ? null : { busy, pid: 5 },
        turnHeartbeatStatus: () => ({ silentMs: 240000, phase: 'thinking', safeToolKind: null }), timelineCurrentStage: () => ({ stage: 'thinking', ageMs: 20, precise: true }),
        probeSession: async () => { probes++; return { hasOutboundConnection: true }; } });
      out.push(l.ownership('s'), l.verdict('missing'), l.signals('s'), l.verdict('s'), await l.assess('s'));
      for (const phase of ['request', 'first_byte', 'end', 'bad']) { l.recordProxyActivity({ sessionId: 's', phase, at: at - 40000 }); out.push(l.verdict('s'), await l.assess('s')); }
      l.forget('s'); out.push(l.verdict('s'), probes);
    }
    return out;
  });
});

test('watchdog serial sweeps preserve errors, confirmation and observe-only behavior', async () => {
  for (const [name, factory] of [['processingWatchdog', 'createProcessingWatchdog'], ['stalledRecovery', 'createStalledTurnRecovery']]) {
    await compare(name, async api => {
      let at = 1_000_000, scheduler = { state: 'running' }, verdict = { state: 'stalled', reason: 'silent_240s' };
      const effects = [], cs = { isStreaming: true, lastStreamAt: at - 240000 }, task = { classifyState: 'P', startedAt: 1 };
      const deps = { now: () => at, listRecords: () => [['s', { kind: 'chat' }], ['aux', { kind: 'chat', type: 'aux' }]], getTaskState: () => task, getChatSession: () => cs,
        getStreamStatus: () => null, getPreparation: () => null, getSchedulerStatus: async () => scheduler, isPidAlive: () => false,
        assessLiveness: async () => { if (verdict instanceof Error) throw verdict; return verdict; }, settleRecoveredQuestion: async () => ({ ok: true, requestId: 'q' }),
        cancelTurn: async (...a) => { effects.push(a); return { ok: true }; }, logger: { warn: (...a) => effects.push(a) } };
      const runtime = api[factory](deps), out = [];
      out.push(await runtime.sweep()); at += 6000; out.push(await runtime.sweep());
      scheduler = { state: 'frozen', freezeReason: 'classify_running' }; at += 130000;
      out.push(await runtime.sweep()); at += 6000; out.push(await runtime.sweep());
      verdict = new Error('probe failed'); at += 130000; out.push(await runtime.sweep());
      task.cancelledAt = at; out.push(await runtime.sweep());
      return { out, effects };
    });
  }
});

test('provider grammar and URL sanitization are byte-compatible', () => {
  const old = load('providerWatchdog'), api = current.providerWatchdog;
  for (const input of ['', null, 'Weekly usage limit reached. Resets in 2 days.', 'Rolling usage limit reached. Resets in 1 hr 20 min.', 'Resets in 0.5 days',
    'Weekly usage limit reached https://provider.test/workspace/longid012345678901234567890/go token=fixture-only', ' error.error="escaped \\"quote\\""', ' error.error=bare message=x']) {
    for (const name of ['sanitizeWithUrls', 'extractErrorText', 'parseResetDelayMs']) assert.deepEqual(capture(() => api[name](input)), capture(() => old[name](input)));
    assert.deepEqual(api.opencodeRateLimitInfoFromError(input, 1_000_000), old.opencodeRateLimitInfoFromError(input, 1_000_000));
  }
});

test('async provider tail drops stale turn ownership before any effect', async () => {
  const native = binding.getNative(), original = native.signalLogTail;
  let release, effects = 0;
  native.signalLogTail = () => new Promise(resolve => { release = resolve; });
  const cs = { isStreaming: true, turnStartedAt: 100000, lastStreamAt: 100000, _activeTurn: { turnId: 'old' }, _activeRunner: {} };
  try {
    const observer = current.providerWatchdog.createProviderLogWatchdog({ listRecords: () => [], getChatSession: () => cs, broadcast: () => effects++, replay: { push: () => effects++ }, cancelTurn: () => effects++, now: () => 200000, logger: quiet });
    const pending = observer.inspect('s', { cli: 'opencode', cliSessionId: 'native' }, 200000);
    cs._activeTurn = { turnId: 'new' }; cs._activeRunner = {};
    release('timestamp=1970-01-01T00:03:00.000Z level=ERROR session.id=native error.error="Weekly usage limit reached"');
    assert.deepEqual(await pending, { sessionId: 's', action: 'skip', reason: 'stale_turn' });
    assert.equal(effects, 0); assert.equal(cs._adapterError, undefined);
  } finally { native.signalLogTail = original; }
});

test('trigger callbacks keep live definitions, durable ordering and complete cleanup', async () => {
  await compare('triggers', async api => {
    const effects = [], pending = new Map(), bus = new EventEmitter(), watchers = [], crons = []; let seq = 0;
    const session = { id: 's', dirId: 'd', worktreePath: '/fixture', triggers: [] };
    const chats = new Map(), records = new Map([['s', session]]);
    const runtime = api.createSessionTriggers({ crypto: { randomUUID: () => 'uuid' }, now: () => 1000000,
      cron: { validate: s => s === '* * * * *', schedule: (expression, cb) => { const t = { cb, stop: () => effects.push('cron-stop') }; crons.push(t); return t; } },
      chokidar: { watch: () => { const w = new EventEmitter(); w.close = async () => effects.push('watch-close'); watchers.push(w); return w; } }, fs: { existsSync: () => true }, path, bus,
      persistedSessions: records, chatSessions: chats, sessionPersistence: { mutate: (source, cb) => { effects.push(source); return cb(); } }, saveBestEffort: source => effects.push(source),
      cwdForSession: () => '/fixture', appendEvent: (...a) => effects.push(a), chatBroadcast: (...a) => effects.push(a), logger: quiet,
      timers: { setTimeout: (cb, ms) => { const n = ++seq; pending.set(n, { cb, ms }); return n; }, clearTimeout: n => pending.delete(n) } });
    bus.on('chat:run', (...a) => effects.push(a));
    const validation = ['bogus', 'file-change', 'schedule', 'post-turn'].map(type => runtime.validateTrigger({ type, paths: ['**/*.js'], cron: '* * * * *' }));
    session.triggers = [runtime.validateTrigger({ id: 'f', type: 'file-change', paths: ['**/*.js'], prompt: 'old' }).trigger,
      runtime.validateTrigger({ id: 'c', type: 'schedule', cron: '* * * * *', prompt: 'cron' }).trigger];
    runtime.start(); watchers[0].emit('change', '/fixture/a.js');
    session.triggers[0] = { ...session.triggers[0], prompt: 'latest' };
    for (const [n, timer] of [...pending]) { pending.delete(n); timer.cb(); }
    chats.set('s', { isStreaming: true }); crons[0].cb(); crons[0].cb();
    const deferred = [...pending.values()].map(v => v.ms); chats.get('s').isStreaming = false;
    for (const [n, timer] of [...pending]) { pending.delete(n); timer.cb(); }
    const before = runtime.status(); await runtime.stop();
    return { validation, deferred, before, after: runtime.status(), effects, pending: pending.size, stoppedReconcile: runtime.reconcileSession('s'),
      globs: ['**/*.js', 'a?.js', 'a[1].js', '😀*'].map(g => [runtime.globToRegex(g).source, runtime.matchGlob('a.js', g)]) };
  });
});

test('aux journals preserve rotation, clipping and logged failure returns', async () => {
  await compare('auxLog', api => {
    const files = new Map(), effects = [];
    const missing = () => { const e = new Error('absent'); e.code = 'ENOENT'; throw e; };
    const fileSystem = { mkdirSync() {}, readFileSync: file => files.get(file) ?? missing(),
      appendFileSync: (file, text) => files.set(file, (files.get(file) || '') + text), statSync: file => ({ size: Buffer.byteLength(files.get(file)) }),
      writeFileSync: (file, text) => files.set(file, text), renameSync: (a, b) => { files.set(b, files.get(a)); files.delete(a); },
      readdirSync: () => [...files.keys()].map(f => path.basename(f)), unlinkSync: f => files.delete(f) };
    const log = api.createAuxRunLog({ dir: '/fixture', fileSystem, now: () => 42, maxRunsPerSession: 2, maxFieldChars: 2000, log: (...a) => effects.push(a) });
    const entries = [];
    for (let i = 0; i < 5; i++) entries.push(log.record('s/😀', { runId: `r${i}`, prompt: 'x'.repeat(1500), anchorMessageId: 'm', taskId: 't' }));
    return { entries, list: log.list('s/😀'), limited: log.list('s/😀', { limit: 1 }), get: log.get('s/😀', 'r4'), byTask: log.byTask('s/😀', 't'), byAnchor: log.byAnchor('s/😀', 'm'), sessions: log.sessions(), missing: log.list('missing'), effects };
  });
});

test('annotation custom configuration does not contaminate the default cache', async () => {
  const config = path.join(scratch, 'annotation.json');
  fs.writeFileSync(config, JSON.stringify([{ url: 'http://fixture/a', match: { session: '^s', src: '😀' } }, { url: 'https://fixture/b' }, { url: 'ftp://invalid' }, { url: 'http://fixture/bad', match: { src: '(' } }]));
  await compare('annotation', api => {
    api._resetForTests();
    return [api.loadTargets(config), api.relayTargets({ sessionId: 's', src: '😀' }, config), api.relayTargets({ sessionId: 'x', src: '' }, config), api.loadTargets(path.join(scratch, 'missing'))];
  });
});

test('host ports keep locality, rollback and persistence error boundaries', async () => {
  await compare('pushHost', async api => {
    let handler, fail = true; const effects = [], subscriptions = new Map([['old', { endpoint: 'old' }]]);
    api.mountPushHostRoute({ post: (_path, fn) => { handler = fn; } }, { isLocal: req => req.local, logger: quiet,
      push: { subscriptions, cfg: {}, saveSubscriptions: async () => { if (fail) throw new Error('disk full'); }, sendPushToAll() {}, sendBarkNotification() {}, sendWebhookNotification() {}, businessPush: { notify() {} } } });
    async function invoke(op, body, local = true) { const r = { statusCode: 200, status(n) { this.statusCode = n; return this; }, json(value) { effects.push([this.statusCode, value]); return this; } }; await handler({ local, body: { op, body } }, r); }
    await invoke('subscribe', { endpoint: 'new' }); await invoke('unsubscribe', { endpoint: 'old' }); const rolledBack = [...subscriptions];
    fail = false; await invoke('subscribe', { endpoint: 'new' }); await invoke('nope', {}); await invoke('subscribe', {}, false);
    return { effects, rolledBack, subscriptions: [...subscriptions] };
  });
  await compare('eventsHost', async api => {
    const effects = [], session = { id: 's', dirId: 'd', triggers: [] };
    const runtime = api.createEventsRuntime({ persistedSessions: new Map([['s', session]]), now: () => 0, randomUUID: () => 'id', annotation: { CONFIG: 'fixture', loadTargets: () => [] },
      sessionPersistence: { mutate: (source, cb) => { effects.push(source); cb(); } }, triggerRuntime: { reconcileSession: id => effects.push(['reconcile', id]), fireTrigger: (...a) => effects.push(a) }, appendEvent: (...a) => effects.push(a), logger: quiet });
    const out = [];
    for (const body of [{ op: 'identity' }, { op: 'trigger-add', id: 's', trigger: { id: 't' }, label: 'label' }, { op: 'trigger-replace', id: 's', tid: 't', trigger: { id: 't', prompt: 'p' } }, { op: 'trigger-test', id: 's', trigger: { id: 't' } }, { op: 'trigger-delete', id: 's', tid: 't' }, { op: 'annotation-get' }]) out.push(await runtime.handle(body));
    return { out, effects, session };
  });
});

test('caught trigger host failures remain contained, redacted and baseline-equivalent', async () => {
  for (const fault of ['root', 'watch', 'path', 'cron', 'close', 'close-async', 'stop', 'background', 'deferred', 'post-turn']) {
    await compare('triggers', async api => {
      const failure = () => { throw new Error('/Users/private/project token=sk-fixture-only'); };
      const logs = [], effects = [], timers = new Map(), callbacks = [], watchers = [], bus = new EventEmitter();
      const fileFault = ['root', 'watch', 'path', 'close', 'close-async'].includes(fault);
      const trigger = { id: 't', enabled: true, cooldownMs: 0, prompt: 'go', type: fileFault ? 'file-change' : fault === 'post-turn' ? 'post-turn' : 'schedule', paths: ['*.js'], cron: '* * * * *' };
      const session = { id: 's', dirId: 'd', worktreePath: '/fixture', triggers: [trigger] };
      const chat = { isStreaming: fault === 'deferred' };
      let sequence = 0;
      const runtime = api.createSessionTriggers({
        crypto: { randomUUID: () => 'unused' }, now: () => 1000000,
        cron: { validate: () => true, schedule(_expression, callback) {
          if (fault === 'cron') failure();
          callbacks.push(callback);
          return { stop() { if (fault === 'stop') failure(); effects.push('cron-stop'); } };
        } },
        chokidar: { watch() {
          if (fault === 'watch') failure();
          const watcher = new EventEmitter();
          watcher.close = () => {
            if (fault === 'close') failure();
            if (fault === 'close-async') return Promise.reject(new Error('/Users/private/project token=sk-fixture-only'));
            effects.push('watch-close'); return Promise.resolve();
          };
          watchers.push(watcher); return watcher;
        } },
        fs: { existsSync() { if (fault === 'root') failure(); return true; } },
        path: { sep: path.sep, relative(...args) { if (fault === 'path') failure(); return path.relative(...args); } },
        bus, persistedSessions: new Map([['s', session]]), chatSessions: new Map([['s', chat]]),
        sessionPersistence: { mutate(_source, callback) { return callback(); } },
        saveBestEffort() { if (['background', 'deferred', 'post-turn'].includes(fault)) failure(); return true; },
        cwdForSession: () => '/fixture', appendEvent: (...args) => effects.push(args), chatBroadcast: (...args) => effects.push(args),
        timers: { setTimeout(callback, delay) { const id = ++sequence; timers.set(id, { callback, delay }); return id; }, clearTimeout: id => timers.delete(id) },
        logger: { info() {}, warn: (event, fields) => logs.push({ event, fields }) },
      });
      assert.doesNotThrow(() => runtime.start(), fault);
      if (fault === 'path') assert.doesNotThrow(() => watchers[0].emit('change', '/fixture/a.js'));
      if (fault === 'background' || fault === 'deferred') assert.doesNotThrow(() => callbacks[0]());
      if (fault === 'deferred') {
        assert.equal(timers.size, 1); chat.isStreaming = false;
        for (const [id, timer] of [...timers]) { timers.delete(id); assert.doesNotThrow(() => timer.callback()); }
      }
      if (fault === 'post-turn') assert.doesNotThrow(() => bus.emit('chat:turn-complete', 's', chat, { resultDurable: true }));
      await runtime.stop();
      const expectedEvent = { root: 'trigger_watch_root_failed', watch: 'trigger_watch_failed', path: 'trigger_watch_event_failed',
        cron: 'trigger_cron_failed', close: 'trigger_watcher_close_failed', 'close-async': 'trigger_watcher_close_failed',
        stop: 'trigger_cron_stop_failed', background: 'trigger_background_fire_failed', deferred: 'trigger_deferred_fire_failed',
        'post-turn': 'trigger_post_turn_failed' }[fault];
      assert.equal(logs.length, 1, fault);
      assert.equal(logs[0].event, expectedEvent);
      assert.equal(logs[0].fields.error, 'trigger runtime failed');
      assert.doesNotMatch(JSON.stringify(logs), /Users\/private|sk-fixture|token=/);
      assert.deepEqual(runtime.status(), { started: false, watchers: 0, cronTasks: 0, debouncers: 0, deferred: 0, pendingClosures: 0 });
      assert.equal(timers.size, 0);
      assert.equal(bus.listenerCount('chat:turn-complete'), 0);
      return { fault, logs, effects, status: runtime.status(), timers: timers.size };
    });
  }
});

test('aux mkdir failure returns the recorded evidence and reports its original error', async () => {
  await compare('auxLog', api => {
    const logs = [];
    const store = api.createAuxRunLog({ dir: '/fixture', now: () => 42,
      fileSystem: { mkdirSync() { throw new Error('fixture directory unavailable'); } },
      log: (event, fields) => logs.push({ event, fields }),
    });
    const entry = store.record('s', { runId: 'run', prompt: 'evidence retained' });
    assert.equal(entry.runId, 'run');
    assert.deepEqual(logs, [{ event: 'aux_run_log_mkdir_failed', fields: { dir: '/fixture', error: 'fixture directory unavailable' } }]);
    return { entry, logs };
  });
});

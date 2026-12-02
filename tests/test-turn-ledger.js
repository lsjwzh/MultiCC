'use strict';

// Terminal turn ledger (status plan v4, step 2 — shadow mode): contract,
// ledger state machine, second-evidence readers, hook shim, runtime wiring and
// the adapter flags that carry the injected hooks.

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const os = require('os');
const path = require('path');
const { spawnSync } = require('child_process');

const contract = require('../src/native/binding').getTurnLedgerContract();
const { normalizeEnvelope, transitionId } = contract;
const legacyContract = require('./helpers/legacy-turn-ledger-contract');
const { createTurnLedger } = require("../src/native/binding").turnLedgerOwner;
const legacyEvidence = require('./helpers/legacy-turn-end-evidence');
const { getNative, gatewayPath } = require('../src/native/binding');
const confirmTurnEnd = input => getNative().confirmTurnEnd(input);
const { createHookInstaller, WRAPPER_SOURCE } = require("../src/native/binding").turnHookInstaller;
const { createTurnLedgerRuntime } = require('../src/native/binding').turnLedgerRuntime;
const { createTurnLedgerHost, mountTurnLedgerHostRoute, TURN_LEDGER_PATH: HOST_PATH } = require('../src/native/binding').hostReadRoutes;

function writeSpoolFixture(dir, row) {
  fs.mkdirSync(dir, { recursive: true });
  const name = `${String(row.ts).padStart(15, '0')}-${row.eventId}.json`;
  fs.writeFileSync(path.join(dir, name), JSON.stringify(row));
}

function tmpDir(t) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'turn-ledger-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  return dir;
}

// Deterministic ledger: scheduled confirms run only when flush() is awaited.
function harness(verdicts = []) {
  const queue = [];
  const transitions = [];
  let n = 0;
  const ledger = createTurnLedger({
    now: () => 1000,
    schedule: fn => queue.push(fn),
    confirmTurnEnd: async () => verdicts.shift() || 'pending',
    onTransition: t => transitions.push(t),
  });
  const ev = (event, extra = {}) => ledger.apply({
    v: 1, eventId: `e${++n}`, ts: 1000 + n, sessionId: 's1', epoch: 1, cli: 'claude', event, ...extra,
  });
  const flush = async () => {
    while (queue.length) { queue.shift()(); await new Promise(r => setImmediate(r)); }
  };
  return { ledger, ev, flush, transitions, state: () => ledger.snapshot('s1')?.state };
}

test('contract: envelopes are validated and transition ids are stable', () => {
  const ok = { v: 1, eventId: 'a-1', ts: 5, sessionId: 's1', epoch: 1, event: 'Stop' };
  assert.ok(normalizeEnvelope(ok));
  assert.equal(normalizeEnvelope({ ...ok, v: 2 }), null);
  assert.equal(normalizeEnvelope({ ...ok, event: 'Bogus' }), null);
  assert.equal(normalizeEnvelope({ ...ok, ts: 0 }), null);
  assert.equal(transitionId({ sessionId: 's', epoch: 2, turnId: 't', seq: 3, state: 'D' }), 's:2:t:3:D');
});

test('contract: native spool records match the frozen reader including field order and identity', () => {
  const base = { v: 1, sessionId: 'sid', eventId: 'eid', event: 'Stop', ts: 1 };
  const id = { toString: () => 'object-id' };
  const long = 'a'.repeat(31) + '😀' + '文'.repeat(1100);
  const records = [
    undefined, null, false, 1, [], { ...base, v: '1' },
    ...[...legacyContract.HOOK_EVENTS].map(event => ({ ...base, event })),
    ...['', true, 0, 17, id, 'A_:.-9', 'x'.repeat(128), 'x'.repeat(129), 'a\n', Symbol('s')].map(sessionId => ({ ...base, sessionId })),
    ...[NaN, Infinity, -1, '0x10', 33n, null, {}, true].map(ts => ({ ...base, ts })),
    ...[-0, 0.1, null, '7', 2, 1e21].map(n => ({ ...base, epoch: n, cliPid: n, backgroundTasks: n })),
    { ...base, eventId: id, cli: long, cliSessionId: long, turnId: long, transcriptPath: long,
      source: long, reason: long, notificationType: '', toolName: 4, error: long, stopHookActive: false, promptHead: long },
  ];
  for (const raw of records) {
    const expected = legacyContract.normalizeEnvelope(raw);
    const actual = normalizeEnvelope(raw);
    assert.deepEqual(actual, expected);
    if (expected) {
      assert.deepEqual(Object.keys(actual), Object.keys(expected));
      assert.equal(actual.eventId, expected.eventId);
      assert.equal(actual.sessionId, expected.sessionId);
    }
  }
  function trace(normalize) {
    const reads = [];
    const value = normalize(new Proxy({ ...base, epoch: 2, cliPid: 3, stopHookActive: true, backgroundTasks: 1 }, {
      get(obj, key) { reads.push(key); return obj[key]; },
    }));
    return { value, reads };
  }
  assert.deepEqual(trace(normalizeEnvelope), trace(legacyContract.normalizeEnvelope));
  const failure = new Error('spool getter');
  assert.throws(() => normalizeEnvelope({ ...base, get eventId() { throw failure; } }), err => err === failure);
  contract.HOOK_EVENTS.add('Custom');
  try { assert.equal(normalizeEnvelope({ ...base, event: 'Custom' }).event, 'Custom'); }
  finally { contract.HOOK_EVENTS.delete('Custom'); }
});

test('contract: transition ids and ownership project identically to the frozen contract', () => {
  for (const key of ['HOOK_EVENTS', 'OWNERSHIP', 'E_REASONS', 'SILENT_E_REASONS']) {
    assert.deepEqual(contract[key], legacyContract[key]);
    assert.equal(Object.isFrozen(contract[key]), Object.isFrozen(legacyContract[key]));
  }
  for (const ownership of [...Object.values(legacyContract.OWNERSHIP), null, {}, 'other']) {
    assert.deepEqual(contract.projectLiveness(ownership), legacyContract.projectLiveness(ownership));
  }
  for (const turnId of [undefined, -0, false, 1n, 'x', '\ud800']) {
    const args = { sessionId: ['s'], epoch: 0, turnId, seq: 3, state: 'W' };
    assert.equal(transitionId(args), legacyContract.transitionId(args));
  }
  assert.throws(() => transitionId({ state: Symbol() }), TypeError);
});

test('ledger: Stop is only a candidate until evidence confirms it', async () => {
  const h = harness(['pending', 'confirmed']);
  h.ev('SessionStart');
  assert.equal(h.state(), null);  // no turn yet
  h.ev('UserPromptSubmit', { turnId: 'p1', promptHead: '修 bug' });
  assert.equal(h.state(), 'P');
  assert.equal(h.ev('Stop', { turnId: 'p1', transcriptPath: '/x' }), 'stop_candidate');
  assert.equal(h.state(), 'P');
  assert.equal(h.ledger.snapshot('s1').stopPending, true);
  await h.flush();
  assert.equal(h.state(), 'D');
  assert.equal(h.ledger.snapshot('s1').promptHead, '修 bug');
  assert.deepEqual(h.transitions.map(t => t.to), ['P', 'D']);
});

test('ledger: question tools and permission prompts are W, answering resumes P', () => {
  const h = harness();
  h.ev('UserPromptSubmit', { turnId: 'p1' });
  h.ev('PreToolUse', { turnId: 'p1', toolName: 'Bash' });
  assert.equal(h.state(), 'P');
  h.ev('PreToolUse', { turnId: 'p1', toolName: 'AskUserQuestion' });
  assert.equal(h.state(), 'W');
  h.ev('PostToolUse', { turnId: 'p1', toolName: 'AskUserQuestion' });
  assert.equal(h.state(), 'P');
  h.ev('Notification', { notificationType: 'permission_prompt' });
  assert.equal(h.state(), 'W');
});

test('ledger: continued, interrupted and background verdicts', async () => {
  const cont = harness(['continued']);
  cont.ev('UserPromptSubmit', { turnId: 'p1' });
  cont.ev('Stop', { turnId: 'p1' });
  await cont.flush();
  assert.equal(cont.state(), 'P');
  assert.equal(cont.ledger.snapshot('s1').stopPending, false);

  const intr = harness(['interrupted']);
  intr.ev('UserPromptSubmit', { turnId: 'p1' });
  intr.ev('Stop', { turnId: 'p1' });
  await intr.flush();
  assert.equal(intr.state(), 'E');
  const last = intr.transitions.at(-1);
  assert.equal(last.reason, 'interrupted');
  assert.equal(last.silent, true);

  const bg = harness(['confirmed']);
  bg.ev('UserPromptSubmit', { turnId: 'p1' });
  bg.ev('Stop', { turnId: 'p1', backgroundTasks: 2 });
  await bg.flush();
  assert.equal(bg.state(), 'B');
});

test('ledger: unconfirmed Stop stays P after retries are exhausted', async () => {
  const h = harness([]);
  h.ev('UserPromptSubmit', { turnId: 'p1' });
  h.ev('Stop', { turnId: 'p1' });
  await h.flush();
  assert.equal(h.state(), 'P');
});

test('ledger: StopFailure, Interrupt and SessionEnd without Stop are E', () => {
  const a = harness();
  a.ev('UserPromptSubmit', { turnId: 'p1' });
  a.ev('StopFailure', { turnId: 'p1' });
  assert.equal(a.state(), 'E');
  assert.equal(a.ledger.snapshot('s1').reason, 'api-error');

  const b = harness();
  b.ev('UserPromptSubmit', { turnId: 'p1' });
  b.ev('Interrupt', { turnId: 'p1' });
  assert.equal(b.ledger.snapshot('s1').reason, 'interrupted');

  const c = harness();
  c.ev('UserPromptSubmit', { turnId: 'p1' });
  c.ev('SessionEnd', { reason: 'other' });
  assert.equal(c.state(), 'E');
  assert.equal(c.ledger.snapshot('s1').reason, 'unknown-interruption');
});

test('ledger: SessionEnd right after Stop lets evidence decide', async () => {
  const h = harness(['confirmed']);
  h.ev('UserPromptSubmit', { turnId: 'p1' });
  h.ev('Stop', { turnId: 'p1' });
  h.ev('SessionEnd', { reason: 'prompt_input_exit' });
  await h.flush();
  assert.equal(h.state(), 'D');
  assert.equal(h.ledger.snapshot('s1').ownership, 'ended');
});

test('ledger: duplicates, stale epochs and stale turns never mutate the turn', () => {
  const h = harness();
  const env = { v: 1, eventId: 'dup', ts: 1, sessionId: 's1', epoch: 2, cli: 'codex', event: 'UserPromptSubmit', turnId: 't2', promptHead: 'hi' };
  assert.equal(h.ledger.apply(env), 'applied');
  assert.equal(h.ledger.apply(env), 'duplicate');
  assert.equal(h.ledger.apply({ ...env, eventId: 'old', epoch: 1, event: 'StopFailure' }), 'stale_epoch');
  assert.equal(h.ledger.apply({ ...env, eventId: 'x', event: 'StopFailure', turnId: 't1' }), 'stale_turn');
  assert.equal(h.state(), 'P');
  // A newer epoch (CLI relaunch) resets the turn but keeps the title.
  h.ledger.apply({ ...env, eventId: 'new', epoch: 3, event: 'SessionStart', turnId: null });
  assert.equal(h.state(), null);
  assert.equal(h.ledger.snapshot('s1').promptHead, 'hi');
});

test('evidence: Claude stop_hook_summary / interrupt and Codex task_complete', async t => {
  const file = path.join(tmpDir(t), 'rollout.jsonl');
  const baseline = legacyEvidence.createTurnEndEvidence({ fs });
  async function check(cli, text, want, turnId = 't1') {
    fs.writeFileSync(file, text);
    const args = { cli, turnId, transcriptPath: file };
    assert.equal(await baseline(args), want);
    assert.equal(await confirmTurnEnd(args), want);
  }
  const J = JSON.stringify;
  const prompt = J({ type: 'user', message: { content: 'do it' } });
  const summary = p => J({ type: 'system', subtype: 'stop_hook_summary', preventedContinuation: p });
  const intr = J({ type: 'user', message: { content: [{ type: 'text', text: '\uFEFF[Request interrupted by user]' }] } });
  const meta = J({ type: 'user', isMeta: true, message: { content: 'caveat' } });
  const side = J({ type: 'system', subtype: 'stop_hook_summary', isSidechain: [], preventedContinuation: true });
  const user = content => J({ type: 'user', message: { content } });
  for (const [lines, expected] of [
    [[prompt, summary(false)], 'confirmed'], [[prompt, summary(true)], 'continued'],
    [[summary(false), prompt], 'pending'], [[prompt, summary(false), meta, side], 'confirmed'],
    [[prompt, intr], 'interrupted'], [[summary('true'), '{bad'], 'confirmed'],
    [[intr, user([{ type: 'tool_result' }])], 'interrupted'],
    [[intr, user([{ type: 'text', text: '' }])], 'pending'],
    [[user([{ type: 'text', text: false }, { type: 'text', text: ['[Request interrupted by user'] }])], 'interrupted'],
  ]) await check('claude', lines.join('\r\n'), expected);
  const ev = (type, turn) => J({ type: 'event_msg', payload: { type, turn_id: turn } });
  await check('codex', [ev('task_started', 't1'), ev('task_complete', 't1')].join('\n'), 'confirmed');
  await check('codex', [ev('task_complete', 't0'), ev('task_started', 't1')].join('\n'), 'pending');
  await check('codex', ev('turn_aborted', 't1'), 'interrupted');
  await check('codex', ev('turn_aborted', '\ud800'), 'interrupted', '\ud800');
  await check('codex', ev('turn_aborted', '\ud801'), 'pending', '\ud800');
  await check('codex', ev('task_complete', ''), 'pending', '');
  await check('other', summary(false), 'pending');
  const tailSize = 256 * 1024;
  const atBoundary = ev('task_complete', 't1').padEnd(tailSize, ' ');
  await check('codex', atBoundary, 'confirmed');
  await check('codex', '\n' + atBoundary, 'pending');
  await check('codex', '坏'.repeat(tailSize) + '\n' + ev('task_complete', 't1'), 'confirmed');
  await check('claude', Buffer.concat([Buffer.from(summary(false) + '\n'), Buffer.from([0xff])]), 'confirmed');
  fs.unlinkSync(file);
  const missing = { cli: 'codex', turnId: 't1', transcriptPath: file };
  assert.equal(await baseline(missing), 'pending');
  assert.equal(await confirmTurnEnd(missing), 'pending');
});

test('停止事件经默认运行入口读取转录后才标记完成', { timeout: 5000 }, async t => {
  const dataDir = tmpDir(t);
  const transcriptPath = path.join(dataDir, 'rollout.jsonl');
  const spool = path.join(dataDir, 'turn-hooks', 'spool', 's1');
  const base = { v: 1, epoch: 1, sessionId: 's1', turnId: 't1', cli: 'codex' };
  const schedules = [];
  let finish;
  const completed = new Promise(resolve => { finish = resolve; });
  const rt = createTurnLedgerRuntime({
    dataDir,
    ledgerOptions: {
      schedule: fn => schedules.push(fn),
      onTransition: transition => { if (transition.to === 'D') finish(transition); },
    },
  });
  fs.mkdirSync(spool, { recursive: true });
  writeSpoolFixture(spool, { ...base, event: 'UserPromptSubmit', eventId: 'start', ts: 1 });
  writeSpoolFixture(spool, { ...base, event: 'Stop', eventId: 'stop', ts: 2, transcriptPath });
  t.after(() => rt.stop());
  await rt.start().ready;
  assert.equal(rt.snapshot('s1').state, 'P');
  assert.equal(rt.snapshot('s1').stopPending, true);
  fs.writeFileSync(transcriptPath, JSON.stringify({ type: 'event_msg', payload: { type: 'task_complete', turn_id: 't1' } }));
  assert.equal(schedules.length, 1);
  schedules.shift()();
  assert.equal((await completed).turnId, 't1');
  assert.equal(rt.snapshot('s1').stopPending, false);
});

// Drive watcher/timer arrivals while the first *real* cursor holds its claim.
// No sleeps or wall-clock races: opening the latch releases only delivery to JS.
function pausedSpool(t) {
  const addon = getNative();
  const dataDir = tmpDir(t);
  const dir = path.join(dataDir, 'turn-hooks', 'spool', 's1');
  fs.mkdirSync(dir, { recursive: true });
  const events = [];
  let opened = 0;
  let wake;
  let announce;
  let resume;
  const claimed = new Promise(resolve => { announce = resolve; });
  const release = new Promise(resolve => { resume = resolve; });
  const runtime = addon.turnLedgerRuntimeApi({
    native: {
      confirmTurnEnd: addon.confirmTurnEnd,
      openTurnSpool(root) {
        const cursor = addon.openTurnSpool(root);
        const pause = ++opened === 1;
        let first = true;
        return {
          async nextPage() {
            const page = await cursor.nextPage();
            if (pause && first) {
              first = false;
              announce();
              await release;
            }
            return page;
          },
          nextSync: () => cursor.nextSync(),
          beginDelivery: () => cursor.beginDelivery(),
          endDelivery: () => cursor.endDelivery(),
          applied: () => cursor.applied(),
          cancel: () => cursor.cancel(),
        };
      },
    },
    createInstaller: () => ({}),
    createLedger: () => ({ apply: event => events.push(event.eventId), tick() {} }),
    normalize: contract.normalizeEnvelope,
    watch(_root, _period, fn) { wake = fn; return () => {}; },
  }).createTurnLedgerRuntime({ dataDir });
  t.after(() => { resume(); runtime.stop(); });
  function write(name, eventId) {
    fs.writeFileSync(path.join(dir, name), JSON.stringify({
      v: 1, cli: 'codex', epoch: 1, sessionId: 's1', event: 'UserPromptSubmit', eventId, ts: 1,
    }));
  }
  return { runtime, events, dir, write, claimed, resume, opened: () => opened, watcher: () => wake };
}

test('spool coalesces watcher changes during a read and timers only join', { timeout: 30_000 }, async t => {
  const h = pausedSpool(t);
  h.write('001.json', 'initial');
  const ready = h.runtime.start().ready;
  await h.claimed;
  assert.equal(fs.existsSync(path.join(h.dir, '001.json')), false);
  // Same public filename, newer payload, after the old version was claimed.
  h.write('001.json', 'replacement');
  h.write('002.json', 'another');
  const notify = h.watcher();
  notify(); notify(true); notify(true); notify();
  h.resume();
  await ready;
  assert.equal(h.opened(), 2);
  assert.deepEqual(h.events, ['initial', 'replacement', 'another']);
  assert.deepEqual(fs.readdirSync(h.dir), []);
});

for (const takeover of ['restart', 'sync']) {
  test('spool recovers unacknowledged claims on ' + takeover, { timeout: 30_000 }, async t => {
    const h = pausedSpool(t);
    h.write('001.json', 'old');
    h.write('002.json', 'last');
    h.write('.ignored.json', 'hidden');
    const stale = h.runtime.start().ready;
    const notify = h.watcher();
    await h.claimed;
    h.write('001.json', 'new');
    notify(); notify();
    if (takeover === 'restart') {
      h.runtime.stop();
      notify(true); // an already queued callback from the closed subscription
      await h.runtime.start().ready;
    } else {
      h.runtime.sweep();
    }
    assert.deepEqual(h.events, ['old', 'new', 'last']);
    h.resume();
    await stale;
    assert.equal(h.opened(), 2);
    assert.deepEqual(h.events, ['old', 'new', 'last']);
    assert.deepEqual(fs.readdirSync(h.dir), ['.ignored.json']);
  });
}

test('stopping a partially acknowledged page preserves every remaining record in order', async t => {
  const root = path.join(tmpDir(t), 'spool');
  const dir = path.join(root, 's1');
  fs.mkdirSync(dir, { recursive: true });
  const names = Array.from({ length: 70 }, (_, n) => String(n).padStart(3, '0') + '.json');
  for (const name of names) fs.writeFileSync(path.join(dir, name), '{}');
  const addon = getNative();
  const first = addon.openTurnSpool(root);
  t.after(() => first.cancel());
  const batch = JSON.parse(await first.nextPage());
  assert.ok(batch.length > 1 && batch.length < names.length);
  assert.deepEqual(batch.map(row => row[1]), names.slice(0, batch.length));
  // A second consumer must not replay records being delivered by a live one.
  const other = addon.openTurnSpool(root);
  try { assert.equal(JSON.parse(await other.nextPage()), null); } finally { other.cancel(); }
  first.applied();
  first.cancel();
  const restarted = addon.openTurnSpool(root);
  t.after(() => restarted.cancel());
  const remaining = [];
  for (;;) {
    const page = JSON.parse(await restarted.nextPage());
    if (!page.length) break;
    for (const [, name] of page) { remaining.push(name); restarted.applied(); }
  }
  assert.deepEqual(remaining, names.slice(1));
  assert.deepEqual(fs.readdirSync(dir), []);
});

test('turn hook binary projects, redacts and spools atomically', t => {
  const spool = tmpDir(t);
  const env = { ...process.env, MULTICC_TURN_HOOK_SPOOL: spool, MULTICC_TURN_HOOK_SESSION: 's1', MULTICC_TURN_HOOK_EPOCH: '4', MULTICC_TURN_HOOK_CLI: 'claude' };
  const r = spawnSync(gatewayPath(), ['turn-hook'], {
    env, input: JSON.stringify({
      hook_event_name: 'UserPromptSubmit', session_id: 'c1', prompt_id: 'p1',
      prompt: '<system-reminder>x</system-reminder>\n请用 sk-abcdef1234567890 部署\n第二行',
      error: 'api_key=abc123',
    }),
  });
  assert.equal(r.status, 0);
  assert.equal(r.stdout.length, 0);
  const files = fs.readdirSync(path.join(spool, 's1'));
  assert.equal(files.length, 1);
  assert.match(files[0], /^\d{15}-[0-9a-f-]{36}\.json$/);
  assert.equal(fs.statSync(path.join(spool, 's1', files[0])).mode & 0o777, 0o600);
  const written = JSON.parse(fs.readFileSync(path.join(spool, 's1', files[0]), 'utf8'));
  assert.ok(normalizeEnvelope(written));
  assert.equal(written.turnId, 'p1');
  assert.equal(written.epoch, 4);
  assert.equal(written.promptHead, '请用 [redacted] 部署');
  assert.equal(written.prompt, undefined);
  assert.equal(written.error, 'api_key=[redacted]');

  // Garbage input or a missing spool env is a silent no-op, never a CLI error.
  assert.equal(spawnSync(gatewayPath(), ['turn-hook'], { env, input: 'not json' }).status, 0);
  assert.equal(spawnSync(gatewayPath(), ['turn-hook'], { env: { PATH: process.env.PATH }, input: '{}' }).status, 0);
});

test('hook installer: fixed wrapper path and per-CLI injection shapes', t => {
  const binDir = tmpDir(t);
  const inst = createHookInstaller({ binDir });
  assert.equal(inst.install(), path.join(binDir, 'multicc-turn-hook'));
  assert.equal(fs.readFileSync(inst.wrapperPath, 'utf8'), WRAPPER_SOURCE);
  assert.ok(fs.statSync(inst.wrapperPath).mode & 0o100);
  const workerFile = path.join(binDir, 'multicc-turn-hook.gateway');
  assert.equal(fs.readFileSync(workerFile, 'utf8'), gatewayPath());
  assert.equal(fs.statSync(workerFile).mode & 0o777, 0o600);
  assert.equal(fs.existsSync(path.join(binDir, 'multicc-turn-hook.js')), false);
  inst.install();  // idempotent

  const settings = inst.claudeSettings({ ultracode: true });
  assert.equal(settings.ultracode, true);
  assert.equal(settings.hooks.Stop[0].hooks[0].command, inst.wrapperPath);
  assert.equal(settings.hooks.PreToolUse[0].matcher, 'AskUserQuestion|ExitPlanMode');

  const args = inst.codexConfigArgs();
  assert.ok(args.some(a => a.startsWith('hooks.Stop=[{hooks=[{type="command"')));
  assert.ok(args.every(a => !a.includes("'")));  // safe inside the adapter's single quotes

  // Wrapper is inert without the spool env (hooks outside multicc do nothing).
  const r = spawnSync('/bin/sh', [inst.wrapperPath], { env: { PATH: process.env.PATH }, input: '{}' });
  assert.equal(r.status, 0);

  const spool = tmpDir(t);
  const oldSession = spawnSync('/bin/sh', [inst.wrapperPath], {
    env: { PATH: process.env.PATH, MULTICC_TURN_HOOK_SPOOL: spool, MULTICC_TURN_HOOK_SESSION: 'old-session' },
    input: '{"hook_event_name":"Stop"}',
  });
  assert.equal(oldSession.status, 0);
  assert.equal(oldSession.stdout.length, 0);
  assert.equal(fs.readdirSync(path.join(spool, 'old-session')).length, 1);
});

test('runtime: prepareTerminal injects env/settings and sweep ingests the spool', async t => {
  const dataDir = tmpDir(t);
  const binDir = tmpDir(t);
  const logs = [];
  const rt = createTurnLedgerRuntime({
    dataDir,
    installer: createHookInstaller({ binDir }),
    logger: { log: m => logs.push(m), warn: m => logs.push(m) },
    ledgerOptions: { schedule: () => {} },
  });

  const termEnv = {};
  const out = rt.prepareTerminal({ id: 's1', cli: 'claude', effort: ' UltraCode ' }, termEnv);
  assert.equal(termEnv.MULTICC_TURN_HOOK_SESSION, 's1');
  assert.equal(termEnv.MULTICC_TURN_HOOK_EPOCH, '1');
  assert.equal(termEnv.MULTICC_TURN_HOOK_NODE, process.execPath);
  const settingsFile = path.join(dataDir, 'turn-hooks', 'settings', 's1.json');
  assert.equal(out.turnHookSettingsArg, `'${settingsFile}'`);
  assert.equal(JSON.parse(fs.readFileSync(settingsFile, 'utf8')).ultracode, true);

  const env2 = {};
  const codex = rt.prepareTerminal({ id: 's2', cli: 'codex' }, env2);
  assert.ok(codex.turnHookConfigArgs.length > 0);
  rt.prepareTerminal({ id: 's1', cli: 'claude' }, {});
  assert.equal(JSON.parse(fs.readFileSync(path.join(dataDir, 'turn-hooks', 'sessions.json'), 'utf8')).s1.epoch, 2);

  // Unhooked CLIs and bad ids pass through untouched.
  const plain = { id: 's3', cli: 'gemini' };
  assert.equal(rt.prepareTerminal(plain, {}), plain);
  assert.equal(rt.prepareTerminal({ id: '../x', cli: 'claude' }, {}).turnHookSettingsArg, undefined);

  const spool = path.join(dataDir, 'turn-hooks', 'spool', 's1');
  writeSpoolFixture(spool, { v: 1, eventId: 'e1', ts: 1, sessionId: 's1', epoch: 2, cli: 'claude', event: 'UserPromptSubmit', turnId: 'p1' });
  writeSpoolFixture(spool, { v: 1, eventId: 'e2', ts: 2, sessionId: 's1', epoch: 2, cli: 'claude', event: 'Notification', notificationType: 'permission_prompt' });
  fs.writeFileSync(path.join(spool, '000000000000003-bad.json'), '{oops');
  rt.sweep();
  assert.deepEqual(fs.readdirSync(spool), []);
  assert.equal(rt.snapshot('s1').state, 'W');
  assert.ok(logs.some(m => /shadow\] s1 -→P/.test(m)));
  assert.ok(logs.some(m => /malformed/.test(m)));
});

test('adapters: terminal commands carry the injected hook flags', () => {
  const { createClaudeAdapter } = require('../src/native/binding');
  const { createCodexAdapter } = require('../src/native/binding').codexAdapter;
  const claude = createClaudeAdapter({
    cmd: 'claude', resolveSessionWireModel: m => m, claudeDefaultModel: () => null,
    cliEffortLevel: () => null, normalizeEffort: e => (e ? String(e).trim().toLowerCase() : null),
    debugLogClaudeInvoke: () => {},
  });
  const codex = createCodexAdapter({
    cmd: 'codex', codexReasoningConfigArg: () => null, codexModelConfigArg: () => null, multiccImgHint: 'hint',
  });

  const withHook = claude.buildTerminalCmd({ id: 's1', effort: 'ultracode', turnHookSettingsArg: "'/d/s1.json'" });
  assert.match(withHook, / --settings '\/d\/s1\.json'/);
  assert.doesNotMatch(withHook, /"ultracode":true/);  // carried inside the settings file instead
  assert.match(claude.buildTerminalCmd({ id: 's1', effort: 'ultracode' }), /--settings '\{"ultracode":true\}'/);

  const cmd = codex.buildTerminalCmd({ id: 's2', turnHookConfigArgs: ['hooks.Stop=[{hooks=[]}]'] });
  assert.match(cmd, / -c 'hooks\.Stop=\[\{hooks=\[\]\}\]'/);
});

test('host port: raw launch/record and the codex trust RPC', async t => {
  const dataDir = tmpDir(t);
  const trustCalls = [];
  const installer = {
    install() {},
    claudeSettings() { return {}; },
    codexConfigArgs() { return []; },
    async codexTrustStatus(target) { trustCalls.push(['status', target]); return { state: 'trusted' }; },
    async codexGrantTrust(target) { trustCalls.push(['grant', target]); return { state: 'trusted' }; },
  };
  const rt = createTurnLedgerRuntime({
    dataDir, installer, logger: { log() {}, warn() {} }, ledgerOptions: { schedule: () => {} },
  });
  rt.prepareTerminal({ id: 's1', cli: 'codex' }, {});

  // Raw material only: the Rust front door assembles the snapshot.
  assert.deepEqual(Object.keys(rt.launch('s1')), ['epoch', 'cli', 'launchedAt', 'cwd', 'codexHome']);
  assert.equal(rt.launch('s1').cli, 'codex');
  assert.equal(rt.launch('missing'), null);
  assert.equal(rt.record('s1'), null);

  const spool = path.join(dataDir, 'turn-hooks', 'spool', 's1');
  writeSpoolFixture(spool, { v: 1, eventId: 'h1', ts: 5, sessionId: 's1', epoch: 1, cli: 'codex', event: 'UserPromptSubmit', turnId: 'p1' });
  rt.sweep();
  const record = rt.record('s1');
  assert.equal(record.sessionId, 's1');
  assert.equal(record.state, 'P');
  assert.equal(record.ownership, 'running');
  assert.equal(record.stopPending, false);
  assert.equal(record.lastEventAt, 5);

  const handle = createTurnLedgerHost({
    launch: id => rt.launch(id),
    record: id => rt.record(id),
    trust: input => rt.trust(input),
  });
  const ledger = await handle({ op: 'ledger', sessionId: 's1' });
  assert.equal(ledger.ok, true);
  assert.equal(ledger.launch.cli, 'codex');
  assert.equal(ledger.record.state, 'P');
  assert.deepEqual(await handle({ op: 'ledger', sessionId: 'missing' }), { ok: true, launch: null, record: null });
  assert.deepEqual(await handle({ op: 'launch', sessionId: 's1' }), { ok: true, launch: rt.launch('s1') });
  assert.deepEqual(
    await handle({ op: 'trust', write: false, codexHome: '/h', cwd: '/c' }),
    { ok: true, value: { state: 'trusted' } },
  );
  assert.deepEqual(
    await handle({ op: 'trust', write: true, codexHome: null, cwd: null }),
    { ok: true, value: { state: 'trusted' } },
  );
  assert.deepEqual(trustCalls, [['status', { codexHome: '/h', cwd: '/c' }], ['grant', { codexHome: null, cwd: null }]]);
  assert.deepEqual(await handle({ op: 'other' }), { ok: false });

  const failing = createTurnLedgerHost({
    launch: () => null,
    record: () => null,
    trust: async () => { throw new Error('codex app-server exited'); },
  });
  assert.deepEqual(
    await failing({ op: 'trust', write: false }),
    { ok: false, message: 'codex app-server exited' },
  );
});

test('host port: route accepts loopback only', async () => {
  const registered = {};
  const app = { post: (route, handler) => { registered[route] = handler; } };
  const seen = [];
  mountTurnLedgerHostRoute(app, {
    isLocal: req => req.local === true,
    launch: id => ({ id }),
    record: () => null,
    trust: async () => ({ state: 'trusted' }),
  });
  assert.equal(HOST_PATH, '/api/__host/turn-ledger');
  const handler = registered[HOST_PATH];
  assert.equal(typeof handler, 'function');

  const call = (req) => new Promise((resolve) => {
    const res = {
      status(code) { this.code = code; return this; },
      json(body) { resolve({ code: this.code || 200, body }); },
    };
    handler(req, res);
  });
  assert.deepEqual(await call({ local: false, body: { op: 'ledger' } }), { code: 404, body: { error: 'not found' } });
  const answer = await call({ local: true, body: { op: 'ledger', sessionId: 's9' } });
  assert.equal(answer.code, 200);
  assert.deepEqual(answer.body, { ok: true, launch: { id: 's9' }, record: null });
  void seen;
});

test('账本宿主与冻结实现保留读取顺序和异步信任失败', async () => {
  const frozen = require('./helpers/frozen-file-batch9/turn-ledger-host');
  const sentinel = new Error('read');
  async function exercise(create) {
    const calls = [];
    const handle = create({
      launch(id) { calls.push(['launch', id]); if (id === 'throw') throw sentinel; return 0; },
      record(id) { calls.push(['record', id]); return []; },
      trust(input) { calls.push(['trust', input]); return input.write ? Promise.reject('failed') : Promise.resolve(input); },
    });
    const answers = [];
    for (const op of ['ledger', 'launch', 'trust', 'unknown']) {
      for (const flag of [true, 1]) {
        answers.push(await handle({ get op() { calls.push('op'); return op; }, sessionId: flag, write: flag, cwd: 'dir' }));
      }
    }
    await assert.rejects(handle({ op: 'ledger', sessionId: 'throw' }), error => error === sentinel);
    return { calls, answers };
  }
  assert.deepEqual(await exercise(createTurnLedgerHost), await exercise(frozen.createTurnLedgerHost));
});

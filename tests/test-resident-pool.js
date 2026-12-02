'use strict';

// The resident pool is the only thing that retires a warm child for CAPACITY
// reasons. These tests pin the three properties that make that safe: a claimed
// lease (busy/queued) is never retired, a child that still delivers something is
// never retired, and retirement is a boundary-respecting request that the lane may
// place later — never a kill.

const test = require('node:test');
const assert = require('node:assert/strict');

const { DEFAULT_LIMIT, createResidentPool, selectEvictions } = require('../src/native/binding').residentPool;
const { createResidentPoolComposition } = require('../src/native/binding').residentPool;
const { createStreamRouter } = require("../src/native/binding").streamRouter;

// Only the ORDER of lastUsedAt matters to the policy, so the tests use one base
// and express age as an offset from it.
const BASE = 1_000_000;

function resident(name, lastUsedAt, extra = {}) {
  return { name, mode: 'legacy', busy: false, queued: 0, lastUsedAt, ...extra };
}

test('a pool under its cap retires nothing', () => {
  assert.deepEqual(selectEvictions({ residents: [], limit: 3 }), []);
  assert.deepEqual(selectEvictions({
    residents: [resident('a', BASE - 5), resident('b', BASE - 4), resident('c', BASE - 3)],
    limit: 3,
  }), []);
  assert.deepEqual(selectEvictions({ residents: [resident('a', BASE)], limit: 3 }), []);
});

test('over the cap the least-recently-used child gives up its place first', () => {
  const retired = selectEvictions({
    residents: [
      resident('newest', BASE - 1), resident('oldest', BASE - 900),
      resident('middle', BASE - 500), resident('second', BASE - 700),
    ],
    limit: 2,
  });
  // Exactly the excess (4 - 2), oldest use first — a sweep never over-retires.
  assert.deepEqual(retired.map(item => item.name), ['oldest', 'second']);
  assert.deepEqual(retired.map(item => item.reason), ['resident_pool_evict', 'resident_pool_evict']);
});

test('a claimed lease is never retired, however old it is', () => {
  const retired = selectEvictions({
    residents: [
      resident('busy-oldest', BASE - 900, { busy: true }),
      resident('queued-oldest', BASE - 800, { queued: 2 }),
      resident('idle-a', BASE - 700), resident('idle-b', BASE - 600),
    ],
    limit: 2,
  });
  // The two idle children fill the two places; the busy and queued ones keep
  // theirs because a turn is in flight on them.
  assert.deepEqual(retired.map(item => item.name), ['idle-a', 'idle-b']);
});

test('a child that still delivers something keeps its place', () => {
  const retired = selectEvictions({
    residents: [
      resident('has-background-task', BASE - 900), resident('has-lease', BASE - 800),
      resident('free-a', BASE - 700), resident('free-b', BASE - 600),
    ],
    limit: 2,
    blocked: name => (name === 'has-background-task' ? 'background_task'
      : name === 'has-lease' ? 'workspace_lease' : null),
  });
  assert.deepEqual(retired.map(item => item.name), ['free-a', 'free-b']);
});

test('an unreachable cap retires what it can and leaves the rest for a later sweep', () => {
  // Six warm children, cap 3, four of them mid-turn: only two can go, and the cap
  // stays unreachable rather than queuing a reclaim that would land mid-turn.
  const residents = [
    resident('a', BASE - 900, { busy: true }), resident('b', BASE - 800, { busy: true }),
    resident('c', BASE - 700, { busy: true }), resident('d', BASE - 600, { queued: 1 }),
    resident('e', BASE - 500), resident('f', BASE - 400),
  ];
  assert.deepEqual(selectEvictions({ residents, limit: 3 }).map(item => item.name), ['e', 'f']);
  // Nothing retirable at all is not an error.
  assert.deepEqual(selectEvictions({ residents: residents.slice(0, 4), limit: 1 }), []);
});

test('a disabled pool is a no-op, not an unbounded sweep', () => {
  const residents = [resident('a', BASE - 900), resident('b', BASE - 800)];
  assert.deepEqual(selectEvictions({ residents, limit: 0 }), []);
});

test('ties break on name so two sweeps of the same state agree', () => {
  const residents = [resident('z', BASE - 100), resident('a', BASE - 100), resident('m', BASE - 100)];
  const first = selectEvictions({ residents, limit: 1 }).map(item => item.name);
  const second = selectEvictions({ residents: [...residents].reverse(), limit: 1 }).map(item => item.name);
  assert.deepEqual(first, ['a', 'm']);
  assert.deepEqual(second, first);
});

test('a sweep retires through the reclaim port, never by killing the child itself', async () => {
  const calls = [];
  const pool = createResidentPool({
    residents: () => [resident('old', 10), resident('new', 20), resident('newest', 30)],
    reclaim: (name, reason) => { calls.push([name, reason]); return { ok: true, applied: 'now' }; },
    limit: 2,
  });
  const result = await pool.sweep();
  assert.deepEqual(calls, [['old', 'resident_pool_evict']]);
  assert.deepEqual(result, { ok: true, warm: 3, reclaimed: [{ name: 'old', applied: 'now' }] });
});

test('a reclaim placed at the next turn boundary still counts as done', async () => {
  const pool = createResidentPool({
    residents: () => [resident('old', 10), resident('new', 20), resident('newest', 30)],
    reclaim: () => ({ ok: true, applied: 'deferred-boundary' }),
    limit: 2,
  });
  const result = await pool.sweep();
  assert.deepEqual(result.reclaimed, [{ name: 'old', applied: 'deferred-boundary' }]);
});

test('a lane that cannot place the reclaim is reported, and the sweep carries on', async () => {
  const events = [];
  const attempted = [];
  const pool = createResidentPool({
    residents: () => [resident('a', 1), resident('b', 2), resident('c', 3), resident('d', 4)],
    reclaim: name => {
      attempted.push(name);
      if (name === 'a') return { ok: false, applied: 'kill-failed' };
      if (name === 'b') throw new Error('lane went away');
      return { ok: true, applied: 'unknown-session' };
    },
    limit: 1,
    onEvent: event => events.push(event),
  });
  const result = await pool.sweep();
  // The three excess children are attempted one by one; none of the three ways a
  // request can fail to land (refused, thrown, unknown session) aborts the rest,
  // and a sweep that placed nothing still resolves as a completed sweep.
  assert.deepEqual(attempted, ['a', 'b', 'c']);
  assert.deepEqual(result, { ok: true, warm: 4, reclaimed: [] });
  assert.deepEqual(events, [], 'nothing is announced as reclaimed unless it landed');
});

test('an unreachable backend cannot silence every later sweep', async () => {
  const pool = createResidentPool({
    residents: () => { throw new Error('router gone'); },
    reclaim: () => ({ ok: true, applied: 'now' }),
    limit: 1,
    logger: { warn: () => {} },
  });
  const result = await pool.sweep();
  assert.equal(result.ok, false);
  assert.deepEqual(result.reclaimed, []);
});

test('concurrent sweeps share one pass', async () => {
  let calls = 0;
  const pool = createResidentPool({
    residents: () => [resident('old', 1), resident('new', 2)],
    reclaim: () => { calls += 1; return { ok: true, applied: 'now' }; },
    limit: 1,
  });
  await Promise.all([pool.sweep(), pool.sweep()]);
  assert.equal(calls, 1);
});

test('the pool reports the cap it enforces and refuses to run without its ports', () => {
  const pool = createResidentPool({ residents: () => [resident('a', 1)], reclaim: () => {}, limit: 4 });
  assert.deepEqual(pool.policy(), { limit: 4, sweepMs: 300000, enabled: true });
  const status = pool.status();
  assert.equal(status.limit, 4);
  assert.equal(status.warm, 1);
  assert.ok(status.oldestIdleMs > 0, 'the pool reports how long its least recently used child has been idle');
  assert.equal(createResidentPool({ residents: () => [], reclaim: () => {} }).policy().limit, DEFAULT_LIMIT);
  assert.throws(() => createResidentPool({ reclaim: () => {} }), /residents port is required/);
  assert.throws(() => createResidentPool({ residents: () => [] }), /reclaim port is required/);
});

test('the host composition holds back a child that still has work to deliver', async () => {
  const reclaimed = [];
  const warm = [
    { name: 'bg-task', mode: 'legacy', busy: false, queued: 0, lastUsedAt: 10 },
    { name: 'running-slot', mode: 'app-server', busy: false, queued: 0, lastUsedAt: 20 },
    { name: 'free-a', mode: 'sdk', busy: false, queued: 0, lastUsedAt: 30 },
    { name: 'free-b', mode: 'legacy', busy: false, queued: 0, lastUsedAt: 40 },
  ];
  const pool = createResidentPoolComposition({
    chatStream: { residents: () => warm, recycle: (name, reason) => { reclaimed.push([name, reason]); return { ok: true, applied: 'now' }; } },
    backgroundTaskRuntime: { hasLiveBackgroundTasks: id => id === 'bg-task' },
    getWorkspaceAdmission: () => ({ hasActiveLease: () => false }),
    sessionWorkHost: { isRunActive: id => id === 'running-slot' },
    logger: { info: () => {}, warn: () => {} },
  });
  assert.equal(pool.policy().limit, DEFAULT_LIMIT);
  const tight = createResidentPool({
    residents: () => warm,
    reclaim: (name, reason) => { reclaimed.push([name, reason]); return { ok: true, applied: 'now' }; },
    blocked: id => (id === 'bg-task' ? 'background_task' : id === 'running-slot' ? 'running_task' : null),
    limit: 2,
  });
  await tight.sweep();
  assert.deepEqual(reclaimed, [['free-a', 'resident_pool_evict'], ['free-b', 'resident_pool_evict']]);
});

test('the router reports every warm child a lane still holds, and forgets the rest', async () => {
  const calls = [];
  const lane = (label) => {
    const live = new Map();
    return {
      ensure: name => { live.set(name, { alive: true, busy: false, queued: 0 }); },
      send: () => Promise.resolve(),
      close: name => { live.delete(name); },
      closeAndWait: name => { live.delete(name); return Promise.resolve({ closed: true }); },
      status: name => live.get(name) || null,
      recycle: (name, reason) => { calls.push([label, name, reason]); return { ok: true, applied: 'now' }; },
    };
  };
  const legacy = lane('legacy'); const sdk = lane('sdk');
  const router = createStreamRouter(legacy, sdk);

  router.ensure('plain', {});
  router.ensure('sdk-session', { sdkOptions: { pathToClaudeCodeExecutable: '/x' } });
  await router.send('sdk-session', 'hello');
  const warm = router.residents();
  assert.deepEqual(warm.map(entry => [entry.name, entry.mode]).sort(), [['plain', 'legacy'], ['sdk-session', 'sdk']]);
  for (const entry of warm) assert.ok(entry.lastUsedAt > 0, 'usage is stamped for the LRU order');
  assert.deepEqual(warm.find(entry => entry.name === 'plain').busy, false);

  // A child the lane no longer reports (reaped, closed by a lifecycle caller)
  // drops out here instead of being tracked, and the router forgets it.
  legacy.close('plain');
  assert.deepEqual(router.residents().map(entry => entry.name), ['sdk-session']);

  // And the pool's request reaches the lane that owns the child, with the reason.
  await createResidentPool({ residents: () => router.residents(), reclaim: (name, reason) => router.recycle(name, reason), limit: 0 }).sweep();
  assert.deepEqual(calls, [], 'a disabled pool asks for nothing');
  await createResidentPool({
    residents: () => [...router.residents(), { name: 'ghost', mode: 'legacy', busy: false, queued: 0, lastUsedAt: 0 }],
    reclaim: (name, reason) => router.recycle(name, reason), limit: 1,
  }).sweep();
  assert.deepEqual(calls, [['legacy', 'ghost', 'resident_pool_evict']]);

  await router.closeAndWait('sdk-session');
  assert.deepEqual(router.residents(), []);
});

test('回收依照后台任务、工作区、运行槽顺序检查，并在租约异常时保留进程', async () => {
  const frozen = require('./helpers/legacy-resident-composition').createResidentPoolComposition;
  async function trace(create, fallback) {
    const calls = [], names = ['bg', 'lease', 'unknown', 'run', 'free'];
    const bg = function (id) { calls.push(['bg', id, this === undefined]); return id === 'bg'; };
    const pool = create({
      chatStream: { residents: () => names.map((name, i) => ({ name, lastUsedAt: i })),
        recycle(name, reason) { calls.push(['recycle', name, reason]); return { applied: 'now' }; } },
      backgroundTaskRuntime: { hasProcessBackgroundTasks: fallback ? null : bg, hasLiveBackgroundTasks: fallback ? bg : () => { throw Error('顺序'); } },
      getWorkspaceAdmission: () => ({ hasActiveLease(id) { calls.push(['lease', id]); if (id === 'unknown') throw Error('租约'); return id === 'lease'; } }),
      sessionWorkHost: { isRunActive(id) { calls.push(['run', id]); return id === 'run'; } },
      logger: { info(key, event) { calls.push([key, event]); }, warn(key) { calls.push(key); } },
    });
    const result = await pool.sweep();
    assert.deepEqual(calls.filter(([op]) => op === 'recycle'), [['recycle', 'free', 'resident_pool_evict']]);
    return { calls, result };
  }
  const previous = process.env.MULTICC_RESIDENT_LIMIT;
  try {
    process.env.MULTICC_RESIDENT_LIMIT = '1';
    for (const fallback of [false, true]) assert.deepEqual(await trace(createResidentPoolComposition, fallback), await trace(frozen, fallback));
  } finally {
    if (previous === undefined) delete process.env.MULTICC_RESIDENT_LIMIT;
    else process.env.MULTICC_RESIDENT_LIMIT = previous;
  }
});

test('Rust pool matches the independent frozen policy, receipts and Promise lifecycle', async () => {
  const frozen = require('./helpers/legacy-resident-pool');
  const native = require('../src/native/binding').residentPool;
  const names = ['é', 'Z', 'a', '中', 'b', 'x', 'y', 'z'];
  for (const limit of [undefined, NaN, -1, 0, 1, 2.7, 8, Infinity]) {
    const input = { residents: [null, ...names.map((name, i) => resident(name, i < 4 ? 10 : i, { busy: i === 6, queued: i === 7 ? 1 : 0 }))], limit,
      blocked: name => name === 'b' };
    assert.deepEqual(native.selectEvictions(input), frozen.selectEvictions(input));
  }
  async function trace(api, mode) {
    const calls = [];
    const pool = api.createResidentPool({ limit: '1.9', sweepMs: '',
      residents() { calls.push('list'); if (mode === 'list') throw Error('list failed'); return names.map((name, i) => resident(name, i + 1)); },
      blocked(name) { calls.push(['blocked', name]); if (mode === 'blocked') throw Error('blocked failed'); return false; },
      reclaim(name) {
        calls.push(['reclaim', name]);
        if (name === 'é') throw Error('reclaim failed');
        return { applied: ({ Z: 'kill-failed', a: 'unknown-session', 中: 'deferred-boundary', b: 'deferred-background', x: 'not-running' })[name] };
      },
      onEvent(event) { assert.equal(Object.isFrozen(event), true); calls.push(['event', event]); throw Error('observer failed'); },
      logger: { warn(...args) { calls.push(['warn', ...args]); } },
    });
    assert.equal(Object.isFrozen(pool), true);
    assert.equal(Object.isFrozen(pool.policy()), true);
    const first = pool.sweep();
    assert.strictEqual(first, pool.sweep());
    assert.deepEqual(calls, [], 'sweep runs on the next microtask');
    const result = await first;
    const next = pool.sweep();
    assert.notStrictEqual(next, first);
    await next;
    return { calls, result, policy: pool.policy() };
  }
  for (const mode of ['normal', 'list', 'blocked']) assert.deepEqual(await trace(native, mode), await trace(frozen, mode));
  for (const limit of [null, '', 'invalid', -3, Infinity, false, '2.9']) {
    const options = { residents: () => [], reclaim() {}, limit };
    assert.deepEqual(native.createResidentPool(options).policy(), frozen.createResidentPool(options).policy());
  }
  for (const value of [[], [null], [{ lastUsedAt: 0 }]]) {
    const options = { residents: () => value, reclaim() {} };
    const actual = native.createResidentPool(options).status();
    assert.equal(Object.isFrozen(actual), true);
    assert.deepEqual(actual, frozen.createResidentPool(options).status());
  }
});

test('resident pool production entry is retired and Rust owns the binding', () => {
  const fs = require('node:fs');
  const path = require('node:path');
  const root = path.join(__dirname, '..');
  assert.equal(fs.existsSync(path.join(root, 'src/chat/resident-pool.js')), false);
  const binding = fs.readFileSync(path.join(root, 'src/native/binding.js'), 'utf8');
  const owner = fs.readFileSync(path.join(root, 'native/addon/src/resident_pool_runtime.rs'), 'utf8');
  const server = fs.readFileSync(path.join(root, 'server.js'), 'utf8');
  assert.match(binding, /exposeHostApi\('residentPool',.*residentPoolApi/);
  assert.match(owner, /pub fn resident_pool_api/);
  assert.match(server, /(require\('\.\/src\/native\/binding'\)|nativeBinding)\.residentPool\.createResidentPoolComposition/);
  assert.doesNotMatch(binding + server, /require\([^\n]*legacy-resident/);
});

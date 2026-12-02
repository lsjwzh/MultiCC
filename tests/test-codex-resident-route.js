'use strict';
// The resident lane's route holder.
//
// A warm codex child bakes its upstream route into CODEX_HOME/config.toml, which
// the per-turn design creates as a private attempt home and deletes when the
// child closes. This module is what makes the resident variant possible: one home
// per (logical session, capability), never outliving the capability written into
// it. These tests pin the four properties the lane's routing fingerprint (and so
// its respawn behaviour) depends on: the home is stable while the capability is,
// it moves when the capability does, it is released when nobody holds it, and a
// required-but-unavailable route fails loudly instead of silently going native.

const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const test = require('node:test');
const {
  createCodexResidentRoutes,
  releaseResidentRoute,
} = require('../src/native/binding').codexResidentRoute;

const ROOTS = [];
const SOURCE_HOME = '/tmp/multicc-test-provider-home';

test.after(() => {
  for (const root of ROOTS) {
    try { fs.rmSync(root, { recursive: true, force: true }); } catch (_) {}
  }
});

// Stands in for src/providers/core: an overlay home the way createCodexAttemptHome
// makes one (a real directory, so the module's liveness check sees what a real
// home looks like) plus the claude route for the other protocol family.
function createPort(options = {}) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-resident-route-'));
  ROOTS.push(root);
  const calls = { codex: [], claude: [], released: [] };
  const leases = new WeakMap();
  let minted = 0;
  const port = {
    calls,
    fail: options.fail === true,
    applyClaudeProxyEnv(env, applyOptions) {
      calls.claude.push(applyOptions);
      env.ANTHROPIC_BASE_URL = `http://127.0.0.1:1/claude-proxy/${applyOptions.sessionId}/main`;
      env.ANTHROPIC_AUTH_TOKEN = applyOptions.sessionId;
    },
    applyCodexProxyConfig(env, applyOptions) {
      if (port.fail) return false;
      calls.codex.push(applyOptions);
      const home = path.join(root, `attempt-${++minted}`);
      fs.mkdirSync(home, { recursive: true });
      leases.set(env, home);
      env.CODEX_HOME = home;
      return true;
    },
    releaseCodexProxyConfig(env) {
      const home = leases.get(env);
      if (!home) return false;
      leases.delete(env);
      calls.released.push(home);
      fs.rmSync(home, { recursive: true, force: true });
      env.CODEX_HOME = SOURCE_HOME;
      return true;
    },
  };
  return port;
}

function childEnv() {
  return { CODEX_HOME: SOURCE_HOME, TERM: 'dumb' };
}

function codexTurn(overrides = {}) {
  return {
    cli: 'codex-exp', providerId: 'provider-a', sessionId: 'pr1.session.token',
    logicalSessionId: 'session-1', port: 3000, ...overrides,
  };
}

test('a resident codex turn holds one home across turns and routes on it', () => {
  const providers = createPort();
  const routes = createCodexResidentRoutes({ providers });

  const first = childEnv();
  assert.equal(routes.prepare(first, codexTurn()), true);
  assert.notEqual(first.CODEX_HOME, SOURCE_HOME, 'the child gets the private overlay, not the provider home');
  assert.equal(providers.calls.codex.length, 1);
  assert.equal(providers.calls.codex[0].sessionId, 'pr1.session.token',
    'the route capability is what gets written into the home');

  const second = childEnv();
  assert.equal(routes.prepare(second, codexTurn({ nativeSessionId: 'thread-1' })), true);
  assert.equal(second.CODEX_HOME, first.CODEX_HOME,
    'a warm child keeps the home its route was written into');
  assert.equal(providers.calls.codex.length, 1, 'the home is materialized once, not once per turn');
  assert.deepEqual(routes.stats(), { live: 1, retired: 0 });
});

test('a moved capability retires the old home so the child cannot keep a dead route', () => {
  const providers = createPort();
  const routes = createCodexResidentRoutes({ providers });

  const warm = childEnv();
  routes.prepare(warm, codexTurn());
  const processClosed = routes.retain(warm.CODEX_HOME);
  const moved = childEnv();
  routes.prepare(moved, codexTurn({ sessionId: 'pr1.session.rotated' }));

  assert.notEqual(moved.CODEX_HOME, warm.CODEX_HOME,
    'the capability is what config.toml points at, so a new one needs a new home');
  assert.deepEqual(providers.calls.released, [], 'the previous child is still alive until its turn boundary');
  assert.deepEqual(routes.stats(), { live: 1, retired: 1 });

  processClosed();
  processClosed(); // process error + close cannot double-release
  assert.deepEqual(providers.calls.released, [warm.CODEX_HOME],
    'the replaced home is released once the respawned child has had its boundary');
  assert.deepEqual(routes.stats(), { live: 1, retired: 0 });
});

test('employee skill policy changes retire a resident home until its reader closes', () => {
  const providers = createPort();
  const routes = createCodexResidentRoutes({ providers });
  const first = childEnv();
  routes.prepare(first, codexTurn({ employeeSkillPolicy: { key: 'emp_a:1', allowedSkills: ['one'] } }));
  const close = routes.retain(first.CODEX_HOME);
  const same = childEnv();
  routes.prepare(same, codexTurn({ employeeSkillPolicy: { key: 'emp_a:1', allowedSkills: ['one'] } }));
  assert.equal(same.CODEX_HOME, first.CODEX_HOME);
  const changed = childEnv();
  routes.prepare(changed, codexTurn({ employeeSkillPolicy: { key: 'emp_a:2', allowedSkills: [] } }));
  assert.notEqual(changed.CODEX_HOME, first.CODEX_HOME);
  assert.deepEqual(providers.calls.codex[1].employeeSkillPolicy.allowedSkills, []);
  assert.deepEqual(providers.calls.released, []);
  close();
  assert.deepEqual(providers.calls.released, [first.CODEX_HOME]);
});

test('Codex streaming turn resolves its assigned employee policy before route preparation', () => {
  const native = require('../src/native/binding').getNative();
  const policy = { employeeId: 'emp_a', key: 'emp_a:1', allowedSkills: ['one'] };
  const seen = [];
  const stop = new Error('stop after route preparation');
  const ports = {
    getWorkspaceAdmission: () => null,
    getPort: () => 3000,
    getClaudeOfficialViaProxy: () => false,
    providerRouterRuntime: { buildChildEnv: (_, __, env) => ({ env }) },
    providers: {
      prepareResidentChildEnv(_env, options) {
        seen.push(options.employeeSkillPolicy.employeeId);
        assert.deepEqual(options.employeeSkillPolicy, policy);
        throw stop;
      },
    },
  };
  const prepared = { invocation: {}, attempt: {}, routeOverrides: {}, binding: { providerId: 'p' }, proxySessionId: 'pr1.fixture', invocationEnvelope: {} };
  const input = {
    sessionName: 'session', cs: {}, persisted: { cli: 'codex-exp', assigneeEmployeeId: 'emp_a' },
    prepared, provider: {}, turn: { employeeSkillPolicy: policy },
  };
  assert.throws(() => native.chatRunStreaming(ports, input), error => error === stop);
  assert.throws(() => native.chatRunStreaming(ports, input), error => error === stop);
  assert.deepEqual(seen, ['emp_a', 'emp_a'], '同一轮重试继续使用已准备的策略');
  input.persisted.assigneeEmployeeId = 'emp_b';
  assert.throws(() => native.chatRunStreaming(ports, input), /employee skill policy is stale or unavailable/);
  assert.deepEqual(seen, ['emp_a', 'emp_a'], '换绑后不得使用旧策略创建路线');
});

test('a policy fetched asynchronously is discarded if the assignment changed meanwhile', () => {
  const native = require('../src/native/binding').getNative();
  const execution = native.chatTurnExecution({});
  const policy = { employeeId: 'emp_a', key: 'emp_a:1', allowedSkills: ['one'] };
  for (const changed of [null, 'emp_b']) {
    const context = { awaitingEmployeePolicy: true, policyEmployeeId: 'emp_a', policyCli: 'codex',
      persisted: { cli: 'codex', assigneeEmployeeId: changed }, turn: {} };
    assert.throws(() => execution.next(context, policy), /employee assignment changed/);
    assert.equal(context.turn.employeeSkillPolicy, undefined);
  }
});

test('employee policy preparation failure tells the user no CLI was started', () => {
  const native = require('../src/native/binding').getNative();
  const notices = [];
  const execution = native.chatTurnExecution({ chatBroadcast: (session, event) => notices.push([session, event]) });
  const context = { preparation: { session: 's', failure: 'employee-skill-policy-unavailable', messageDurable: true }, cs: {} };
  assert.equal(execution.failed(context, new Error('missing employee')), false);
  assert.equal(notices[0][0], 's');
  assert.match(notices[0][1].error, /员工技能设置读取失败或员工已变更，本轮未启动/);
});

test('a home that vanished under the lane is rematerialized instead of reused', () => {
  const providers = createPort();
  const routes = createCodexResidentRoutes({ providers, setTimer: () => ({ unref() {} }) });
  const first = childEnv();
  routes.prepare(first, codexTurn());

  // Someone else swept the directory (another host incarnation, a manual clean).
  // Handing the same path to the next spawn would start codex against a home that
  // no longer holds its route.
  fs.rmSync(first.CODEX_HOME, { recursive: true, force: true });
  const next = childEnv();
  routes.prepare(next, codexTurn());

  assert.notEqual(next.CODEX_HOME, first.CODEX_HOME);
  assert.equal(fs.existsSync(next.CODEX_HOME), true);
  assert.equal(providers.calls.codex.length, 2);
});

test('a resident claude turn routes through the proxy and holds no codex home', () => {
  const providers = createPort();
  const routes = createCodexResidentRoutes({ providers });

  const claude = { ANTHROPIC_BASE_URL: '', TERM: 'dumb' };
  assert.equal(routes.prepare(claude, {
    cli: 'claude', providerId: 'zhipu', sessionId: 'pr1.session.token',
    subagent: { providerId: 'kimi' }, port: 3000, officialOAuth: false,
  }), true);

  assert.equal(providers.calls.claude.length, 1);
  assert.equal(providers.calls.claude[0].sessionId, 'pr1.session.token');
  assert.match(claude.ANTHROPIC_BASE_URL, /pr1\.session\.token/);
  assert.deepEqual(providers.calls.codex, [], 'claude never materializes a Codex home');
  assert.deepEqual(routes.stats(), { live: 0, retired: 0 });
});

test('a resident zcode turn keeps its own route: no proxy env, no codex home', () => {
  const providers = createPort();
  const routes = createCodexResidentRoutes({ providers });
  const zcode = { HOME: '/tmp/multicc-zcode-private-home', TERM: 'dumb' };
  assert.equal(routes.prepare(zcode, {
    cli: 'zcode', providerId: 'zhipu', sessionId: 'pr1.session.token', port: 3000, officialOAuth: false,
  }), false);
  assert.deepEqual(zcode, { HOME: '/tmp/multicc-zcode-private-home', TERM: 'dumb' });
  assert.deepEqual(providers.calls.claude, []);
  assert.deepEqual(providers.calls.codex, []);
});

test('a codex turn that must be routed fails loudly when the route cannot be materialized', () => {
  const providers = createPort({ fail: true });
  const routes = createCodexResidentRoutes({ providers });

  const env = childEnv();
  assert.throws(
    () => routes.prepare(env, codexTurn()),
    (error) => error.code === 'CODEX_PROXY_CONFIG_REQUIRED',
    'a managed provider must never silently fall back to its native home',
  );
  assert.equal(env.CODEX_HOME, SOURCE_HOME);

  // A subagent-only route is the easy one to miss: the session itself has no
  // provider, so the requirement comes from the sub-provider alone.
  assert.throws(
    () => routes.prepare(childEnv(), codexTurn({ providerId: '_default_', subagent: { providerId: 'kimi' } })),
    (error) => error.code === 'CODEX_PROXY_CONFIG_REQUIRED',
  );

  // An unmanaged session is allowed to stay on its own home.
  const native = childEnv();
  assert.equal(routes.prepare(native, codexTurn({ providerId: '_default_' })), false);
  assert.equal(native.CODEX_HOME, SOURCE_HOME);
  assert.deepEqual(routes.stats(), { live: 0, retired: 0 });
});

test('releasing a session drops its home and lets the next turn materialize a fresh one', () => {
  const providers = createPort();
  const routes = createCodexResidentRoutes({ providers });
  const first = childEnv();
  routes.prepare(first, codexTurn());
  const home = first.CODEX_HOME;

  assert.equal(routes.release('session-1'), true);
  assert.equal(routes.release('session-1'), false, 'release is idempotent');
  assert.deepEqual(providers.calls.released, [home]);
  assert.equal(fs.existsSync(home), false, 'the directory goes with the lease');

  const next = childEnv();
  routes.prepare(next, codexTurn());
  assert.notEqual(next.CODEX_HOME, home);
  assert.equal(providers.calls.codex.length, 2);
});

test('other sessions and elapsed time cannot reclaim a running child home', t => {
  const providers = createPort();
  const routes = createCodexResidentRoutes({ providers });
  const first = childEnv();
  routes.prepare(first, codexTurn());
  const processClosed = routes.retain(first.CODEX_HOME);
  const later = Date.now() + 24 * 60 * 60_000;
  t.mock.method(Date, 'now', () => later);
  routes.prepare(childEnv(), codexTurn({ logicalSessionId: 'other' }));
  assert.equal(fs.existsSync(first.CODEX_HOME), true);
  routes.release('session-1');
  assert.equal(fs.existsSync(first.CODEX_HOME), true, 'close request is not proof of child exit');
  processClosed();
  assert.equal(fs.existsSync(first.CODEX_HOME), false);
  assert.deepEqual(routes.stats(), { live: 1, retired: 0 });
});

test('a teardown path that never ran a resident codex turn is inert', () => {
  // The app-server lane releases by session name whenever it closes a child, for
  // every session of every CLI, so releasing must not build the provider port —
  // nor load src/providers/core — just because a claude session's child was
  // closed. Nothing above this test touched the shared singleton, which is
  // exactly the state a process that only ever served claude sessions is in.
  assert.equal(releaseResidentRoute('session-1'), false);
  let lookups = 0;
  const isolated = require('../src/native/binding').getNative().residentProviderRoutesApi({
    exists: fs.existsSync,
    providers() { lookups++; throw new Error('unexpected provider lookup'); },
  });
  assert.equal(isolated.releaseResidentRoute('session-1'), false);
  isolated.retainResidentRoute('/unused')();
  assert.equal(lookups, 0);
  assert.throws(() => isolated.prepareResidentChildEnv({}, {}), /unexpected provider lookup/);
  assert.equal(lookups, 1);
});

'use strict';

const assert = require('node:assert/strict');
const { EventEmitter } = require('node:events');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const test = require('node:test');

const {
  SUPPORTED_CHAT_CLIS,
  ensureCliStates,
  rememberActiveCliState,
  activateCliState,
  stateSummary,
  buildHandoffCheckpoint,
} = require('../src/native/binding').cliSwitchState;
const { cliHandoffSummary, createCliSwitchRuntime } = require('../src/native/binding').cliSwitch;
const { synchronizeCodexProfileRoute } = require('../src/native/binding');
const { getNative } = require('../src/native/binding');
const { recordsOf } = require('./helpers/session-records');

// Keep the old executor independent: only the already-native switch operations
// are shared. The frozen host and tools never load the replacement host API.
function frozenSwitchRuntime(options) {
  const binding = require('../src/native/binding');
  return getNative().cliSwitchPortsApi({
    native: getNative(), capability: binding.cliCapability,
    installSpecs: binding.cliTools.OFFICIAL_INSTALL_SPECS,
    mountHost: require('./helpers/frozen-batch35-platform/load').loadFile(require.resolve('./helpers/frozen-batch34/cli-switch-host')).createSwitchHost,
    handoffId: () => 'handoff_fixed',
    appendNotice(options, id, message) { options.appendMessage(id, message); },
  }).createCliSwitchRuntime(options);
}

function createResponse() {
  return {
    statusCode: 200,
    body: undefined,
    status(code) { this.statusCode = code; return this; },
    json(body) { this.body = body; return this; },
  };
}

function createHarness(overrides = {}) {
  const session = overrides.session || {
    id: 's1', dirId: 'd1', kind: 'chat', cli: 'claude', label: 'Demo',
    branch: 'multicc/s1', cliSessionId: 'claude-native', model: 'claude-model',
    effort: 'high', provider: 'claude-provider', subagent: null, agent: 'reviewer',
  };
  ensureCliStates(session, 100);
  const records = overrides.records || new Map([['s1', session]]);
  const chat = overrides.chat === false ? null : {
    cli: 'claude', chatTurnCount: 4, isStreaming: false, claudeProc: null,
    lineBuf: 'partial', currentAssistantText: 'partial', currentToolCalls: [{ id: 1 }],
    currentCost: 1, _adapterError: 'old',
    _activeRunner: null, _activeTurn: { id: 'turn' },
    _continuationLineage: { id: 'lineage' }, _resultSaved: true, _sawApiError: true,
  };
  const chatSessions = new Map(chat ? [['s1', chat]] : []);
  const effects = [];
  const streamState = overrides.streamState || null;
  const stream = {
    status: id => { effects.push(`stream-status:${id}`); return streamState; },
    close: id => effects.push(`stream-close:${id}`),
    settle: async id => {
      effects.push(`stream-settle:${id}`);
      if (overrides.settleError) throw overrides.settleError;
    },
  };
  const runtime = (overrides.createRuntime || createCliSwitchRuntime)({
    records,
    chatSessions,
    sessionPersistence: overrides.sessionPersistence || {
      mutate(source, fn) { effects.push(`mutate:${source}`); return fn(records); },
    },
    supportedClis: SUPPORTED_CHAT_CLIS,
    getProviderDefaults: overrides.getProviderDefaults || (() => ({ codex: 'codex-default', claude: 'claude-default' })),
    validProviderId: overrides.validProviderId,
    getProviders: overrides.getProviders,
    codexDefaultReasoningLevel: () => 'xhigh',
    getHistory: overrides.getHistory || (id => [{ role: 'user', content: `history:${id}`, ts: 90 }]),
    prepareCliSwitchRoute: overrides.prepareCliSwitchRoute || (async input => {
      if (input.nativeSessionId) effects.push(`prepare:${input.nativeSessionId}`);
      return { probeHandled: true, nativeSessionExists: input.fresh ? null
        : (overrides.nativeSessionExists || (() => null))(input.cli, { cliSessionId: input.nativeSessionId }),
        synchronized: false };
    }),
    buildHandoffCheckpoint,
    activateCliState,
    // Fake native ids in these fixtures must never be judged against the real
    // ~/.codex / ~/.claude of whoever runs the suite.
    nativeSessionExists: overrides.nativeSessionExists || (() => null),
    rememberActiveCliState,
    ensureCliStates,
    cliStateSummary: stateSummary,
    gitWorktreeSnapshot: overrides.gitWorktreeSnapshot || (async () => ({
      branch: 'multicc/s1', head: 'abc123', changes: ['M file.js'],
    })),
    cwdForSession: () => '/tmp/worktree',
    getChatStream: () => stream,
    hasLiveBackgroundTasks: () => overrides.backgroundActive === true,
    cancelClassify: () => effects.push('cancel-classify'),
    // The CLI reset clears the session's native replay buffer through the hub.
    clearReplay: overrides.clearReplay || (id => effects.push(`clear-replay:${id}`)),
    planAutoCliSwitch: overrides.planAutoCliSwitch,
    pendingAutoCliSwitch: overrides.pendingAutoCliSwitch,
    clearAutoProviderSession: overrides.clearAutoProviderSession,
    assignKillReason: (_runner, reason) => effects.push(`kill-reason:${reason}`),
    finishProviderAttempt: (attempt, facts) => {
      effects.push(`attempt-finish:${attempt.routeAttemptId}:${facts.reasonCode}`);
      return { ok: true };
    },
    appendMessage: (_id, message) => effects.push(`message:${message.cliSwitch.handoffId}`),
    appendEvent: (_dirId, type) => effects.push(`event:${type}`),
    chatBroadcast: overrides.chatBroadcast || ((_id, event) => effects.push(`chat:${event.type}`)),
    workspaceBroadcast: (_dirId, event) => effects.push(`workspace:${event.type}`),
    saveBestEffort: source => effects.push(`save:${source}`),
    cliAvailabilitySummary: overrides.cliAvailabilitySummary || (() => overrides.availability || {
      claude: { available: true }, codex: { available: true },
      opencode: { available: true }, zcode: { available: true }, qoder: { available: true },
    }),
    refreshCliEnvironment: overrides.refreshCliEnvironment || (async () => {}),
    sessionProviderName: value => value.provider ? `name:${value.provider}` : null,
    sessionProviderBaseUrl: value => value.provider ? `https://${value.provider}.example.com` : null,
    effectiveSessionModel: value => value.model || 'effective-default',
    effectiveSessionEffort: value => value.effort || 'effective-default',
    serializeSubagent: value => value,
    clock: overrides.clock || (() => 1000),
    handoffIdFactory: () => 'handoff_fixed',
    installSpecs: overrides.installSpecs,
    spawnProcess: overrides.spawnProcess,
    getChildProxyEnv: overrides.getChildProxyEnv || (async env => env),
    cliCommands: overrides.cliCommands,
    // 默认桩: 不读本机真实安装布局(这台机器上的 codex 可能就是 brew 装的)。
    homebrewOwnerOf: overrides.homebrewOwnerOf || (() => null),
    execFileVersion: overrides.execFileVersion,
    // 默认桩: 不打真实 npm registry。想断言「有新版」的用例自己注入一个。
    fetchLatestVersion: overrides.fetchLatestVersion || (async () => null),
    fetchLatestVersionWithSource: overrides.fetchLatestVersionWithSource,
    // 默认桩: 不去 spawn 内置引擎那个两百多 MB 的原生二进制。基线未知时 claude
    // 退回 npm 口径 —— 想断言「跟内置版本比」的用例自己注入。
    bundledClaudeCodeVersion: overrides.bundledClaudeCodeVersion || (async () => null),
    registryBase: overrides.registryBase,
    env: overrides.env,
    envFile: overrides.envFile,
    // The host port only answers the loopback front door; the fixture request
    // has no socket, so the harness injects the same verdict.
    isLocalRequest: overrides.isLocalRequest || (() => true),
  });
  const app = {
    routes: {},
    post(route, handler) { this.routes[`POST ${route}`] = handler; },
    get(route, handler) { this.routes[`GET ${route}`] = handler; },
  };
  runtime.mountRoutes(app, handler => handler);
  // The Rust front door now owns `POST /api/sessions/:id/switch-cli`. These
  // tests drive the same path the front door does: host `facts`, then the
  // addon's `manualGate`, then one side-effect host op (`noop` or `switch`).
  // `callHost` invokes the host route synchronously, so the switch still runs
  // to its first await (the Git snapshot) before `invoke` returns — the
  // "turn begins during the snapshot" test depends on that ordering.
  function callHost(payload) {
    const box = { statusCode: undefined, body: undefined };
    let settle;
    const promise = new Promise(resolve => { settle = resolve; });
    const res = {
      status(code) { box.statusCode = code; return this; },
      json(body) { box.body = body; settle(box); return this; },
    };
    app.routes['POST /api/__host/cli-switch']({ params: {}, body: payload }, res);
    return { box, promise };
  }
  function reply(statusCode, body) { return { statusCode, body }; }
  // The retired route let the raw error reach safeErrorHandler; the front door
  // now receives it as `{ ok:false, status, code, safeMessage, detail }`. Keep
  // throwing an error with the same message/code so the assertions below still
  // describe the real failure.
  function hostThrown(failure, fallback) {
    const answer = failure && typeof failure === 'object' ? failure : {};
    const error = new Error(answer.detail || fallback);
    if (answer.code) error.code = answer.code;
    if (Number.isInteger(answer.status)) error.status = answer.status;
    return error;
  }
  function invoke({ id = 's1', body = {} } = {}) {
    const facts = callHost({ op: 'facts', sessionId: id }).box;
    if (!facts.body) return Promise.reject(new Error('host facts did not answer'));
    if (facts.body.internalSlot) return Promise.resolve(reply(404, { error: 'session not found' }));
    const gate = JSON.parse(getNative().cliSwitchRuntimeRequest('manualGate', JSON.stringify({
      exists: facts.body.exists, session: facts.body.session, body, supported: facts.body.supported,
    })));
    if (gate.action === 'respond') return Promise.resolve(reply(gate.status, gate.body));
    if (gate.action === 'noop') {
      const noop = callHost({ op: 'noop', sessionId: id }).box;
      if (!noop.body || noop.body.ok !== true) {
        return Promise.reject(hostThrown(noop.body, 'switch-cli noop failed'));
      }
      return Promise.resolve(reply(200, noop.body.body));
    }
    const { box, promise } = callHost({
      op: 'switch', sessionId: id, targetCli: gate.targetCli, fresh: gate.fresh,
    });
    return promise.then(() => {
      if (!box.body || box.body.ok !== true) throw hostThrown(box.body, 'switch-cli failed');
      return reply(box.body.status, box.body.body);
    });
  }
  async function invokeSpecs() {
    const res = createResponse();
    await app.routes['GET /api/cli/install-specs']({ params: {}, body: {} }, res);
    return res;
  }
  async function invokeInstall(cli) {
    const res = createResponse();
    await app.routes['POST /api/cli/:cli/install']({ params: { cli }, body: {} }, res);
    return res;
  }
  async function invokeStatus(jobId) {
    const res = createResponse();
    await app.routes['GET /api/cli/install-status/:jobId']({ params: { jobId }, body: {} }, res);
    return res;
  }
  async function invokeVersions(force) {
    const res = createResponse();
    const query = force ? { refresh: '1' } : {};
    await app.routes['GET /api/cli/versions']({ params: {}, query, body: {} }, res);
    return res;
  }
  async function invokeUpgrade(cli) {
    const res = createResponse();
    await app.routes['POST /api/cli/:cli/upgrade']({ params: { cli }, body: {} }, res);
    return res;
  }
  async function invokeUnpin(cli) {
    const res = createResponse();
    await app.routes['POST /api/cli/:cli/unpin']({ params: { cli }, body: {} }, res);
    return res;
  }
  return { runtime, session, records, chat, effects, app, invoke, invokeUnpin, invokeSpecs, invokeInstall, invokeStatus, invokeVersions, invokeUpgrade };
}

test('dependency boundary fails closed before registering a route', () => {
  assert.throws(() => createCliSwitchRuntime({}), /records map/);
  const records = new Map();
  assert.throws(() => createCliSwitchRuntime({ records }), /sessionPersistence/);
  assert.deepEqual(cliHandoffSummary(null), null);
});

test('handoff summary exposes bounded status without checkpoint transcript', () => {
  const summary = cliHandoffSummary({ pendingCliHandoff: {
    id: 'h1', fromCli: 'claude', toCli: 'codex', status: 'pending',
    reason: '', createdAt: 'now', reusedTarget: 1, checkpoint: { transcript: ['secret'] },
  } });
  assert.deepEqual(summary, {
    id: 'h1', fromCli: 'claude', toCli: 'codex', status: 'pending',
    reason: null, createdAt: 'now', reusedTarget: true,
  });
  assert.equal(JSON.stringify(summary).includes('transcript'), false);
});

test('Gemini session switches to agy with a history handoff and no native-id reuse', async () => {
  const session = { id: 's1', dirId: 'd1', kind: 'chat', cli: 'gemini', cliSessionId: 'gemini-old', model: 'gemini-old-model' };
  const harness = createHarness({ session, chat: false, availability: { agy: { available: true } } });
  const result = await harness.invoke({ body: { cli: 'agy' } });
  assert.equal(result.statusCode, 200);
  assert.equal(session.cli, 'agy');
  assert.equal(session.cliSessionId, null);
  assert.equal(session.cliStates.gemini.cliSessionId, 'gemini-old');
  assert.equal(session.pendingCliHandoff.fromCli, 'gemini');
  assert.equal(session.pendingCliHandoff.toCli, 'agy');
  assert.match(JSON.stringify(session.pendingCliHandoff.checkpoint), /history:s1/);
});

test('defaults are CLI-specific and provider defaults are resolved lazily', () => {
  const { runtime } = createHarness();
  assert.deepEqual(runtime.cliSwitchDefaults('codex'), {
    provider: 'codex-default', model: null, effort: 'xhigh', subagent: null, agent: null,
  });
  assert.deepEqual(runtime.cliSwitchDefaults('opencode'), {
    provider: null, model: null, effort: null, subagent: null, agent: null,
  });
});

// Regression (2026-09-03 user report): switching to WorkBuddy (codebuddy) or
// DeepSeek Harness (dsh) failed with "cli must be one of: claude, codex,
// opencode, zcode, qoder, kimi" because the running server predated the
// whitelist extension. Pins the route-level behaviour: both canonical keys are
// accepted through SUPPORTED_CHAT_CLIS, and the marketing name "workbuddy" is
// NOT a valid wire key. gemini / grok are the same shape of vendor-auth CLI and
// are pinned here too, so a new CLI cannot be added to the roster alone.
test('switching to active vendor-auth CLIs succeeds, Gemini included', async () => {
  const { invoke, session } = createHarness({
    availability: {
      claude: { available: true },
      codebuddy: { available: true },
      dsh: { available: true },
      gemini: { available: true },
      grok: { available: true },
      commandcode: { available: true },
      pi: { available: true },
    },
  });
  const res1 = await invoke({ body: { cli: 'codebuddy' } });
  assert.equal(res1.statusCode, 200);
  assert.equal(res1.body.changed, true);
  assert.equal(res1.body.cli, 'codebuddy');
  assert.equal(res1.body.fromCli, 'claude');
  assert.equal(session.cli, 'codebuddy');
  const res2 = await invoke({ body: { cli: 'dsh' } });
  assert.equal(res2.statusCode, 200);
  assert.equal(res2.body.changed, true);
  assert.equal(res2.body.cli, 'dsh');
  assert.equal(session.cli, 'dsh');
  const resGemini = await invoke({ body: { cli: 'gemini' } });
  assert.equal(resGemini.statusCode, 200);
  assert.equal(resGemini.body.cli, 'gemini');
  assert.equal(session.cli, 'gemini');
  const resGrok = await invoke({ body: { cli: 'grok' } });
  assert.equal(resGrok.statusCode, 200);
  assert.equal(resGrok.body.cli, 'grok');
  assert.equal(session.cli, 'grok');
  const resCommandCode = await invoke({ body: { cli: 'commandcode' } });
  assert.equal(resCommandCode.statusCode, 200);
  assert.equal(session.cli, 'commandcode');
  const resPi = await invoke({ body: { cli: 'pi' } });
  assert.equal(resPi.statusCode, 200);
  assert.equal(resPi.body.cli, 'pi');
  assert.equal(session.cli, 'pi');
  const res3 = await invoke({ body: { cli: 'workbuddy' } });
  assert.equal(res3.statusCode, 400);
  assert.equal(res3.body.error, `cli must be one of: ${SUPPORTED_CHAT_CLIS.join(', ')}`);
});

test('Git snapshot is bounded and failure falls back to the persisted branch', async () => {
  let harness = createHarness();
  assert.deepEqual(await harness.runtime.cliSwitchGitSnapshot(harness.session), {
    branch: 'multicc/s1', head: 'abc123', changes: ['M file.js'],
  });
  for (const readSnapshot of [async () => { throw new Error('/secret/path'); }, async () => null]) {
    harness = createHarness({ gitWorktreeSnapshot: readSnapshot });
    assert.deepEqual(await harness.runtime.cliSwitchGitSnapshot(harness.session), {
      branch: 'multicc/s1', head: null, changes: [],
    });
  }
});

test('route validation preserves missing, system, terminal and unsupported responses', async () => {
  let harness = createHarness();
  let res = await harness.invoke({ id: 'missing', body: { cli: 'codex' } });
  assert.equal(res.statusCode, 404);
  assert.deepEqual(res.body, { error: 'session not found' });

  harness = createHarness({ session: { id: 's1', type: 'aux', kind: 'chat', cli: 'claude' } });
  res = await harness.invoke({ body: { cli: 'codex' } });
  assert.equal(res.statusCode, 400);
  assert.match(res.body.error, /system session/);

  harness = createHarness({ session: { id: 's1', kind: 'terminal', cli: 'claude' } });
  res = await harness.invoke({ body: { cli: 'codex' } });
  assert.equal(res.statusCode, 400);
  assert.match(res.body.error, /only chat/);

  harness = createHarness();
  res = await harness.invoke({ body: { cli: 'unknown' } });
  assert.equal(res.statusCode, 400);
  assert.match(res.body.error, /claude, claude-exp, codex, codex-exp, opencode, zcode, qoder/);
});

test('same CLI is a no-op; unavailable targets reject and busy targets defer', async () => {
  let harness = createHarness();
  let res = await harness.invoke({ body: { cli: 'claude' } });
  assert.equal(res.statusCode, 200);
  assert.equal(res.body.changed, false);
  assert.equal(harness.effects.includes('mutate:http.switch-cli-noop'), true);
  assert.equal(harness.effects.some(effect => effect === 'stream-close:s1'), false);

  harness = createHarness({ availability: {
    claude: { available: true }, codex: { available: false },
  } });
  res = await harness.invoke({ body: { cli: 'codex' } });
  assert.equal(res.statusCode, 400);
  assert.match(res.body.error, /not installed/);

  harness = createHarness({ streamState: { busy: true, queued: 0 } });
  harness.chat._activeRunner = { providerAttempt: { routeAttemptId: 'attempt-1' } };
  harness.chat.claudeProc = {
    kill: signal => harness.effects.push(`process-kill:${signal}`),
  };
  res = await harness.invoke({ body: { cli: 'codex' } });
  assert.equal(res.statusCode, 200);
  assert.equal(res.body.deferred, true);
  assert.equal(harness.session.cli, 'claude');
  assert.equal(harness.session.pendingConfiguration.cli, 'codex');
  assert.ok(harness.chat.claudeProc);
  assert.equal(harness.effects.some(e => /kill|close|stream_end|attempt-finish/.test(e)), false);
});

test('background work saves a switch without closing its owner', async () => {
  const harness = createHarness({ backgroundActive: true });
  const res = await harness.invoke({ body: { cli: 'codex', force: true } });
  assert.equal(res.statusCode, 200);
  assert.equal(res.body.deferred, true);
  assert.equal(harness.session.cli, 'claude');
  assert.equal(await harness.runtime.applyPendingConfiguration('s1'), false);
  assert.equal(harness.effects.includes('stream-close:s1'), false);
  assert.equal(harness.effects.some(effect => effect.startsWith('message:')), false);
});

test('saved switch survives serialization, preserves retries and uses final history on the next turn', async () => {
  const history = [{ role: 'user', content: 'start', ts: 90 }];
  const harness = createHarness({ getHistory: () => history });
  harness.chat.isStreaming = true;
  await harness.invoke({ body: { cli: 'codex' } });
  const restored = JSON.parse(JSON.stringify(harness.session));
  assert.equal(restored.pendingConfiguration.cli, 'codex');
  harness.chat.isStreaming = false;
  assert.equal(await harness.runtime.applyPendingConfiguration('s1', { originContinue: true }), true);
  assert.equal(harness.session.cli, 'claude');
  history.push({ role: 'assistant', content: 'final old-CLI result', ts: 99 });
  assert.equal(await harness.runtime.applyPendingConfiguration('s1'), true);
  assert.equal(harness.session.cli, 'codex');
  assert.equal(harness.session.pendingConfiguration, undefined);
  assert.match(JSON.stringify(harness.session.pendingCliHandoff), /final old-CLI result/);
  const count = harness.effects.filter(e => e.startsWith('message:')).length;
  assert.equal(await harness.runtime.applyPendingConfiguration('s1'), true);
  assert.equal(harness.effects.filter(e => e.startsWith('message:')).length, count);
});

test('latest CLI choice replaces pending choice, including switching back to the running CLI', async () => {
  const h = createHarness(); h.chat.isStreaming = true;
  await h.invoke({ body: { cli: 'codex' } });
  await h.invoke({ body: { cli: 'opencode' } });
  assert.equal(h.session.pendingConfiguration.cli, 'opencode');
  await h.invoke({ body: { cli: 'claude' } });
  assert.equal(h.session.pendingConfiguration.cli, 'claude');
  h.chat.isStreaming = false;
  await h.runtime.applyPendingConfiguration('s1');
  assert.equal(h.session.cliSessionId, 'claude-native');
  assert.equal(h.effects.some(e => e.startsWith('message:')), false);
});

test('a turn beginning during the Git snapshot converts an idle switch to a deferred switch', async () => {
  let release;
  const h = createHarness({ gitWorktreeSnapshot: () => new Promise(resolve => { release = resolve; }) });
  const response = h.invoke({ body: { cli: 'codex' } });
  h.chat.isStreaming = true;
  release({ branch: 'b', head: 'h', changes: [] });
  assert.equal((await response).body.deferred, true);
  assert.equal(h.session.cli, 'claude');
  assert.equal(h.effects.includes('stream-close:s1'), false);
});

test('successful switch preserves side-effect order, checkpoint and target state', async () => {
  const { session, chat, effects, invoke } = createHarness();
  const res = await invoke({ body: { cli: 'codex' } });
  assert.equal(res.statusCode, 200);
  assert.equal(res.body.changed, true);
  assert.equal(res.body.cli, 'codex');
  assert.equal(res.body.fromCli, 'claude');
  assert.equal(res.body.handoffId, 'handoff_fixed');
  assert.equal(res.body.forced, false);
  assert.equal(session.pendingCliHandoff.checkpoint.git.head, 'abc123');
  assert.equal(session.pendingCliHandoff.checkpoint.transcript[0].text, 'history:s1');
  assert.equal(session.provider, 'codex-default');
  assert.equal(session.effort, 'xhigh');
  assert.equal(chat.cli, 'codex');
  assert.equal(chat.currentAssistantText, '');
  assert.equal(chat._activeRunner, null);
  assert.deepEqual(effects.filter(effect => /^(mutate|stream-close|message|event|chat|workspace)/.test(effect)), [
    'mutate:http.switch-cli',
    'stream-close:s1',
    'message:handoff_fixed',
    'event:session_cli_changed',
    'chat:cli_switched',
    'workspace:session_cli_changed',
  ]);
});

// Regression (2026-10-31 user report): a task created on codex-exp (no Codex
// sub-agent default, so its route was null) and later moved to claude-exp kept
// following the main line although the Claude family default (DeepSeek Flash ·
// opus) was set. A lane switch now applies the destination family default the
// way session creation does; a route the user picked is never replaced.
function subagentDefaultsHarness(session, subagentDefaults, extra = {}) {
  return createHarness({
    session,
    getProviderDefaults: () => ({ codex: 'codex-default', claude: 'claude-default', subagent: subagentDefaults }),
    validProviderId: (_cli, id) => (id === 'gone' ? { ok: false } : { ok: true, value: id || null }),
    getProviders: () => ({ codexProviderProxyable: () => true }),
    availability: { claude: { available: true }, 'claude-exp': { available: true }, codex: { available: true }, 'codex-exp': { available: true } },
    ...extra,
  });
}

function codexTask(subagent = null) {
  return {
    id: 's1', dirId: 'd1', kind: 'chat', cli: 'codex-exp', label: 'Codex task',
    branch: 'multicc/s1', cliSessionId: 'codex-native', model: null, effort: 'xhigh',
    provider: 'codex-provider', subagent, agent: null,
  };
}

test('手动切换落库失败时不关闭进程、不发布交接，也不清除自动预约', async () => {
  const { createSessionPersistence } = require('../src/native/binding');
  const session = { id: 's1', dirId: 'd1', cli: 'claude', kind: 'chat', cliSessionId: 'original' };
  const records = recordsOf([['s1', session]]);
  let fail = true, cleared = 0;
  // mutate 先调用变更函数，再由 store.save 抛错并回滚；覆盖提交前已执行
  // performCliSwitch、但还不能发出宿主副作用的真实事务边界。
  const persistence = createSessionPersistence({ records, store: {
    save() { if (fail) throw new Error('disk-full'); },
  } });
  const h = createHarness({ session, records, sessionPersistence: persistence,
    clearAutoProviderSession: () => { cleared++; } });
  try {
    await assert.rejects(h.invoke({ body: { cli: 'codex' } }), /could not be persisted/);
    assert.equal(records.get('s1').cli, 'claude');
    assert.equal(records.get('s1').pendingCliHandoff, undefined);
    assert.equal(h.chat.cli, 'claude');
    assert.equal(cleared, 0);
    assert.deepEqual(h.effects.filter(effect => /^(stream-close|message|event|chat|workspace):/.test(effect)), []);

    fail = false;
    const retried = await h.invoke({ body: { cli: 'codex' } });
    assert.equal(retried.statusCode, 200);
    assert.equal(records.get('s1').cli, 'codex');
    assert.equal(cleared, 1);
    assert.equal(h.effects.filter(effect => effect === 'message:handoff_fixed').length, 1);
  } finally {
    persistence.stop();
  }
});

test('a lane switch puts a never-set sub-agent route on the destination family default', async () => {
  const h = subagentDefaultsHarness(codexTask(), { claude: { providerId: 'p-ds', model: 'opus' }, codex: null });
  const res = await h.invoke({ body: { cli: 'claude-exp' } });
  assert.equal(res.statusCode, 200);
  assert.equal(h.session.cli, 'claude');
  assert.deepEqual(h.session.subagent, { providerId: 'p-ds', model: 'opus', inherited: true });
  assert.deepEqual(h.session.cliStates.claude.subagent, { providerId: 'p-ds', model: 'opus', inherited: true });
  assert.deepEqual(res.body.subagent, { providerId: 'p-ds', model: 'opus', inherited: true });
  // Back to Codex: that family has no default, so the inherited Claude route
  // must not leak into it, and the Codex lane keeps following the main line.
  await h.invoke({ body: { cli: 'codex-exp' } });
  assert.equal(h.session.subagent, null);
});

test('a lane switch announces an inherited sub-agent route change in the chat broadcast', async () => {
  // 广播事件体是前端「子 agent 线路变更」系统消息的唯一来源：这里钉住
  // subagentChange 的 from/to/family/name 四种形状，防回归成沉默切换。
  const broadcasts = [];
  const harnessWith = (session, defaults) => subagentDefaultsHarness(session, defaults, {
    chatBroadcast: (_id, event) => broadcasts.push(event),
    getProviders: () => ({
      codexProviderProxyable: () => true,
      getProvider: (_family, id) => ({ id, name: `name:${id}` }),
    }),
  });
  const switchedEvent = () => broadcasts.filter(event => event.type === 'cli_switched').pop();

  // 从无到有：原随主，切到 claude-exp 后应用 claude 家族默认
  broadcasts.length = 0;
  const applied = harnessWith(codexTask(), { claude: { providerId: 'p-ds', model: 'opus' }, codex: null });
  await applied.invoke({ body: { cli: 'claude-exp' } });
  assert.deepEqual(switchedEvent().subagentChange, {
    family: 'claude', from: null,
    to: { providerId: 'p-ds', model: 'opus', name: 'name:p-ds' },
  });

  // 继承路由被清：claude → codex，codex 家族没有默认
  broadcasts.length = 0;
  await applied.invoke({ body: { cli: 'codex-exp' } });
  assert.deepEqual(switchedEvent().subagentChange, {
    family: 'codex',
    from: { providerId: 'p-ds', model: 'opus', name: 'name:p-ds' },
    to: null,
  });

  // 换成目标家族默认：claude(p-ds) → codex(p-cx)
  broadcasts.length = 0;
  const replaced = harnessWith(
    { ...codexTask(), cli: 'claude', provider: 'claude-provider',
      subagent: { providerId: 'p-ds', model: 'opus', inherited: true } },
    { claude: { providerId: 'p-ds', model: 'opus' }, codex: { providerId: 'p-cx', model: 'deepseek-v4-flash' } });
  await replaced.invoke({ body: { cli: 'codex-exp' } });
  assert.deepEqual(switchedEvent().subagentChange, {
    family: 'codex',
    from: { providerId: 'p-ds', model: 'opus', name: 'name:p-ds' },
    to: { providerId: 'p-cx', model: 'deepseek-v4-flash', name: 'name:p-cx' },
  });

  // 自设路由跨家族切换：目标车道没有这份记忆，生效路由从 own 变回随主 ——
  // 计费的线路真的变了，同样要明说（keep 保留的是「切回该车道」时的记忆）。
  broadcasts.length = 0;
  const own = { providerId: 'p-own', model: 'sonnet' };
  const kept = harnessWith(
    { ...codexTask(), cli: 'claude', provider: 'claude-provider', subagent: own },
    { claude: { providerId: 'p-ds', model: 'opus' }, codex: null });
  await kept.invoke({ body: { cli: 'codex-exp' } });
  assert.deepEqual(switchedEvent().subagentChange, {
    family: 'codex',
    from: { providerId: 'p-own', model: 'sonnet', name: 'name:p-own' },
    to: null,
  });

  // 切换前后路由恰好相同（两家族默认同一条）：生效线路没变，不说话
  broadcasts.length = 0;
  const sameRoute = harnessWith(
    { ...codexTask(), cli: 'claude', provider: 'claude-provider',
      subagent: { providerId: 'p-ds', model: 'opus', inherited: true } },
    { claude: { providerId: 'p-ds', model: 'opus' }, codex: { providerId: 'p-ds', model: 'opus' } });
  await sameRoute.invoke({ body: { cli: 'codex-exp' } });
  assert.equal(Object.prototype.hasOwnProperty.call(switchedEvent(), 'subagentChange'), false);

  // 本来就都随主（null → null）：也不说话
  broadcasts.length = 0;
  const plain = harnessWith(codexTask(), { claude: null, codex: null });
  await plain.invoke({ body: { cli: 'claude-exp' } });
  assert.equal(Object.prototype.hasOwnProperty.call(switchedEvent(), 'subagentChange'), false);
});

test('a lane switch keeps a route the user picked and drops a stale or invalid default', async () => {
  const own = { providerId: 'p-own', model: 'sonnet' };
  const kept = subagentDefaultsHarness({ ...codexTask(), cli: 'claude', subagent: own, provider: 'claude-provider' },
    { claude: { providerId: 'p-ds', model: 'opus' } });
  kept.session.cliStates['claude-exp'] = { cliSessionId: null, provider: 'claude-provider', subagent: own, updatedAt: 1 };
  await kept.invoke({ body: { cli: 'claude-exp' } });
  assert.deepEqual(kept.session.subagent, own);

  // A remembered lane that only carried an inherited copy is refreshed to the
  // current default; one whose default no longer validates falls back to null.
  const stale = subagentDefaultsHarness(codexTask(), { claude: { providerId: 'p-new', model: 'haiku' } });
  stale.session.cliStates['claude-exp'] = { cliSessionId: null, provider: 'claude-provider',
    subagent: { providerId: 'p-old', model: 'opus', inherited: true }, updatedAt: 1 };
  await stale.invoke({ body: { cli: 'claude-exp' } });
  assert.deepEqual(stale.session.subagent, { providerId: 'p-new', model: 'haiku', inherited: true });

  const invalid = subagentDefaultsHarness(codexTask(), { claude: { providerId: 'gone', model: 'opus' } });
  await invalid.invoke({ body: { cli: 'claude-exp' } });
  assert.equal(invalid.session.subagent, null);

  // Ephemeral helper chats are not tasks: creation leaves them out, so does the switch.
  const helper = subagentDefaultsHarness({ ...codexTask(), ephemeral: true }, { claude: { providerId: 'p-ds', model: 'opus' } });
  await helper.invoke({ body: { cli: 'claude-exp' } });
  assert.equal(helper.session.subagent, null);
});

test('a deferred lane switch stages the destination family default for the next turn', async () => {
  const h = subagentDefaultsHarness(codexTask(), { claude: { providerId: 'p-ds', model: 'opus' } });
  h.chat.isStreaming = true;
  const res = await h.invoke({ body: { cli: 'claude-exp' } });
  assert.equal(res.body.deferred, true);
  assert.deepEqual(h.session.pendingConfiguration.profile.subagent, { providerId: 'p-ds', model: 'opus', inherited: true });
  h.chat.isStreaming = false;
  assert.equal(await h.runtime.applyPendingConfiguration('s1'), true);
  assert.equal(h.session.cli, 'claude');
  assert.deepEqual(h.session.subagent, { providerId: 'p-ds', model: 'opus', inherited: true });
});

test('pending handoff is consumed exactly once and emits the legacy acknowledgement', () => {
  const { runtime, session, effects } = createHarness();
  runtime.performCliSwitch(session, 'codex', {
    gitSnapshot: { branch: 'b', head: 'h', changes: [] },
  });
  effects.length = 0;
  assert.equal(runtime.consumePendingCliHandoff('s1'), true);
  assert.equal(session.pendingCliHandoff, undefined);
  assert.equal(session.lastCliHandoff.id, 'handoff_fixed');
  assert.deepEqual(effects, [
    'save:runtime.consume-cli-handoff',
    'chat:system',
  ]);
  assert.equal(runtime.consumePendingCliHandoff('s1'), false);
  assert.equal(effects.length, 2);
});

test('production composition mounts one runtime route and keeps only bounded exports', () => {
  const source = fs.readFileSync(path.join(__dirname, '..', 'server.js'), 'utf8');
  assert.match(source, /createCliSwitchRuntime\s*\(\s*\{/);
  assert.match(source, /cliSwitchRuntime\.mountRoutes\(app, asyncHandler\)/);
  assert.match(source, /const cliSwitchGitSnapshot = cliSwitchRuntime\.cliSwitchGitSnapshot/);
  assert.match(source, /const consumePendingCliHandoff = cliSwitchRuntime\.consumePendingCliHandoff/);
  assert.doesNotMatch(source, /function\s+performCliSwitch\s*\(/);
  assert.doesNotMatch(source, /app\.post\(['"]\/api\/sessions\/:id\/switch-cli/);
});

test('production switch ports resolve the current provider configuration and engine', async () => {
  const { hostSessionProviderConfigPorts, hostAutoCliSwitchPorts } = require('../src/native/binding').getNative();
  let routes, engine;
  const providers = {};
  const port = hostSessionProviderConfigPorts({ providers, getProviderRoutes: () => routes });
  const auto = hostAutoCliSwitchPorts(() => engine);
  const effects = [];
  const runtime = {
    async planTurnAsync(input) { assert.equal(this, runtime); return input; },
    pendingCliSwitch(id, cli) { assert.equal(this, runtime); return { id, cli }; },
    clearSession(id) { assert.equal(this, runtime); effects.push(id); },
  };
  engine = { autoProviderRuntime: runtime };
  routes = {
    providerDefaults: { codex: 'first' },
    validProviderId(cli, id) { assert.equal(this, undefined); return { cli, id }; },
  };
  assert.equal(port.getProviders(), providers);
  assert.equal(port.getProviderDefaults(), routes.providerDefaults);
  assert.deepEqual(port.validProviderId('codex', 'p'), { cli: 'codex', id: 'p' });
  const input = { id: 's1' };
  assert.equal(await auto.planAutoCliSwitch(input), input);
  assert.deepEqual(auto.pendingAutoCliSwitch('s1', 'codex'), { id: 's1', cli: 'codex' });
  auto.clearAutoProviderSession('s1');
  assert.deepEqual(effects, ['s1']);
});

test('web and app explain next-turn CLI changes without force intent', () => {
  const webHost = fs.readFileSync(path.join(__dirname, '..', 'public', 'chat.js'), 'utf8');
  const webPicker = fs.readFileSync(path.join(__dirname, '..', 'public', 'chat-live-ui.js'), 'utf8');
  const appService = fs.readFileSync(
    path.join(__dirname, '..', 'app', 'lib', 'services', 'session_service.dart'), 'utf8');
  // App 侧的「换道 / 线路面板」合并成了一枚运行配置 chip + 一张「运行配置」面板
  // （cli_switch_sheet.dart 已删除），"下轮生效" 的文案落在这两个文件里。
  const appPicker = [
    fs.readFileSync(
      path.join(__dirname, '..', 'app', 'lib', 'widgets', 'run_config', 'run_chip.dart'),
      'utf8'),
    fs.readFileSync(
      path.join(__dirname, '..', 'app', 'lib', 'widgets', 'run_config', 'run_config_sheet.dart'),
      'utf8'),
  ].join('\n');
  assert.match(webHost, /JSON\.stringify\(picked\)/);
  assert.doesNotMatch(appService.slice(appService.indexOf('Future<SessionCliConfig> switchSessionCli'), appService.indexOf('// ── CLI install')), /'force': true/);
  for (const source of [webPicker, appPicker]) {
    assert.match(source, /下轮/);
    assert.doesNotMatch(source, /直接终止该回复并清空排队消息/);
    assert.doesNotMatch(source, /运行中切换会被服务端拒绝|请在当前回复结束后切换/);
  }
});

test('install-specs returns the static official command table', async () => {
  const { invokeSpecs } = createHarness();
  const res = await invokeSpecs();
  assert.equal(res.statusCode, 200);
  assert.equal(res.body.ok, true);
  // 键是**家族**(= 升级目标), 不是车道: 升级的单位是 CLI 制品, 而 codex 与
  // codex-exp 派生同一个二进制、跑同一条命令, claude-exp 更是一条没有制品的车道。
  // 车道 → 家族由客户端用共享目录落(cliFamilyOf), 所以这里不该有车道行。
  assert.deepEqual(res.body.specs, {
    claude: { auto: true, command: 'npm install -g @anthropic-ai/claude-code', display: 'npm install -g @anthropic-ai/claude-code' },
    codex: { auto: true, command: 'curl -fsSL https://chatgpt.com/codex/install.sh | sh', display: 'curl -fsSL https://chatgpt.com/codex/install.sh | sh' },
    opencode: { auto: true, command: 'npm install -g opencode-ai', display: 'npm install -g opencode-ai' },
    qoder: { auto: true, command: 'curl -fsSL https://qoder.cn/install | bash', display: 'curl -fsSL https://qoder.cn/install | bash' },
    zcode: { auto: false, manual: 'ZCode 暂无官方 CLI 安装脚本, 请从官网 https://zcode.z.ai 下载安装 ZCode 桌面版(其内置 CLI)' },
    kimi: { auto: true, command: 'npm install -g @moonshot-ai/kimi-code', display: 'npm install -g @moonshot-ai/kimi-code' },
    codebuddy: { auto: true, command: 'npm install -g @tencent-ai/codebuddy-code', display: 'npm install -g @tencent-ai/codebuddy-code' },
    dsh: { auto: true, command: 'npm install -g @deepseek-ai/dsh', display: 'npm install -g @deepseek-ai/dsh' },
    gemini: { auto: true, command: 'npm install -g @google/gemini-cli', display: 'npm install -g @google/gemini-cli' },
    agy: { auto: true, command: 'curl -fsSL https://antigravity.google/cli/install.sh | bash', display: 'curl -fsSL https://antigravity.google/cli/install.sh | bash' },
    grok: { auto: true, command: 'npm install -g @xai-official/grok', display: 'npm install -g @xai-official/grok' },
    commandcode: { auto: true, command: 'npm install -g command-code', display: 'npm install -g command-code' },
    pi: { auto: true, command: 'npm install -g @earendil-works/pi-coding-agent', display: 'npm install -g @earendil-works/pi-coding-agent' },
  });
  assert.equal(res.body.specs['claude-exp'], undefined);
  assert.equal(res.body.specs['codex-exp'], undefined);
  // availability 反过来仍是**车道**键: 「这个 id 能不能被派生」天然按派生路径分开。
  assert.equal(res.body.availability.codex.available, true);
});

test('install-specs awaits environment discovery before reporting CLI availability', async () => {
  let discovered = false;
  const { invokeSpecs } = createHarness({
    refreshCliEnvironment: async () => { await new Promise(resolve => setImmediate(resolve)); discovered = true; },
    cliAvailabilitySummary: () => ({ codex: { available: discovered } }),
  });
  const res = await invokeSpecs();
  assert.equal(res.body.availability.codex.available, true);
});

test('install rejects an unsupported cli with 400', async () => {
  const { invokeInstall } = createHarness();
  const res = await invokeInstall('nope');
  assert.equal(res.statusCode, 400);
  assert.deepEqual(res.body, { ok: false, error: 'unsupported cli' });
});

test('install short-circuits to alreadyInstalled when the cli is available', async () => {
  const { invokeInstall } = createHarness();
  const res = await invokeInstall('codex');
  assert.equal(res.statusCode, 200);
  assert.equal(res.body.ok, true);
  assert.equal(res.body.alreadyInstalled, true);
  assert.equal(res.body.availability.codex.available, true);
});

test('install returns manual instructions for zcode when it is not available', async () => {
  const { invokeInstall } = createHarness({ availability: { zcode: { available: false } } });
  const res = await invokeInstall('zcode');
  assert.equal(res.statusCode, 400);
  assert.equal(res.body.ok, false);
  assert.equal(res.body.manual, true);
  assert.match(res.body.error, /ZCode/);
});

test('install transitions running -> done via a fake spawn that exits 0 and re-checks availability', async () => {
  let available = false;
  let proc = null;
  const fakeSpawn = () => {
    proc = new EventEmitter();
    proc.stdout = new EventEmitter();
    proc.stderr = new EventEmitter();
    proc.kill = () => {};
    return proc;
  };
  const harness = createHarness({
    spawnProcess: fakeSpawn,
    cliAvailabilitySummary: () => ({
      claude: { available: true }, codex: { available: available },
      opencode: { available: false }, zcode: { available: false }, qoder: { available: false },
    }),
  });
  let res = await harness.invokeInstall('codex');
  assert.equal(res.statusCode, 202);
  assert.equal(res.body.ok, true);
  assert.equal(res.body.cli, 'codex');
  assert.equal(res.body.command, 'curl -fsSL https://chatgpt.com/codex/install.sh | sh');
  const jobId = res.body.jobId;
  // running before exit, stdout 已被环形缓冲收录
  res = await harness.invokeStatus(jobId);
  assert.equal(res.statusCode, 200);
  assert.equal(res.body.job.status, 'running');
  assert.equal(res.body.job.cli, 'codex');
  proc.stdout.emit('data', 'installing codex\n');
  // 翻转可用性后 exit 0 -> done
  available = true;
  proc.emit('exit', 0, null);
  await new Promise(resolve => setImmediate(resolve));
  res = await harness.invokeStatus(jobId);
  assert.equal(res.body.job.status, 'done');
  assert.equal(res.body.job.exitCode, 0);
  assert.equal(res.body.job.error, null);
  assert.equal(res.body.availability.codex.available, true);
  assert.equal(res.body.job.logTail.includes('installing codex'), true);
});

test('a successful install waits for environment discovery before checking availability', async () => {
  let available = false;
  let finishDiscovery;
  const proc = new EventEmitter();
  proc.stdout = new EventEmitter();
  proc.stderr = new EventEmitter();
  proc.kill = () => {};
  const harness = createHarness({
    spawnProcess: () => proc,
    refreshCliEnvironment: async ({ force }) => {
      assert.equal(force, true);
      await new Promise(resolve => { finishDiscovery = resolve; });
      available = true;
    },
    cliAvailabilitySummary: () => ({ codex: { available } }),
  });
  const started = await harness.invokeInstall('codex');
  proc.emit('exit', 0, null);
  assert.equal((await harness.invokeStatus(started.body.jobId)).body.job.status, 'running');
  finishDiscovery();
  await new Promise(resolve => setImmediate(resolve));
  const status = await harness.invokeStatus(started.body.jobId);
  assert.equal(status.body.job.status, 'done');
  assert.equal(status.body.availability.codex.available, true);
});

test('install exit non-zero marks the job as error', async () => {
  let proc = null;
  const fakeSpawn = () => {
    proc = new EventEmitter();
    proc.stdout = new EventEmitter();
    proc.stderr = new EventEmitter();
    proc.kill = () => {};
    return proc;
  };
  const harness = createHarness({
    spawnProcess: fakeSpawn,
    availability: { codex: { available: false } },
  });
  let res = await harness.invokeInstall('codex');
  assert.equal(res.statusCode, 202);
  const jobId = res.body.jobId;
  proc.emit('exit', 1, null);
  res = await harness.invokeStatus(jobId);
  assert.equal(res.body.job.status, 'error');
  assert.equal(res.body.job.exitCode, 1);
  assert.match(res.body.job.error, /退出码|失败/);
});

test('安装超时后迟到的成功退出和错误事件不能覆盖终态', async t => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const child = new EventEmitter();
  child.stdout = new EventEmitter();
  child.stderr = new EventEmitter();
  const signals = [];
  child.kill = signal => { signals.push(signal); };
  let available = false, discoveries = 0;
  const h = createHarness({
    spawnProcess: () => child,
    cliAvailabilitySummary: () => ({ codex: { available } }),
    refreshCliEnvironment: async () => { discoveries++; },
  });
  const started = await h.invokeInstall('codex');
  assert.equal(started.statusCode, 202);
  t.mock.timers.tick(15 * 60 * 1000);
  const expired = (await h.invokeStatus(started.body.jobId)).body.job;
  assert.deepEqual(signals, ['SIGKILL']);
  assert.equal(expired.status, 'error');
  assert.equal(expired.error, '安装超时');
  assert.equal(expired.exitCode, null);

  available = true;
  child.emit('exit', 0, null);
  child.emit('error', new Error('迟到的进程错误'));
  await new Promise(resolve => setImmediate(resolve));
  const after = (await h.invokeStatus(started.body.jobId)).body.job;
  assert.deepEqual(after, expired, '后续事件必须保留第一次超时终态');
  assert.equal(discoveries, 0, '超时任务不能再次进入成功安装的环境刷新流程');
});

test('安装日志合并标准输出与错误输出并按 UTF-16 代码单元保留尾部', async () => {
  const child = new EventEmitter();
  child.stdout = new EventEmitter();
  child.stderr = new EventEmitter();
  child.kill = () => {};
  const h = createHarness({
    spawnProcess: () => child,
    availability: { codex: { available: false } },
  });
  const started = await h.invokeInstall('codex');
  assert.equal(started.statusCode, 202);
  try {
    // 第二块超过环形缓冲收缩阈值；尾部刻意从 emoji 的低代理项开始，
    // 因此按 UTF-8 字节、Unicode 字符或有损 UTF-16 解码都会改变结果。
    const prefix = '旧日志🙂\n';
    const output = '😀中'.repeat(9000) + '尾';
    child.stdout.emit('data', Buffer.from(prefix, 'utf8'));
    child.stderr.emit('data', Buffer.from(output, 'utf8'));
    const expected = (prefix + output).slice(-(12 * 1024));
    const first = (await h.invokeStatus(started.body.jobId)).body.job.logTail;
    assert.equal(first, expected);
    assert.equal(first.length, 12 * 1024);
    assert.equal(first.charCodeAt(0), 0xDE00, '截断边界保留原有 JavaScript 代理项语义');

    const suffix = '\n完成✅';
    child.stdout.emit('data', Buffer.from(suffix, 'utf8'));
    const second = (await h.invokeStatus(started.body.jobId)).body.job.logTail;
    assert.equal(second, (expected + suffix).slice(-(12 * 1024)));
  } finally {
    child.emit('exit', 1, null);
  }
});

test('install returns 409 while a job for the same cli is still running', async () => {
  const fakeSpawn = () => {
    const ee = new EventEmitter();
    ee.stdout = new EventEmitter();
    ee.stderr = new EventEmitter();
    ee.kill = () => {};
    return ee;
  };
  const harness = createHarness({
    spawnProcess: fakeSpawn,
    availability: { codex: { available: false } },
  });
  let res = await harness.invokeInstall('codex');
  assert.equal(res.statusCode, 202);
  const firstJobId = res.body.jobId;
  res = await harness.invokeInstall('codex');
  assert.equal(res.statusCode, 409);
  assert.equal(res.body.ok, false);
  assert.equal(res.body.running, true);
  assert.equal(res.body.jobId, firstJobId);
});

test('install-status returns 404 for an unknown job id', async () => {
  const { invokeStatus } = createHarness();
  const res = await invokeStatus('does-not-exist');
  assert.equal(res.statusCode, 404);
  assert.deepEqual(res.body, { ok: false, error: 'job not found' });
});

// ── GET /api/cli/versions ─────────────────────────────────────────────────
// 只读版本探测: 报告 multicc 实际派生的二进制的 `--version`, 缓存 1 天, 不升级。
function fakeExecFile(versionByCmd, { failCmds = [] } = {}) {
  const calls = [];
  const fn = (cmd, args, _options, cb) => {
    calls.push({ cmd, args });
    if (failCmds.includes(cmd)) return cb(new Error(`spawn ${cmd} ENOENT`), '', '');
    const stub = versionByCmd[cmd];
    if (stub == null) return cb(new Error(`no stub for ${cmd}`), '', '');
    if (typeof stub === 'string') return cb(null, stub, '');
    return cb(null, stub.stdout || '', stub.stderr || '');
  };
  fn.calls = calls;
  return fn;
}

const VERSION_CMDS = {
  claude: '/bin/claude', 'claude-exp': process.execPath,
  codex: '/bin/codex', opencode: '/bin/opencode',
  zcode: '/bin/zcode', qoder: '/bin/qoderclicn', kimi: 'kimi',
};

test('cli/versions reports the spawned binary version and parses noisy output', async () => {
  const exec = fakeExecFile({
    '/bin/claude': 'claude v2.0.1 (cli)\n',
    '/bin/codex': 'codex-cli 0.20.0',
    '/bin/opencode': '0.1.48',
    '/bin/zcode': { stdout: '', stderr: 'zcode 1.2.3' }, // 版本落在 stderr 也能解析
    '/bin/qoderclicn': '1.1.4',
  });
  const harness = createHarness({
    cliCommands: VERSION_CMDS,
    execFileVersion: exec,
    availability: {
      claude: { available: true }, 'claude-exp': { available: true },
      codex: { available: true }, opencode: { available: true },
      zcode: { available: true }, qoder: { available: true }, kimi: { available: false },
    },
  });
  const res = await harness.invokeVersions();
  assert.equal(res.statusCode, 200);
  assert.equal(res.body.ok, true);
  assert.equal(res.body.cached, false);
  assert.equal(res.body.versions.qoder.version, '1.1.4');
  assert.equal(res.body.versions.qoder.cmd, '/bin/qoderclicn');
  assert.equal(res.body.versions.qoder.available, true);
  assert.equal(res.body.versions.claude.version, '2.0.1');
  // claude 的 chat 引擎随 MultiCC 走, 不在升级范围里: 它挂在家族的 bundled 上
  // (面板把这一行写成副标题, 不给装不了的按钮), 同一 id 的终端二进制仍照常探测。
  // 版本优先读实际装着的 SDK(读不到才退回 package.json 的声明值) —— 两条路径都以
  // 真实依赖为准。
  const sdkDep = require('../package.json').devDependencies['@anthropic-ai/claude-agent-sdk'];
  const binary = require('../src/native/binding').cliCapability.bundledClaudeCodeBinary();
  let installedSdkVersion;
  try { installedSdkVersion = JSON.parse(fs.readFileSync(path.join(path.dirname(binary), 'package.json'), 'utf8')).version; } catch (_) {}
  assert.deepEqual(res.body.versions.claude.bundled, [{
    lane: 'claude', engine: 'Claude Agent SDK', kind: 'chat',
    available: true, version: installedSdkVersion || String(sdkDep).replace(/^[~^]/, ''),
    // 这个用例没有注入内置引擎的 Claude Code 版本: 基线照实报 null, 不编一个。
    cliVersion: null,
  }]);
  assert.equal(res.body.versions['claude-exp'], undefined);
  assert.equal(res.body.versions.codex.version, '0.20.0');
  assert.equal(res.body.versions.zcode.version, '1.2.3'); // 从 stderr 解析
  // 探测确实用的是 --version, 且解析出的正是注入的那个二进制路径
  assert.deepEqual(exec.calls.find(c => c.cmd === '/bin/qoderclicn').args, ['--version']);
  assert.equal(exec.calls.some(c => c.cmd === process.execPath), false);
});

test('claude 的升级基线是 MultiCC 内置的 Claude Code，不是 npm 上的最新版', async () => {
  const exec = fakeExecFile({ '/bin/claude': 'claude v2.1.305' });
  const asked = [];
  const harness = createHarness({
    cliCommands: { claude: '/bin/claude' },
    execFileVersion: exec,
    bundledClaudeCodeVersion: async () => '2.1.307',
    fetchLatestVersion: async pkg => { asked.push(pkg); return '2.1.309'; },
    availability: { claude: { available: true } },
  });
  const res = await harness.invokeVersions();
  // 目标就是内置引擎那一版: 升到 2.1.307 之后 chat 与终端已经是同一代。
  assert.equal(res.body.versions.claude.latest, '2.1.307');
  assert.equal(res.body.versions.claude.updateAvailable, true);
  assert.equal(res.body.versions.claude.updateSource, 'multiCC');
  assert.equal(res.body.versions.claude.bundled[0].cliVersion, '2.1.307');
  assert.equal(asked.includes('@anthropic-ai/claude-code'), false, 'claude 不再问 npm');
});

test('不比 MultiCC 内置引擎旧时，claude 不提示升级', async () => {
  const exec = fakeExecFile({ '/bin/claude': 'claude v2.1.305' });
  const harness = createHarness({
    cliCommands: { claude: '/bin/claude' },
    execFileVersion: exec,
    bundledClaudeCodeVersion: async () => '2.1.301',
    // npm 上有 9.9.9 也不该催: 那装不到 chat 车道去
    fetchLatestVersion: async () => '9.9.9',
    availability: { claude: { available: true } },
  });
  const res = await harness.invokeVersions();
  assert.equal(res.body.versions.claude.version, '2.1.305');
  assert.equal(res.body.versions.claude.updateAvailable, false);
  assert.equal(res.body.updateCount, 0);
});

test('探不到内置基线时退回 npm 口径，不会因此彻底失去检测', async () => {
  const exec = fakeExecFile({ '/bin/claude': 'claude v2.0.1' });
  const harness = createHarness({
    cliCommands: { claude: '/bin/claude' },
    execFileVersion: exec,
    bundledClaudeCodeVersion: async () => null,
    fetchLatestVersion: async () => '2.0.2',
    availability: { claude: { available: true } },
  });
  const res = await harness.invokeVersions();
  assert.equal(res.body.versions.claude.latest, '2.0.2');
  assert.equal(res.body.versions.claude.updateAvailable, true);
  assert.equal(res.body.versions.claude.updateSource, 'npm');
  assert.equal(res.body.versions.claude.bundled[0].cliVersion, null);
});

test('cli/versions skips unavailable clis without spawning them', async () => {
  const exec = fakeExecFile({ '/bin/claude': '2.0.1', '/bin/qoderclicn': '1.1.4' });
  const harness = createHarness({
    cliCommands: VERSION_CMDS,
    execFileVersion: exec,
    availability: {
      claude: { available: true }, codex: { available: false }, opencode: { available: false },
      zcode: { available: false }, qoder: { available: true }, kimi: { available: false },
    },
  });
  const res = await harness.invokeVersions();
  assert.equal(res.body.versions.kimi.available, false);
  assert.equal(res.body.versions.kimi.version, null);
  assert.equal(res.body.versions.codex.available, false);
  // 只为可用的 claude/qoder spawn, 其余不触发子进程(避免 ENOENT 噪声)
  const spawned = exec.calls.map(c => c.cmd).sort();
  assert.deepEqual(spawned, ['/bin/claude', '/bin/qoderclicn']);
});

test('cli/versions caches within the TTL and re-probes on ?refresh=1', async () => {
  const exec = fakeExecFile({ '/bin/qoderclicn': '1.1.4' });
  const harness = createHarness({
    cliCommands: VERSION_CMDS,
    execFileVersion: exec,
    availability: { qoder: { available: true } },
  });
  const first = await harness.invokeVersions();
  assert.equal(first.body.cached, false);
  const callsAfterFirst = exec.calls.length;
  const second = await harness.invokeVersions();
  assert.equal(second.body.cached, true);
  assert.equal(exec.calls.length, callsAfterFirst); // 命中缓存, 未再 spawn
  const third = await harness.invokeVersions(true); // ?refresh=1
  assert.equal(third.body.cached, false);
  assert.ok(exec.calls.length > callsAfterFirst); // 强制重探
});

test('cli/versions re-probes once the TTL elapses', async () => {
  let now = 1000;
  const exec = fakeExecFile({ '/bin/qoderclicn': '1.1.4' });
  const harness = createHarness({
    clock: () => now,
    cliCommands: VERSION_CMDS,
    execFileVersion: exec,
    availability: { qoder: { available: true } },
  });
  await harness.invokeVersions();
  const afterFirst = exec.calls.length;
  now += 60 * 1000; // 1 分钟: 仍在 1 天 TTL 内
  const cached = await harness.invokeVersions();
  assert.equal(cached.body.cached, true);
  assert.equal(exec.calls.length, afterFirst);
  now += 24 * 60 * 60 * 1000; // 跨过 TTL
  const stale = await harness.invokeVersions();
  assert.equal(stale.body.cached, false);
  assert.ok(exec.calls.length > afterFirst);
});

test('cli/versions reports a per-cli error entry without failing the whole call', async () => {
  const exec = fakeExecFile(
    { '/bin/claude': 'no version here' }, // 无法解析
    { failCmds: ['/bin/qoderclicn'] },     // spawn 失败
  );
  const harness = createHarness({
    cliCommands: VERSION_CMDS,
    execFileVersion: exec,
    availability: { claude: { available: true }, qoder: { available: true } },
  });
  const res = await harness.invokeVersions();
  assert.equal(res.statusCode, 200); // 单点失败不影响整体 200
  assert.equal(res.body.ok, true);
  assert.equal(res.body.versions.claude.version, null);
  assert.match(res.body.versions.claude.error, /not parseable/);
  assert.equal(res.body.versions.qoder.version, null);
  assert.match(res.body.versions.qoder.error, /ENOENT/);
});


test('applying a pending switch publishes nothing when persistence fails and remains retryable', async () => {
  const { createSessionPersistence } = require('../src/native/binding');
  const session = { id: 's1', dirId: 'd1', cli: 'claude', kind: 'chat', cliSessionId: 'original' };
  const records = recordsOf([['s1', session]]); let fail = false;
  const persistence = createSessionPersistence({ records, store: { save() { if (fail) throw Error('disk-full'); } } });
  const h = createHarness({ session, records, sessionPersistence: persistence });
  h.chat.isStreaming = true; await h.invoke({ body: { cli: 'codex' } });
  h.chat.isStreaming = false; h.effects.length = 0; fail = true;
  await assert.rejects(() => h.runtime.applyPendingConfiguration('s1'), /could not be persisted/);
  assert.equal(records.get('s1').cli, 'claude'); assert.ok(records.get('s1').pendingConfiguration);
  assert.equal(h.effects.some(e => /close|message:|chat:|workspace:/.test(e)), false);
  fail = false; assert.equal(await h.runtime.applyPendingConfiguration('s1'), true);
  assert.equal(records.get('s1').cli, 'codex'); persistence.stop();
});

test('a pending profile applies once at an idle boundary; live steering retains the original route', async () => {
  const { stageConfiguration } = require('./helpers/native-session-pending-configuration');
  const h = createHarness();
  stageConfiguration(h.session, { ...h.session, model: 'next-model', provider: 'next-provider' });
  h.chat.isStreaming = true;
  assert.equal(await h.runtime.applyPendingConfiguration('s1', { originContinue: true, directUserInput: true }), true);
  assert.equal(h.session.model, 'claude-model'); assert.equal(h.effects.includes('stream-close:s1'), false);
  h.chat.isStreaming = false; await h.runtime.applyPendingConfiguration('s1');
  assert.equal(h.session.provider, 'next-provider'); assert.equal(h.session.model, 'next-model');
  assert.equal(h.session.cliSessionId, 'claude-native'); assert.equal(h.session.pendingConfiguration, undefined);
  assert.equal(h.effects.filter(e => e === 'stream-close:s1').length, 1);
});

test('待生效自动池只在实际变更时清理线路，保存相同配置保留线路', async () => {
  const { stageConfiguration } = require('./helpers/native-session-pending-configuration');
  for (const change of ['same', 'pool', 'manual']) {
    const h = createHarness();
    h.session.providerSelection = { mode: 'auto', protocol: 'anthropic', candidates: [
      { providerId: 'relay-a' }, { providerId: 'relay-b' },
    ] };
    h.session.autoProviderLastRoute = { providerId: 'relay-b', model: 'model-b' };
    const route = h.session.autoProviderLastRoute;
    const draft = JSON.parse(JSON.stringify(h.session));
    if (change === 'pool') draft.providerSelection.candidates[0].providerId = 'relay-c';
    if (change === 'manual') draft.providerSelection = null;
    stageConfiguration(h.session, draft);
    assert.equal(h.session.autoProviderLastRoute, route);
    assert.equal(await h.runtime.applyPendingConfiguration('s1', { originContinue: true }), true);
    assert.equal(h.session.autoProviderLastRoute, route);
    assert.equal(await h.runtime.applyPendingConfiguration('s1'), true);
    assert.equal(h.session.autoProviderLastRoute, change === 'same' ? route : undefined);
  }
});

test('待生效配置持久化失败会恢复自动池当前线路', async () => {
  const { stageConfiguration } = require('./helpers/native-session-pending-configuration');
  const { createSessionPersistence } = require('../src/native/binding');
  const session = { id: 's1', dirId: 'd1', cli: 'claude', kind: 'chat',
    providerSelection: { mode: 'auto', protocol: 'anthropic', candidates: [
      { providerId: 'relay-a' }, { providerId: 'relay-b' },
    ] }, autoProviderLastRoute: { providerId: 'relay-b', model: 'model-b' } };
  const records = recordsOf([['s1', session]]);
  let fail = true;
  const persistence = createSessionPersistence({ records, store: {
    save() { if (fail) throw Error('disk-full'); },
  } });
  const h = createHarness({ session, records, sessionPersistence: persistence });
  stageConfiguration(session, { ...session, providerSelection: null });
  await assert.rejects(() => h.runtime.applyPendingConfiguration('s1'), /could not be persisted/);
  assert.equal(records.get('s1').autoProviderLastRoute.providerId, 'relay-b');
  assert.equal(records.get('s1').providerSelection.mode, 'auto');
  assert.ok(records.get('s1').pendingConfiguration);
  fail = false;
  assert.equal(await h.runtime.applyPendingConfiguration('s1'), true);
  assert.equal(records.get('s1').autoProviderLastRoute, undefined);
  persistence.stop();
});

// ── Auto Provider lane switch ─────────────────────────────────────────────
// A pool whose lines span CLIs moves the session at the turn boundary through
// the manual switch path; the pool travels with it and the planned line becomes
// the target lane's provider.
function autoPool(extra = {}) {
  return {
    version: 1, mode: 'auto', protocol: 'anthropic', maxAttempts: 3, sticky: true,
    allowCrossTrust: false, cliSwitch: 'failover',
    candidates: [
      { providerId: 'claude-provider', cli: 'claude', enabled: true, priority: 1 },
      { providerId: 'codex-line', cli: 'codex', enabled: true, priority: 2 },
    ],
    ...extra,
  };
}

test('an auto pool with cliSwitch moves the session to the planned lane and keeps the pool', async () => {
  const plans = [];
  const h = createHarness({
    planAutoCliSwitch: (args) => {
      plans.push(args);
      return { cli: 'codex', fromCli: 'claude', providerId: 'codex-line', providerName: 'Codex Line', model: 'gpt-5' };
    },
  });
  const pool = autoPool();
  h.session.providerSelection = pool;
  assert.equal(await h.runtime.applyPendingConfiguration('s1', { clientMsgId: 'm1' }, 'hard question'), true);
  assert.equal(plans.length, 1);
  assert.equal(plans[0].text, 'hard question');
  assert.equal(h.session.cli, 'codex');
  assert.equal(h.session.providerSelection, pool, 'the same pool object must follow the session');
  assert.equal(h.session.provider, 'codex-line');
  assert.equal(h.session.model, null);
  assert.equal(h.session.pendingCliHandoff.reason, 'auto_provider_cli_switch');
  assert.equal(h.session.pendingCliHandoff.fromCli, 'claude');
  assert.equal(h.session.cliStates.codex.provider, 'codex-line', 'the lane remembers its concrete line');
  assert.ok(h.effects.includes('mutate:runtime.auto-provider-cli-switch'));
  assert.ok(h.effects.includes('message:handoff_fixed'));
  assert.ok(h.effects.includes('chat:cli_switched'));
  assert.ok(h.effects.includes('chat:system'));
  assert.equal(h.effects.some(e => e.startsWith('prepare:')), false, 'a fresh Codex lane has no thread to move');
});

test('a resumable Codex thread is moved to the planned line before the switch', async () => {
  const h = createHarness({
    planAutoCliSwitch: () => ({ cli: 'codex', providerId: 'codex-line', providerName: 'Codex Line' }),
  });
  h.session.cliStates.codex = { ...(h.session.cliStates.codex || {}), cliSessionId: 'codex-native', provider: 'codex-default' };
  h.session.providerSelection = autoPool();
  await h.runtime.applyPendingConfiguration('s1', {}, 'x');
  assert.equal(h.session.cliSessionId, 'codex-native');
  const sync = h.effects.indexOf('prepare:codex-native');
  assert.ok(sync >= 0);
  assert.ok(sync < h.effects.indexOf('mutate:runtime.auto-provider-cli-switch'));
});

test('a switch to a lane whose native session vanished is not marked as a reused target', async () => {
  const probed = [];
  const h = createHarness({
    planAutoCliSwitch: () => ({ cli: 'codex', providerId: 'codex-line', providerName: 'Codex Line' }),
    nativeSessionExists: (cli, state) => { probed.push([cli, state.cliSessionId]); return false; },
  });
  h.session.cliStates.codex = { ...(h.session.cliStates.codex || {}), cliSessionId: 'codex-gone', provider: 'codex-default' };
  h.session.providerSelection = autoPool();
  await h.runtime.applyPendingConfiguration('s1', {}, 'x');
  assert.deepEqual(probed, [['codex', 'codex-gone']]);
  assert.equal(h.session.cli, 'codex');
  assert.equal(h.session.cliSessionId, null, 'the vanished id is not resumed');
  assert.equal(h.session.pendingCliHandoff.reusedTarget, false,
    'reusedTarget=true is what makes the turn engine reject a fresh native session');
  assert.equal(h.session.pendingCliHandoff.status, 'pending');
});

// These regressions execute the real Rust worker against isolated disk stores.
// A no-op migration mock hid the original failure before the switch guard ran.
function nativeRouteHarness(t, extra = {}) {
  const home = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-switch-route-'));
  t.after(() => fs.rmSync(home, { recursive: true, force: true }));
  const native = require('../src/native/binding').getNative();
  const h = createHarness({
    availability: { claude: { available: true }, codex: { available: true }, 'codex-exp': { available: true } },
    nativeSessionExists: () => { throw new Error('Codex must not use a second host-side history scan'); },
    prepareCliSwitchRoute: async input => JSON.parse(await native.prepareCliSwitchRoute(JSON.stringify({ ...input, homeDir: home }))),
    ...extra,
  });
  return { h, home };
}

test('real Rust preparation rebuilds missing Codex threads through manual, deferred and automatic switches', async t => {
  for (const cli of ['codex', 'codex-exp']) {
    for (const flow of ['manual', 'deferred', 'auto']) {
      const { h, home } = nativeRouteHarness(t, {
        planAutoCliSwitch: flow === 'auto' ? () => ({ cli, providerId: 'chosen-provider' }) : undefined,
      });
      h.session.cliStates[cli] = { cliSessionId: 'missing-thread', streamSessionId: 'missing-stream',
        provider: 'old-provider', model: 'remembered-model' };
      if (flow === 'manual') {
        const res = await h.invoke({ body: { cli } });
        assert.equal(res.statusCode, 200);
      } else if (flow === 'deferred') {
        h.chat.isStreaming = true;
        assert.equal((await h.invoke({ body: { cli } })).body.deferred, true);
        h.session.pendingConfiguration.profile.provider = 'chosen-provider';
        h.session.pendingConfiguration.profile.model = 'chosen-model';
        h.chat.isStreaming = false;
        assert.equal(await h.runtime.applyPendingConfiguration('s1', { directUserInput: true }), true);
        assert.equal(h.session.model, 'chosen-model');
      } else {
        h.session.providerSelection = autoPool();
        assert.equal(await h.runtime.applyPendingConfiguration('s1', {}, 'next instruction'), true);
      }
      assert.equal(h.session.cli, cli);
      assert.equal(h.session.cliSessionId, null);
      assert.equal(h.session._streamSessionId, undefined);
      assert.equal(h.session.cliStates.claude.cliSessionId, 'claude-native');
      assert.equal(h.session.pendingCliHandoff.reusedTarget, false);
      assert.match(JSON.stringify(h.session.pendingCliHandoff.checkpoint), /history:s1/);
      assert.equal(h.session.pendingConfiguration, undefined);
      assert.equal(h.session.provider, flow === 'manual' ? 'old-provider' : 'chosen-provider');
      assert.equal(fs.existsSync(path.join(home, '.multicc')), false, 'absence creates no replacement history on disk');
    }
  }
});

test('real Rust preparation retains and migrates an existing thread before a deferred provider switch', async t => {
  const { h, home } = nativeRouteHarness(t);
  const source = path.join(home, '.multicc/codex-homes/old-provider/sessions/2026/11/07/rollout-now-thread-1.jsonl');
  fs.mkdirSync(path.dirname(source), { recursive: true });
  fs.writeFileSync(source, 'original history');
  h.session.cliStates.codex = { cliSessionId: 'thread-1', provider: 'old-provider' };
  h.chat.isStreaming = true;
  await h.invoke({ body: { cli: 'codex' } });
  h.session.pendingConfiguration.profile.provider = 'chosen-provider';
  h.chat.isStreaming = false;
  assert.equal(await h.runtime.applyPendingConfiguration('s1'), true);
  assert.equal(h.session.cliSessionId, 'thread-1');
  assert.equal(h.session.pendingCliHandoff.reusedTarget, true);
  assert.equal(h.session.provider, 'chosen-provider');
  const { createCodexSessionHomeRuntime } = require('../src/native/binding').codexSessionHome;
  const canonical = createCodexSessionHomeRuntime({ sessionHomesDir: path.join(home, '.multicc/codex-session-homes') }).codexSessionHome('s1');
  assert.equal(fs.readFileSync(path.join(canonical, 'sessions/2026/11/07/rollout-now-thread-1.jsonl'), 'utf8'), 'original history');
  assert.equal(fs.readFileSync(source, 'utf8'), 'original history');
});

test('Codex profile preparation copies the requested rollout on the Rust worker', async t => {
  const { home } = nativeRouteHarness(t);
  const source = path.join(home, '.codex/sessions/2026/11/07/rollout-now-thread-1.jsonl');
  fs.mkdirSync(path.dirname(source), { recursive: true });
  fs.writeFileSync(source, 'first turn');
  const input = { homeDir: home, logicalSessionId: 's1', nativeSessionId: 'thread-1' };
  const prepared = await synchronizeCodexProfileRoute({
    ...input, fromProviderId: null, toProviderId: 'managed',
  });
  assert.equal(prepared.synchronized, true);
  const { createCodexSessionHomeRuntime } = require('../src/native/binding').codexSessionHome;
  const canonical = createCodexSessionHomeRuntime({
    sessionHomesDir: path.join(home, '.multicc/codex-session-homes'),
  }).codexSessionHome('s1');
  const managed = path.join(canonical, 'sessions/2026/11/07/rollout-now-thread-1.jsonl');
  assert.equal(fs.readFileSync(managed, 'utf8'), 'first turn');
  fs.appendFileSync(managed, '\nsecond turn');
  await synchronizeCodexProfileRoute({ ...input, fromProviderId: 'managed', toProviderId: null });
  assert.equal(fs.readFileSync(source, 'utf8'), 'first turn\nsecond turn');
  for (const fromProviderId of [null, 'codex-official']) {
    const missing = await synchronizeCodexProfileRoute({
      ...input, nativeSessionId: 'missing', fromProviderId, toProviderId: 'managed',
    });
    assert.equal(missing.nativeSessionExists, false);
    assert.equal(missing.synchronized, false);
  }
  const duplicate = path.join(home, '.multicc/codex-homes/old-provider/sessions/2026/11/07/rollout-now-thread-ambig.jsonl');
  const globalDup = path.join(home, '.codex/sessions/2026/11/07/rollout-now-thread-ambig.jsonl');
  for (const file of [duplicate, globalDup]) {
    fs.mkdirSync(path.dirname(file), { recursive: true });
    fs.writeFileSync(file, 'dup');
  }
  await assert.rejects(synchronizeCodexProfileRoute({
    ...input, logicalSessionId: 's-ambig', nativeSessionId: 'thread-ambig',
    fromProviderId: 'old-provider', toProviderId: 'managed',
  }), { code: 'CODEX_SESSION_ROLLOUT_AMBIGUOUS', status: 409, safe: true });
});

test('ambiguous Rust history preserves the pending choice and a later retry consumes it once', async t => {
  const { h, home } = nativeRouteHarness(t);
  const files = ['.codex', '.multicc/codex-homes/old-provider'].map(root =>
    path.join(home, root, 'sessions/rollout-now-thread-1.jsonl'));
  for (const file of files) { fs.mkdirSync(path.dirname(file), { recursive: true }); fs.writeFileSync(file, 'history'); }
  h.session.cliStates.codex = { cliSessionId: 'thread-1', provider: 'old-provider' };
  h.chat.isStreaming = true; await h.invoke({ body: { cli: 'codex' } }); h.chat.isStreaming = false;
  h.effects.length = 0;
  const pending = JSON.stringify(h.session.pendingConfiguration);
  await assert.rejects(() => h.runtime.applyPendingConfiguration('s1'), /CODEX_SESSION_ROLLOUT_AMBIGUOUS/);
  assert.equal(h.session.cli, 'claude');
  assert.equal(h.session.cliSessionId, 'claude-native');
  assert.equal(JSON.stringify(h.session.pendingConfiguration), pending);
  assert.equal(h.effects.some(e => /close|message:|chat:|workspace:/.test(e)), false);
  fs.unlinkSync(files[1]);
  assert.equal(await h.runtime.applyPendingConfiguration('s1'), true);
  assert.equal(h.session.cliSessionId, 'thread-1');
  assert.equal(h.session.pendingConfiguration, undefined);
  assert.equal(h.effects.filter(e => e.startsWith('message:')).length, 1);
});

test('a newer configuration arriving during Rust preparation is retained and concurrent delivery defers', async () => {
  let release, entered;
  const started = new Promise(resolve => { entered = resolve; });
  const h = createHarness({ prepareCliSwitchRoute: () => new Promise(resolve => { release = resolve; entered(); }) });
  h.chat.isStreaming = true; await h.invoke({ body: { cli: 'codex' } }); h.chat.isStreaming = false;
  const first = h.runtime.applyPendingConfiguration('s1');
  await started;
  assert.equal(await h.runtime.applyPendingConfiguration('s1'), false);
  await h.invoke({ body: { cli: 'opencode' } });
  release({ probeHandled: true, nativeSessionExists: false });
  assert.equal(await first, false);
  assert.equal(h.session.cli, 'claude');
  assert.equal(h.session.pendingConfiguration.cli, 'opencode');
  assert.equal(h.effects.some(e => e.startsWith('message:')), false);
});

test('a same-lane deferred Codex profile rebuilds a missing thread with a visible checkpoint', async t => {
  const { h } = nativeRouteHarness(t);
  h.session.cli = 'codex'; h.chat.cli = 'codex';
  h.session.cliSessionId = 'missing'; h.session.provider = 'old-provider';
  h.session.pendingConfiguration = { cli: 'codex', fresh: false,
    profile: { provider: 'chosen-provider', model: 'chosen-model', effort: 'high' } };
  assert.equal(await h.runtime.applyPendingConfiguration('s1'), true);
  assert.equal(h.session.cliSessionId, null);
  assert.equal(h.session.pendingConfiguration, undefined);
  assert.equal(h.session.model, 'chosen-model');
  assert.equal(h.session.provider, 'chosen-provider');
  assert.equal(h.session.pendingCliHandoff.reusedTarget, false);
  assert.equal(h.effects.filter(e => e.startsWith('message:')).length, 1);
});

test('a manual switch cannot overwrite a newer choice while Rust preparation is in flight', async () => {
  let release, entered;
  const started = new Promise(resolve => { entered = resolve; });
  const h = createHarness({ prepareCliSwitchRoute: () => new Promise(resolve => { release = resolve; entered(); }) });
  const first = h.invoke({ body: { cli: 'codex' } });
  await started;
  const next = await h.invoke({ body: { cli: 'opencode' } });
  assert.equal(next.body.deferred, true);
  release({ probeHandled: true, nativeSessionExists: false });
  const stale = await first;
  assert.equal(stale.statusCode, 409);
  assert.equal(stale.body.code, 'cli_switch_changed');
  assert.equal(h.session.cli, 'claude');
  assert.equal(h.session.pendingConfiguration.cli, 'opencode');
  assert.equal(h.effects.some(e => e.startsWith('message:')), false);
});

test('the lane switch stays out of the way: staged choices, legacy pools, unavailable lanes, planner faults', async () => {
  const base = () => ({ cli: 'codex', providerId: 'codex-line' });
  const noReservation = { pendingAutoCliSwitch: () => null };
  let h = createHarness({ ...noReservation, planAutoCliSwitch: base });
  h.session.providerSelection = autoPool({ cliSwitch: undefined });
  await h.runtime.applyPendingConfiguration('s1', {}, 'x');
  assert.equal(h.session.cli, 'claude', 'a single-lane pool never leaves its CLI');

  h = createHarness({ ...noReservation, planAutoCliSwitch: base, availability: { claude: { available: true } } });
  h.session.providerSelection = autoPool();
  assert.equal(await h.runtime.applyPendingConfiguration('s1', {}, 'x'), true);
  assert.equal(h.session.cli, 'claude', 'an uninstalled target lane is not entered');

  h = createHarness({ ...noReservation, planAutoCliSwitch: () => { throw new Error('planner down'); } });
  h.session.providerSelection = autoPool();
  assert.equal(await h.runtime.applyPendingConfiguration('s1', {}, 'x'), true, 'a planner fault never blocks the turn');
  assert.equal(h.session.cli, 'claude');

  let called = 0;
  h = createHarness({ ...noReservation, planAutoCliSwitch: () => { called += 1; return base(); } });
  h.session.providerSelection = autoPool();
  h.chat.isStreaming = true;
  await h.runtime.applyPendingConfiguration('s1', {}, 'x');
  assert.equal(called, 0, 'a busy session is not re-planned mid-turn');
  assert.equal(h.session.cli, 'claude');
  h.chat.isStreaming = false;
  h.session.pendingConfiguration = { cli: 'opencode', fresh: false, profile: {} };
  assert.equal(await h.runtime.applyPendingConfiguration('s1', { originContinue: true }), true);
  assert.equal(called, 0, 'without a reservation, a continuation keeps its lane and staged user choice');
  assert.equal(h.session.pendingConfiguration.cli, 'opencode');
});

function pendingCodexSwitch(_sessionId, cli) {
  return cli === 'codex' ? null : { cli: 'codex', providerId: 'codex-line' };
}

test('a reserved CLI handoff defers while busy and resumes only after the target lane is active', async () => {
  let planned = 0;
  const observedClis = [];
  const h = createHarness({
    pendingAutoCliSwitch: (id, cli) => { observedClis.push(cli); return pendingCodexSwitch(id, cli); },
    planAutoCliSwitch: () => { planned += 1; return { cli: 'codex', providerId: 'codex-line' }; },
  });
  h.session.providerSelection = autoPool();
  h.chat.isStreaming = true;
  const before = JSON.stringify(h.session);
  assert.equal(await h.runtime.applyPendingConfiguration('s1', { originContinue: true }, 'resume'), false);
  assert.equal(planned, 0, 'the active CLI must not be switched underneath its running turn');
  assert.equal(JSON.stringify(h.session), before);
  assert.equal(h.effects.includes('stream-settle:s1'), false);
  h.chat.isStreaming = false;
  assert.equal(await h.runtime.applyPendingConfiguration('s1', { originContinue: true }, 'resume'), true);
  assert.equal(planned, 1);
  assert.equal(h.session.cli, 'codex');
  assert.equal(h.chat.cli, 'codex');
  assert.equal(h.session.provider, 'codex-line');
  assert.equal(observedClis.at(-1), 'codex', 'the reservation is checked against the committed target lane');
  assert.equal(h.effects.filter(e => e === 'message:handoff_fixed').length, 1);
});

test('an unresolved reservation blocks absent plans, planner faults and unavailable targets', async () => {
  for (const overrides of [
    {},
    { planAutoCliSwitch: () => null },
    { planAutoCliSwitch: () => ({ cli: 'claude', providerId: 'claude-provider' }) },
    { planAutoCliSwitch: () => { throw new Error('planner down'); } },
    { planAutoCliSwitch: () => ({ cli: 'codex', providerId: 'codex-line' }),
      availability: { claude: { available: true }, codex: { available: false } } },
  ]) {
    const h = createHarness({ pendingAutoCliSwitch: pendingCodexSwitch, ...overrides });
    h.session.providerSelection = autoPool();
    const before = JSON.stringify(h.session);
    assert.equal(await h.runtime.applyPendingConfiguration('s1', {}, 'resume'), false);
    assert.equal(JSON.stringify(h.session), before);
    assert.equal(h.effects.some(e => e.startsWith('message:') || e.startsWith('mutate:')), false);
  }
});

test('a reservation created during planning cannot fall through to the exhausted original lane', async () => {
  for (const fail of [false, true]) {
    let pending = null;
    const h = createHarness({
      pendingAutoCliSwitch: () => pending,
      planAutoCliSwitch: () => {
        pending = { cli: 'codex', providerId: 'codex-line' };
        if (fail) throw new Error('planner failed after reserving the handoff');
        return null;
      },
    });
    h.session.providerSelection = autoPool();
    assert.equal(await h.runtime.applyPendingConfiguration('s1', {}, 'resume'), false);
    assert.equal(h.session.cli, 'claude');
    assert.ok(pending, 'the host must leave the Rust-owned reservation intact');
  }
});

test('a reserved handoff retains its source state when Rust preparation fails', async () => {
  const h = createHarness({
    pendingAutoCliSwitch: pendingCodexSwitch,
    planAutoCliSwitch: () => ({ cli: 'codex', providerId: 'codex-line' }),
    prepareCliSwitchRoute: async () => { throw new Error('CODEX_SESSION_ROLLOUT_AMBIGUOUS'); },
  });
  h.session.providerSelection = autoPool();
  const before = JSON.stringify(h.session);
  assert.equal(await h.runtime.applyPendingConfiguration('s1', {}, 'resume'), false);
  assert.equal(JSON.stringify(h.session), before);
  assert.equal(h.effects.some(e => e.startsWith('message:') || e.startsWith('mutate:')), false);
});

test('a reserved handoff defers if its prepared configuration changes or the source becomes busy', async () => {
  for (const invalidation of ['configuration', 'busy', 'record']) {
    let release, entered;
    const started = new Promise(resolve => { entered = resolve; });
    const h = createHarness({
      pendingAutoCliSwitch: pendingCodexSwitch,
      planAutoCliSwitch: () => ({ cli: 'codex', providerId: 'codex-line' }),
      prepareCliSwitchRoute: () => new Promise(resolve => { release = resolve; entered(); }),
    });
    h.session.providerSelection = autoPool();
    const first = h.runtime.applyPendingConfiguration('s1', {}, 'resume');
    await started;
    if (invalidation === 'configuration') h.session.label = 'new configuration';
    if (invalidation === 'busy') h.chat.isStreaming = true;
    if (invalidation === 'record') h.records.set('s1', { ...h.session });
    release({ probeHandled: true, nativeSessionExists: false });
    assert.equal(await first, false, invalidation);
    assert.equal(h.records.get('s1').cli, 'claude');
    assert.equal(h.effects.some(e => e.startsWith('message:') || e.startsWith('mutate:')), false);
  }
});

test('a continuation fulfills its reserved handoff while preserving the user choice for the next direct input', async () => {
  const h = reservedRuntimeHarness();
  const pending = { cli: 'opencode', fresh: false,
    profile: { providerSelection: null, provider: 'chosen-manually' } };
  h.session.pendingConfiguration = pending;
  assert.equal(await h.runtime.applyPendingConfiguration('s1', { originContinue: true }), true);
  assert.equal(h.session.cli, 'codex');
  assert.equal(h.session.pendingConfiguration, pending);
  assert.equal(h.autoRuntime.beginTurn({ session: h.session, turnId: 'continuation' }).initial().providerId, 'codex-line');
  assert.equal(await h.runtime.applyPendingConfiguration('s1', { directUserInput: true }), true);
  assert.equal(h.session.cli, 'opencode');
  assert.equal(h.session.provider, 'chosen-manually');
  assert.equal(h.session.providerSelection, null);
  assert.equal(h.session.pendingConfiguration, undefined);
});

test('an unreadable automatic handoff reservation defers instead of assuming the current CLI is safe', async () => {
  const h = createHarness({ pendingAutoCliSwitch: () => { throw new Error('runtime unavailable'); } });
  assert.equal(await h.runtime.applyPendingConfiguration('s1'), false);
  assert.equal(h.session.cli, 'claude');
});

function reservedRuntimeHarness() {
  const { createAutoProviderRuntime } = require('../src/native/binding').autoProviderRuntime;
  const catalog = [
    { id: 'claude-provider', name: 'Claude', appType: 'claude', apiFormat: 'anthropic', compatibleClis: ['claude'] },
    { id: 'codex-line', name: 'Codex', appType: 'codex', apiFormat: 'openai_responses', compatibleClis: ['codex'] },
    { id: 'claude-backup', name: 'Claude backup', appType: 'claude', apiFormat: 'anthropic', compatibleClis: ['claude'] },
  ];
  const state = { targetAvailable: true, preparationFails: false };
  const autoRuntime = createAutoProviderRuntime({
    providers: {
      appTypeForCli: cli => cli,
      appTypesForCli: cli => [cli],
      listProviders: appType => catalog.filter(provider => provider.appType === appType),
      providerSupportsCli: (provider, cli) => provider.compatibleClis.includes(cli),
    },
    priceTable: null,
    now: () => 1_000_000,
    isCliAvailable: cli => cli !== 'codex' || state.targetAvailable,
  });
  const h = createHarness({
    planAutoCliSwitch: args => autoRuntime.planTurn(args),
    pendingAutoCliSwitch: (id, cli) => autoRuntime.pendingCliSwitch(id, cli),
    clearAutoProviderSession: id => autoRuntime.clearSession(id),
    prepareCliSwitchRoute: async () => {
      if (state.preparationFails) throw new Error('temporary preparation failure');
      return { probeHandled: true, nativeSessionExists: null };
    },
  });
  h.session.providerSelection = autoPool();
  const source = autoRuntime.beginTurn({ session: h.session, turnId: 'source' });
  assert.equal(source.initial().providerId, 'claude-provider');
  const reservation = source.prepareHandoff({
    action: 'wait_reset', reason: 'quota_reset_required', delayMs: 60_000,
    error: { category: 'billing_quota', phase: 'before_first_token', partialOutput: false, sideEffects: false },
  }, { providerId: 'claude-provider', replayFence: 'none', visibleOutputObserved: false,
    toolIntentObserved: false, sideEffectObserved: false });
  assert.equal(reservation.cli, 'codex');
  return { ...h, autoRuntime, state, reservation };
}

test('real Rust reservations survive repeated preparation failures and unavailable targets before one successful handoff', async () => {
  const h = reservedRuntimeHarness();
  h.state.preparationFails = true;
  for (let attempt = 0; attempt < 5; attempt += 1) {
    assert.equal(await h.runtime.applyPendingConfiguration('s1', { originContinue: true }, 'resume'), false);
    assert.deepEqual(h.autoRuntime.pendingCliSwitch('s1', 'claude'), h.reservation);
    assert.equal(h.session.cli, 'claude');
  }
  h.state.preparationFails = false;
  h.state.targetAvailable = false;
  assert.equal(await h.runtime.applyPendingConfiguration('s1', { originContinue: true }, 'resume'), false);
  assert.deepEqual(h.autoRuntime.pendingCliSwitch('s1', 'claude'), h.reservation);
  h.state.targetAvailable = true;
  assert.equal(await h.runtime.applyPendingConfiguration('s1', { originContinue: true }, 'resume'), true);
  assert.equal(h.session.cli, 'codex');
  const target = h.autoRuntime.beginTurn({ session: h.session, turnId: 'target' });
  assert.equal(target.initial().providerId, 'codex-line');
  assert.equal(h.autoRuntime.pendingCliSwitch('s1', 'claude'), null, 'the target turn consumes the reservation once');
  assert.equal(h.effects.filter(e => e === 'message:handoff_fixed').length, 1);
});

test('explicit user configuration cancels an old Rust reservation before the next turn gate', async () => {
  for (const action of ['disable-auto', 'disable-cli-switch', 'apply-staged', 'switch-cli', 'keep-cli']) {
    const h = reservedRuntimeHarness();
    if (action === 'disable-auto') {
      h.session.providerSelection = null;
      h.session.provider = 'chosen-manually';
      assert.equal(await h.runtime.applyPendingConfiguration('s1'), true);
    } else if (action === 'disable-cli-switch') {
      h.session.providerSelection = autoPool({ cliSwitch: undefined,
        candidates: [
          { providerId: 'claude-provider', priority: 1 },
          { providerId: 'claude-backup', priority: 2 },
        ] });
      assert.equal(await h.runtime.applyPendingConfiguration('s1'), true);
    } else if (action === 'apply-staged') {
      h.session.pendingConfiguration = { cli: 'claude', fresh: false,
        profile: { providerSelection: null, provider: 'chosen-manually' } };
      assert.equal(await h.runtime.applyPendingConfiguration('s1', { directUserInput: true }), true);
      assert.equal(h.session.provider, 'chosen-manually');
    } else {
      const result = await h.invoke({ body: { cli: action === 'switch-cli' ? 'opencode' : 'claude' } });
      assert.equal(result.statusCode, 200);
      assert.equal(h.session.cli, action === 'switch-cli' ? 'opencode' : 'claude');
    }
    assert.equal(h.autoRuntime.pendingCliSwitch('s1', 'claude'), null, action);
    assert.equal(h.autoRuntime.snapshot('s1'), null, action);
    if (action === 'disable-cli-switch') {
      h.autoRuntime.beginTurn({ session: h.session, turnId: 'single-lane' }).initial();
      const selected = h.autoRuntime.snapshot('s1');
      assert.equal(await h.runtime.applyPendingConfiguration('s1'), true);
      assert.deepEqual(h.autoRuntime.snapshot('s1'), selected, 'a single-lane pool keeps its selected route');
    }
  }
});

// ── 上游最新版比对 + 一键升级 ─────────────────────────────────────────────
// 「有没有新版」是两个独立事实的组合: 本地 `--version` 与上游发布的 latest。
// 这里钉的是两者的边界 —— 谁查不到、谁不该被查、谁只该被提示而不该被自动动。

test('cli/versions compares against the published version and counts the updates', async () => {
  const published = { '@anthropic-ai/claude-code': '2.0.2', '@openai/codex': '0.20.0' };
  const exec = fakeExecFile({ '/bin/claude': 'claude v2.0.1', '/bin/codex': 'codex-cli 0.20.0' });
  const harness = createHarness({
    cliCommands: VERSION_CMDS,
    execFileVersion: exec,
    fetchLatestVersion: async pkg => published[pkg] || null,
    availability: { claude: { available: true }, codex: { available: true } },
  });
  const res = await harness.invokeVersions();
  assert.equal(res.statusCode, 200);
  assert.equal(res.body.versions.claude.latest, '2.0.2');
  assert.equal(res.body.versions.claude.updateSource, 'npm');
  assert.equal(res.body.versions.claude.updateAvailable, true);
  // 同版本不算待更新 —— 否则每次打开页面都在催升级
  assert.equal(res.body.versions.codex.latest, '0.20.0');
  assert.equal(res.body.versions.codex.updateAvailable, false);
  assert.equal(res.body.updateCount, 1);
  assert.match(res.body.latestCheckedAt, /^\d{4}-/);
});

test('cli/versions never claims an update where there is no comparable source', async () => {
  const exec = fakeExecFile({ '/bin/qoderclicn': '1.1.4', '/bin/zcode': '0.16.5' });
  const asked = [];
  const harness = createHarness({
    cliCommands: VERSION_CMDS,
    execFileVersion: exec,
    fetchLatestVersion: async pkg => { asked.push(pkg); return '9.9.9'; },
    availability: { qoder: { available: true }, zcode: { available: true }, kimi: { available: false } },
  });
  const res = await harness.invokeVersions();
  // qoder(curl 脚本装)与 zcode(手动装桌面版)没有可查的发布源: latest 只能是 null,
  // 前端据此显示「无法检测」而不是「已是最新」。
  assert.equal(res.body.versions.qoder.latest, null);
  assert.equal(res.body.versions.qoder.updateSource, null);
  assert.equal(res.body.versions.qoder.updateAvailable, false);
  assert.equal(res.body.versions.zcode.updateAvailable, false);
  assert.equal(res.body.updateCount, 0);
  // 没有 npm 源的、以及压根没装的, 都不该去打网络
  assert.deepEqual(asked, []);
});

test('cli/versions reports inUseCount so the upgrade dialog can name the risk', async () => {
  const exec = fakeExecFile({ '/bin/claude': '2.0.1', '/bin/opencode': '1.18.18' });
  const options = {
    cliCommands: VERSION_CMDS,
    execFileVersion: exec,
    fetchLatestVersion: async () => '2.0.2',
    availability: { claude: { available: true }, opencode: { available: true } },
  };
  // 唯一的活动会话 s1 跑的是 claude -> 只有 claude 被计为「正在使用」
  const busy = await createHarness(options).invokeVersions();
  assert.equal(busy.body.versions.claude.inUseCount, 1);
  assert.equal(busy.body.versions.opencode.inUseCount, 0);
  // 没有任何活动会话时不谎报占用
  const quiet = await createHarness({ ...options, chat: false }).invokeVersions();
  assert.equal(quiet.body.versions.claude.inUseCount, 0);
});

test('cli/versions counts a lane against its family, so one CLI is one row', async () => {
  const exec = fakeExecFile({ '/bin/codex': '0.20.0' });
  // 活动会话跑的是 codex-exp(Codex App Server) —— 但升级换的是家族的 codex 二进制,
  // 所以占用必须记在 codex 上, 否则确认框会说「没有任何会话在用, 随便升」。
  const harness = createHarness({
    cliCommands: VERSION_CMDS,
    execFileVersion: exec,
    availability: { codex: { available: true }, 'codex-exp': { available: true } },
  });
  harness.records.get('s1').cli = 'codex-exp';
  const res = await harness.invokeVersions();
  assert.equal(res.body.versions.codex.inUseCount, 1);
  assert.equal(res.body.versions['codex-exp'], undefined);
});

test('the retired claude-exp id installs and upgrades the live claude artifact', async () => {
  // The old id is still accepted on input, but it names `claude` now: the same
  // lane whose chat engine rides with MultiCC also owns the terminal binary, so
  // there is a real artifact to install/upgrade and the job is recorded as
  // `claude`, never under the retired spelling.
  const makeProc = () => {
    const proc = new EventEmitter();
    proc.stdout = new EventEmitter();
    proc.stderr = new EventEmitter();
    proc.kill = () => {};
    return proc;
  };
  const options = {
    spawnProcess: makeProc,
    cliCommands: { claude: '/usr/local/bin/claude' },
    availability: { claude: { available: false } },
  };
  const installed = await createHarness(options).invokeInstall('claude-exp');
  assert.equal(installed.statusCode, 202);
  assert.equal(installed.body.cli, 'claude');
  const upgraded = await createHarness(options).invokeUpgrade('claude-exp');
  assert.equal(upgraded.statusCode, 202);
  assert.equal(upgraded.body.cli, 'claude');
});

test('upgrade runs the official command even though the cli is already installed', async () => {
  let proc = null;
  const fakeSpawn = () => {
    proc = new EventEmitter();
    proc.stdout = new EventEmitter();
    proc.stderr = new EventEmitter();
    proc.kill = () => {};
    return proc;
  };
  const harness = createHarness({
    spawnProcess: fakeSpawn,
    // 钉住一个非 native 的路径: 真机解析(默认)在这台机器上会命中 native 安装,
    // 而这条用例断言的是 npm 形态下的官方命令。
    cliCommands: { claude: '/usr/local/bin/claude' },
    // claude 是可用的 -> /install 会短路, /upgrade 不能短路
    availability: { claude: { available: true } },
  });
  const install = await harness.invokeInstall('claude');
  assert.equal(install.statusCode, 200);
  assert.equal(install.body.alreadyInstalled, true);

  const res = await harness.invokeUpgrade('claude');
  assert.equal(res.statusCode, 202);
  assert.equal(res.body.ok, true);
  assert.equal(res.body.cli, 'claude');
  assert.equal(res.body.command, 'npm install -g @anthropic-ai/claude-code');
  assert.ok(proc, '升级必须真的起了安装进程');

  const status = await harness.invokeStatus(res.body.jobId);
  assert.equal(status.body.job.status, 'running');
});

test('upgrade of a native-installer claude runs its own updater, not npm', async () => {
  // 复刻真机布局: ~/.local/bin/claude 是指向 versions/<ver> 真身的软链。
  // 这正是「npm 升级升错地方」的形态 —— 升级必须作用到 multicc 派生的那个二进制。
  const os = require('node:os');
  const home = fs.mkdtempSync(path.join(os.tmpdir(), 'claude-native-'));
  const versionsDir = path.join(home, '.local', 'share', 'claude', 'versions');
  fs.mkdirSync(versionsDir, { recursive: true });
  const realBin = path.join(versionsDir, '2.1.285');
  fs.writeFileSync(realBin, '#!/bin/sh\n');
  fs.mkdirSync(path.join(home, '.local', 'bin'), { recursive: true });
  const shim = path.join(home, '.local', 'bin', 'claude');
  fs.symlinkSync(realBin, shim);

  let brewProbed = false;
  let proc = null;
  const fakeSpawn = () => {
    proc = new EventEmitter();
    proc.stdout = new EventEmitter();
    proc.stderr = new EventEmitter();
    proc.kill = () => {};
    return proc;
  };
  const harness = createHarness({
    spawnProcess: fakeSpawn,
    cliCommands: { claude: shim },
    homebrewOwnerOf: () => { brewProbed = true; return null; },
    availability: { claude: { available: true } },
  });
  const res = await harness.invokeUpgrade('claude');
  assert.equal(res.statusCode, 202);
  assert.equal(res.body.command, `'${shim}' update`);
  assert.equal(brewProbed, false, 'native 安装不归 Homebrew 管, 不该探测 brew 归属');
  assert.ok(proc, '升级必须真的起了安装进程');
  fs.rmSync(home, { recursive: true, force: true });
});

test('原生升级命令把路径中的空格、单引号和 shell 展开符保留为字面量', async () => {
  // 有意修正旧双引号拼接：动态路径必须使用 POSIX 单引号转义。
  // spawn 完全注入，不执行安装命令，也不触碰该路径或真实用户目录。
  const cmd = "/fixture/space ' $(ignored) `ignored`/.local/bin/claude";
  const command = "'/fixture/space '\\'' $(ignored) `ignored`/.local/bin/claude' update";
  const child = new EventEmitter();
  child.stdout = new EventEmitter();
  child.stderr = new EventEmitter();
  child.kill = () => {};
  const calls = [];
  const h = createHarness({
    cliCommands: { claude: cmd },
    availability: { claude: { available: true } },
    spawnProcess: (file, args) => { calls.push({ file, args }); return child; },
  });
  try {
    const result = await h.invokeUpgrade('claude');
    assert.equal(result.statusCode, 202);
    assert.equal(result.body.command, command);
    assert.deepEqual(calls, [{ file: 'bash', args: ['-c', command] }]);
  } finally {
    child.emit('exit', 1, null);
  }
});

test('upgrade treats legacy ~/.claude/local and dangling shim as native installs', async () => {
  const os = require('node:os');
  const home = fs.mkdtempSync(path.join(os.tmpdir(), 'claude-legacy-'));
  for (const cmd of [
    path.join(home, '.claude', 'local', 'claude'),       // 旧版 native 安装器
    path.join(home, '.local', 'bin', 'claude'),          // 官方 shim(realpath 失败兜底)
  ]) {
    // 两个路径都不存在于磁盘: 靠 cmd 字面标记识别, realpath 抛错也不误判成 npm。
    const harness = createHarness({
      spawnProcess: () => {
        const ee = new EventEmitter();
        ee.stdout = new EventEmitter();
        ee.stderr = new EventEmitter();
        ee.kill = () => {};
        return ee;
      },
      cliCommands: { claude: cmd },
      availability: { claude: { available: true } },
    });
    const res = await harness.invokeUpgrade('claude');
    assert.equal(res.statusCode, 202);
    assert.equal(res.body.command, `'${cmd}' update`);
  }
  fs.rmSync(home, { recursive: true, force: true });
});

test('upgrade of the official ~/.opencode/bin install runs the binary itself, not npm', async () => {
  // 复刻真机布局: resolveOpencode 的第一候选 ~/.opencode/bin/opencode(官方 curl 安装)。
  // 这正是「npm 全局装到 /opt/homebrew、永远升不到这份」的形态 —— 升级必须作用到
  // multicc 派生的那个二进制本身, 所以命令应是它自带的 `opencode upgrade`。
  const os = require('node:os');
  const home = fs.mkdtempSync(path.join(os.tmpdir(), 'opencode-native-'));
  const bin = path.join(home, '.opencode', 'bin');
  fs.mkdirSync(bin, { recursive: true });
  const stub = path.join(bin, 'opencode');
  fs.writeFileSync(stub, '#!/bin/sh\n');

  let brewProbed = false;
  let proc = null;
  const fakeSpawn = () => {
    proc = new EventEmitter();
    proc.stdout = new EventEmitter();
    proc.stderr = new EventEmitter();
    proc.kill = () => {};
    return proc;
  };
  const harness = createHarness({
    spawnProcess: fakeSpawn,
    cliCommands: { opencode: stub },
    homebrewOwnerOf: () => { brewProbed = true; return null; },
    availability: { opencode: { available: true } },
  });
  const res = await harness.invokeUpgrade('opencode');
  assert.equal(res.statusCode, 202);
  assert.equal(res.body.command, `'${stub}' upgrade`);
  assert.equal(brewProbed, false, '官方安装不归 Homebrew 管, 不该探测 brew 归属');
  assert.ok(proc, '升级必须真的起了安装进程');
  fs.rmSync(home, { recursive: true, force: true });
});

test('upgrade of a Homebrew-owned opencode still goes through the npm takeover', async () => {
  // 与 native 的判定互斥: 派生二进制在 Cellar 时不该命中 `opencode upgrade`,
  // 而应走 homebrew-takeover(brew uninstall && npm install -g)。
  const os = require('node:os');
  const brewBin = '/opt/homebrew/bin/opencode';
  const harness = createHarness({
    spawnProcess: () => {
      const ee = new EventEmitter();
      ee.stdout = new EventEmitter();
      ee.stderr = new EventEmitter();
      ee.kill = () => {};
      return ee;
    },
    cliCommands: { opencode: brewBin },
    homebrewOwnerOf: (cmd) => cmd === brewBin ? { kind: 'formula', name: 'opencode', path: brewBin } : null,
    availability: { opencode: { available: true } },
  });
  const res = await harness.invokeUpgrade('opencode');
  assert.equal(res.statusCode, 202);
  assert.equal(res.body.command, 'brew uninstall --formula opencode && npm install -g opencode-ai');
});

test('upgrade refuses unsupported clis and manual-only installs', async () => {
  const harness = createHarness();
  const unknown = await harness.invokeUpgrade('nope');
  assert.equal(unknown.statusCode, 400);
  assert.equal(unknown.body.ok, false);
  const manual = await harness.invokeUpgrade('zcode');
  assert.equal(manual.statusCode, 400);
  assert.equal(manual.body.manual, true);
  assert.match(manual.body.error, /ZCode/);
});

test('upgrade returns 409 while a job for the same cli is still running', async () => {
  const fakeSpawn = () => {
    const ee = new EventEmitter();
    ee.stdout = new EventEmitter();
    ee.stderr = new EventEmitter();
    ee.kill = () => {};
    return ee;
  };
  const harness = createHarness({ spawnProcess: fakeSpawn });
  const first = await harness.invokeUpgrade('claude');
  assert.equal(first.statusCode, 202);
  const second = await harness.invokeUpgrade('claude');
  assert.equal(second.statusCode, 409);
  assert.equal(second.body.running, true);
  assert.equal(second.body.jobId, first.body.jobId);
});

test('a successful upgrade invalidates both caches so the badge clears on the next read', async () => {
  let proc = null;
  const fakeSpawn = () => {
    proc = new EventEmitter();
    proc.stdout = new EventEmitter();
    proc.stderr = new EventEmitter();
    proc.kill = () => {};
    return proc;
  };
  let installed = 'claude v2.0.1';
  const exec = (cmd, args, _options, cb) => cb(null, installed, '');
  const harness = createHarness({
    spawnProcess: fakeSpawn,
    cliCommands: { claude: '/bin/claude' },
    execFileVersion: exec,
    fetchLatestVersion: async () => '2.0.2',
    availability: { claude: { available: true } },
  });

  const before = await harness.invokeVersions();
  assert.equal(before.body.versions.claude.version, '2.0.1');
  assert.equal(before.body.updateCount, 1);

  const started = await harness.invokeUpgrade('claude');
  assert.equal(started.statusCode, 202);
  installed = 'claude v2.0.2'; // 升级把二进制真的换掉了
  proc.emit('exit', 0, null);
  await new Promise(resolve => setImmediate(resolve));

  const after = await harness.invokeVersions();
  assert.equal(after.body.cached, false, '升级成功后必须重探, 而不是回放旧缓存');
  assert.equal(after.body.versions.claude.version, '2.0.2');
  assert.equal(after.body.versions.claude.updateAvailable, false);
  assert.equal(after.body.updateCount, 0);
});

// 只要升级命令跑起来, 就必须和「看到最新版的那个源」用同一个源: 官方源不可达时
// 检测走的是兜底镜像, 安装却去打官方源, 就是「有新版可升级但升级永远失败」。
test('the install job installs from the registry that answered the version probe', async () => {
  const spawns = [];
  const fakeSpawn = (cmd, args, options) => {
    const ee = new EventEmitter();
    ee.stdout = new EventEmitter();
    ee.stderr = new EventEmitter();
    ee.kill = () => {};
    spawns.push({ cmd, args, env: options && options.env });
    return ee;
  };
  const harness = createHarness({
    spawnProcess: fakeSpawn,
    cliCommands: { claude: '/bin/claude' },
    execFileVersion: (cmd, args, _options, cb) => cb(null, 'claude v2.0.1', ''),
    fetchLatestVersionWithSource: async () => ({ version: '2.0.2', registry: 'https://registry.npmmirror.com/' }),
    availability: { claude: { available: true } },
  });
  const versions = await harness.invokeVersions();
  assert.equal(versions.body.versions.claude.latestRegistry, 'https://registry.npmmirror.com/');
  assert.equal(versions.body.latestRegistries.claude, 'https://registry.npmmirror.com/');

  const started = await harness.invokeUpgrade('claude');
  assert.equal(started.statusCode, 202);
  assert.equal(spawns.length, 1);
  assert.equal(spawns[0].env.npm_config_registry, 'https://registry.npmmirror.com/');
  assert.match(spawns[0].args.join(' '), /npm install -g @anthropic-ai\/claude-code/);

  // 上游查不到最新版时不许瞎指定源, 让 npm 自己按用户配置决定
  const quiet = createHarness({
    spawnProcess: fakeSpawn,
    cliCommands: { claude: '/bin/claude' },
    execFileVersion: (cmd, args, _options, cb) => cb(null, 'claude v2.0.1', ''),
    fetchLatestVersion: async () => null,
    availability: { claude: { available: true } },
  });
  await quiet.invokeVersions();
  await quiet.invokeUpgrade('claude');
  assert.equal(spawns.length, 2);
  assert.equal(spawns[1].env.npm_config_registry, undefined);
});

// 「命令成功」≠「multicc 派生的那个二进制升级了」。同一台机器上 claude 既有原生安装
// (multicc 优先派生的那个)又有 npm 全局安装时, npm 装完新版本, 派生路径纹丝不动 ——
// 不查这一下, 用户看到的就是一个永远消不掉的「可升级」角标。
test('an upgrade that leaves the spawned binary untouched is reported as failed, with a way out', async () => {
  let proc = null;
  const fakeSpawn = () => {
    proc = new EventEmitter();
    proc.stdout = new EventEmitter();
    proc.stderr = new EventEmitter();
    proc.kill = () => {};
    return proc;
  };
  const harness = createHarness({
    spawnProcess: fakeSpawn,
    cliCommands: { claude: '/bin/claude' },
    // 无论命令跑多少次, 被派生的那个二进制始终是 2.0.1(新版装到了别的位置)
    execFileVersion: (cmd, args, _options, cb) => cb(null, 'claude v2.0.1', ''),
    fetchLatestVersion: async () => '2.0.2',
    availability: { claude: { available: true } },
  });
  const before = await harness.invokeVersions();
  assert.equal(before.body.versions.claude.updateAvailable, true);

  const started = await harness.invokeUpgrade('claude');
  assert.equal(started.statusCode, 202);
  proc.stdout.emit('data', 'changed 1 package in 2s\n');
  proc.emit('exit', 0, null);
  for (let i = 0; i < 6; i += 1) await new Promise(resolve => setImmediate(resolve));

  const status = await harness.invokeStatus(started.body.jobId);
  assert.equal(status.body.job.status, 'error', '派生二进制没变就不能报成功');
  assert.match(status.body.job.error, /2\.0\.1/);
  assert.match(status.body.job.hint, /CLAUDE_CMD/);
  assert.match(status.body.job.hint, /\/bin\/claude/);

  // 命令把派生二进制真的换掉时, 仍然是 done, 且不误报
  let installed = 'claude v2.0.1';
  let proc2 = null;
  const harness2 = createHarness({
    spawnProcess: () => {
      proc2 = new EventEmitter();
      proc2.stdout = new EventEmitter();
      proc2.stderr = new EventEmitter();
      proc2.kill = () => {};
      return proc2;
    },
    cliCommands: { claude: '/bin/claude' },
    execFileVersion: (cmd, args, _options, cb) => cb(null, installed, ''),
    fetchLatestVersion: async () => '2.0.2',
    availability: { claude: { available: true } },
  });
  await harness2.invokeVersions();
  const second = await harness2.invokeUpgrade('claude');
  installed = 'claude v2.0.2';
  proc2.emit('exit', 0, null);
  for (let i = 0; i < 6; i += 1) await new Promise(resolve => setImmediate(resolve));
  const secondStatus = await harness2.invokeStatus(second.body.jobId);
  assert.equal(secondStatus.body.job.status, 'done');
  assert.equal(secondStatus.body.job.hint, null);
});

// codex 与 codex-exp 派生同一个二进制、跑同一条 npm install: 并发跑会让 npm 自己踩
// 自己的全局目录, 所以串行键是「安装目标」而不是 CLI 名。不同目标仍然可以并行。
test('install jobs serialize by install target, and different targets run in parallel', async () => {
  const spawned = [];
  const fakeSpawn = (cmd, args) => {
    const ee = new EventEmitter();
    ee.stdout = new EventEmitter();
    ee.stderr = new EventEmitter();
    ee.kill = () => {};
    spawned.push(args.join(' '));
    return ee;
  };
  const harness = createHarness({
    spawnProcess: fakeSpawn,
    availability: { codex: { available: false }, opencode: { available: false }, dsh: { available: false } },
  });
  const first = await harness.invokeUpgrade('codex');
  assert.equal(first.statusCode, 202);
  // 同一条命令 -> 409, 并说清是另一个 CLI 占着
  const twin = await harness.invokeUpgrade('codex-exp');
  assert.equal(twin.statusCode, 409);
  assert.equal(twin.body.running, true);
  assert.equal(twin.body.jobId, first.body.jobId);
  assert.match(twin.body.error, /codex/);
  // 不同目标 -> 允许并行(用户抱怨的「升级按钮一次只能点一个」)
  const other = await harness.invokeUpgrade('opencode');
  assert.equal(other.statusCode, 202);
  const third = await harness.invokeUpgrade('dsh');
  assert.equal(third.statusCode, 202);
  assert.equal(spawned.length, 3);
  // 三个任务各自独立可查
  for (const jobId of [first.body.jobId, other.body.jobId, third.body.jobId]) {
    const status = await harness.invokeStatus(jobId);
    assert.equal(status.body.job.status, 'running');
  }
});

// Homebrew 装的 CLI 不去兼容: 同一条命令里先 brew uninstall, 再 npm 装, 此后 bin 归 npm。
test('upgrade of a Homebrew-owned binary uninstalls it before the npm install', async () => {
  const spawns = [];
  const fakeSpawn = (cmd, args) => {
    const ee = new EventEmitter();
    ee.stdout = new EventEmitter();
    ee.stderr = new EventEmitter();
    ee.kill = () => {};
    spawns.push(args.join(' '));
    return ee;
  };
  const seen = [];
  const harness = createHarness({
    spawnProcess: fakeSpawn,
    cliCommands: { claude: '/opt/homebrew/bin/claude', codex: '/opt/homebrew/bin/codex' },
    homebrewOwnerOf: (cmd) => {
      seen.push(cmd);
      return cmd === '/opt/homebrew/bin/claude' ? { kind: 'formula', name: 'claude-code', path: cmd } : null;
    },
    availability: { claude: { available: true }, codex: { available: true } },
  });
  const res = await harness.invokeUpgrade('claude');
  assert.equal(res.statusCode, 202);
  assert.equal(res.body.command, 'brew uninstall --formula claude-code && npm install -g @anthropic-ai/claude-code');
  assert.equal(spawns[0], '-c brew uninstall --formula claude-code && npm install -g @anthropic-ai/claude-code');
  assert.deepEqual(seen, ['/opt/homebrew/bin/claude']);

  // 不归 brew 管的照旧只跑安装命令本身。codex 走 curl 车道, 所以这里同时证明了
  // 「非 npm 渠道不接管」(takeoverCommand 的门槛是 isNpmGlobalInstall)。
  const plain = await harness.invokeUpgrade('codex');
  assert.equal(plain.body.command, 'curl -fsSL https://chatgpt.com/codex/install.sh | sh');
});

// 官方安装脚本里有两个交互 prompt(卸掉旧 npm 版 / 现在启动 codex 吗)。无 TTY 时
// prompt_yes_no 恰好默认答「否」, 但那是巧合; 显式注入 CODEX_NON_INTERACTIVE 才是
// 契约 —— 尤其第二个若答「是」会拉起 codex TUI, 直接吊死 install job。
test('codex install job declares non-interactive env; npm lanes are untouched', async () => {
  const calls = [];
  const fakeSpawn = (cmd, args, opts) => {
    const ee = new EventEmitter();
    ee.stdout = new EventEmitter();
    ee.stderr = new EventEmitter();
    ee.kill = () => {};
    // args 形如 ['-c', '<shell command>'], 取第二个才是真正跑的那条命令
    calls.push({ cmd, command: args[1], env: (opts && opts.env) || {} });
    return ee;
  };
  const harness = createHarness({
    spawnProcess: fakeSpawn,
    // 钉住 npm 形态的 claude: 真机解析在这台机器上命中 native 安装, 命令会变成
    // `claude update`, 而这条用例断言的是 npm 车道不受 CODEX_NON_INTERACTIVE 波及。
    cliCommands: { claude: '/usr/local/bin/claude' },
  });

  await harness.invokeUpgrade('codex');
  // codex-exp 与 codex 派生同一个二进制、跑同一条命令: 必须仍被判成同一个安装目标,
  // 否则两条 curl 会同时抢安装脚本的 install.lock 与 current 软链。现在两条车道先
  // 落到同一个家族(= 同一个 spec 条目), 所以这条守卫比逐字符比 command 更硬。
  const twin = await harness.invokeUpgrade('codex-exp');
  assert.equal(twin.statusCode, 409);
  assert.equal(twin.body.running, true);

  const claude = await harness.invokeUpgrade('claude');
  assert.equal(claude.statusCode, 202);

  assert.equal(calls.length, 2);
  assert.equal(calls[0].cmd, 'bash');
  assert.match(calls[0].command, /chatgpt\.com\/codex\/install\.sh/);
  assert.equal(calls[0].env.CODEX_NON_INTERACTIVE, '1');
  // npm 车道不该被这层 injection 波及
  assert.equal(calls[1].env.CODEX_NON_INTERACTIVE, undefined);
  assert.equal(calls[1].command, 'npm install -g @anthropic-ai/claude-code');
});

test('homebrew owner detection follows the real path and refuses unsafe names', () => {
  const { homebrewOwnerOf, takeoverCommand } = require('../src/native/binding').cliTools.homebrewTakeover;
  const links = {
    '/opt/homebrew/bin/gemini': '/opt/homebrew/Cellar/gemini-cli/0.29.5/bin/gemini',
    '/opt/homebrew/bin/codex': '/opt/homebrew/Caskroom/codex/0.40.0/codex-aarch64-apple-darwin',
    '/opt/homebrew/bin/npmcli': '/opt/homebrew/lib/node_modules/npmcli/bin/cli.js',
    '/opt/homebrew/bin/evil': '/opt/homebrew/Cellar/a;rm -rf ~/1/bin/evil',
    '/opt/homebrew/Cellar/node/26.8.1/bin/node': '/opt/homebrew/Cellar/node/26.8.1/bin/node',
    '/opt/homebrew/bin/node22': '/opt/homebrew/Cellar/node@22/22.1.0/bin/node',
  };
  const realpath = (p) => { if (!links[p]) throw new Error('ENOENT'); return links[p]; };
  assert.deepEqual(homebrewOwnerOf('/opt/homebrew/bin/gemini', { realpath }),
    { kind: 'formula', name: 'gemini-cli', path: '/opt/homebrew/bin/gemini' });
  assert.equal(homebrewOwnerOf('/opt/homebrew/bin/codex', { realpath }).kind, 'cask');
  assert.equal(homebrewOwnerOf('/opt/homebrew/bin/npmcli', { realpath }), null);
  assert.equal(homebrewOwnerOf('/opt/homebrew/bin/evil', { realpath }), null);
  assert.equal(homebrewOwnerOf('/opt/homebrew/bin/missing', { realpath }), null);
  // 运行时(node/npm)永远不卸
  assert.equal(homebrewOwnerOf('/opt/homebrew/Cellar/node/26.8.1/bin/node', { realpath }), null);
  assert.equal(homebrewOwnerOf('/opt/homebrew/bin/node22', { realpath }), null);
  assert.equal(homebrewOwnerOf(null, { realpath }), null);

  const owner = { kind: 'cask', name: 'codex' };
  assert.equal(takeoverCommand(owner, 'npm install -g @openai/codex'),
    'brew uninstall --cask codex && npm install -g @openai/codex');
  // 非 npm 渠道(curl 安装脚本)不接管
  assert.equal(takeoverCommand(owner, 'curl -fsSL https://qoder.cn/install | bash'),
    'curl -fsSL https://qoder.cn/install | bash');
});

test('homebrew takeover keeps the runtime protected even behind an unrelated formula', () => {
  const { homebrewOwnerOf } = require('../src/native/binding').cliTools.homebrewTakeover;
  assert.equal(homebrewOwnerOf('/opt/homebrew/bin/node', {
    realpath: () => '/opt/homebrew/Cellar/custom-cli/1/bin/node',
  }), null);
  let calls = 0;
  const realpath = () => { calls += 1; throw new Error('unexpected read'); };
  assert.equal(homebrewOwnerOf('./cli', { realpath }), null);
  assert.equal(homebrewOwnerOf('', { realpath }), null);
  assert.equal(calls, 0);
});

test('homebrew command bridging preserves UTF-16 and leaves unsupported commands untouched', () => {
  const { takeoverCommand, isNpmGlobalInstall } = require('../src/native/binding').cliTools.homebrewTakeover;
  const owner = { kind: 'formula', name: 'cli' };
  const command = '\ufeffnpm\tinstall -g cli \ud800';
  assert.equal(takeoverCommand(owner, command), `brew uninstall --formula cli && ${command}`);
  assert.equal(isNpmGlobalInstall('npm install -g'), false);
  assert.equal(isNpmGlobalInstall('\u0085npm install -g cli'), false);
  const untouched = { toString: () => 'curl install' };
  assert.equal(takeoverCommand(owner, untouched), untouched);
});

// ── *_CMD 钉住派生路径: 归因 + 预检 + 「改用新版」────────────────────────────
function pinHarness(extra = {}) {
  const os = require('node:os');
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-pin-'));
  const envFile = path.join(dir, '.env');
  fs.writeFileSync(envFile, 'FOO=1\nCODEX_CMD=/bin/codex\nBAR=2\n');
  const env = { CODEX_CMD: '/bin/codex' };
  const procs = [];
  const harness = createHarness({
    env, envFile,
    spawnProcess: () => {
      const proc = new EventEmitter();
      proc.stdout = new EventEmitter(); proc.stderr = new EventEmitter(); proc.kill = () => {};
      procs.push(proc);
      return proc;
    },
    cliCommands: { codex: '/bin/codex' },
    execFileVersion: (cmd, args, _o, cb) => cb(null, 'codex-cli 0.160.0', ''),
    fetchLatestVersion: async () => '0.162.1',
    availability: { codex: { available: true } },
    ...extra,
  });
  return { harness, env, envFile, procs };
}

test('versions reports a pinned *_CMD so the panel can warn before upgrading', async () => {
  const { harness } = pinHarness();
  const res = await harness.invokeVersions();
  assert.deepEqual(res.body.versions.codex.pinned, { env: 'CODEX_CMD', path: '/bin/codex' });
});

test('a *_CMD pin on the official native install is harmless, so versions does not report it as pinned', async () => {
  const native = path.join(os.homedir(), '.local', 'bin', 'claude');
  const harness = createHarness({
    env: { CLAUDE_CMD: native },
    cliCommands: { claude: native },
    execFileVersion: (cmd, args, _o, cb) => cb(null, '2.1.296 (Claude Code)', ''),
    fetchLatestVersion: async () => '2.1.299',
    availability: { claude: { available: true } },
  });
  const res = await harness.invokeVersions();
  assert.equal(res.body.versions.claude.pinned, null);
  assert.equal(res.body.versions.claude.updateAvailable, true);
});

test('an upgrade that lands elsewhere is attributed to the pin, not to a failed install', async () => {
  const { harness, procs } = pinHarness();
  await harness.invokeVersions();
  const started = await harness.invokeUpgrade('codex');
  procs[0].emit('exit', 0, null);
  for (let i = 0; i < 6; i += 1) await new Promise(resolve => setImmediate(resolve));
  const job = (await harness.invokeStatus(started.body.jobId)).body.job;
  assert.equal(job.status, 'error');
  assert.equal(job.errorCode, 'pinned_target');
  assert.equal(job.pinnedEnv, 'CODEX_CMD');
  assert.match(job.hint, /不要删除被固定的旧安装/);
});

test('unpin comments out the *_CMD line, keeps the old value, and drops it from the live env', async () => {
  const { harness, env, envFile } = pinHarness();
  const res = await harness.invokeUnpin('codex');
  assert.equal(res.statusCode, 200);
  assert.equal(res.body.env, 'CODEX_CMD');
  assert.equal(res.body.previous, '/bin/codex');
  const lines = fs.readFileSync(envFile, 'utf8').split('\n');
  assert.equal(lines[0], 'FOO=1');
  assert.match(lines[1], /^# CODEX_CMD=\/bin\/codex {2}# unpinned by multicc /);
  assert.equal(lines[2], 'BAR=2');
  assert.equal(env.CODEX_CMD, undefined);
  const again = await harness.invokeUnpin('codex');
  assert.equal(again.statusCode, 409);
  assert.equal(again.body.code, 'not_pinned');
});

test('unpin refuses when the pin does not live in the .env file, and rejects unknown clis', async () => {
  const { harness, envFile } = pinHarness();
  fs.writeFileSync(envFile, 'FOO=1\n');
  const res = await harness.invokeUnpin('codex');
  assert.equal(res.statusCode, 409);
  assert.equal(res.body.code, 'pin_not_in_env_file');
  assert.equal((await harness.invokeUnpin('nope')).statusCode, 400);
});

test('取消路径固定写入失败时保留原文件和内存环境，随后可以重试', async t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-cli-unpin-failure-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const envFile = path.join(dir, 'isolated.env');
  const original = 'FOO=1\r\nCODEX_CMD=/fixture/codex\r\nBAR=2\r\n';
  fs.writeFileSync(envFile, original);
  const env = { CODEX_CMD: '/fixture/codex' };
  const h = createHarness({ env, envFile });
  const rename = fs.renameSync;
  let rejected = false;
  const mockedRename = t.mock.method(fs, 'renameSync', function (source, destination) {
    if (destination === envFile) {
      rejected = true;
      throw Object.assign(new Error('隔离测试拒绝原子替换'), { code: 'EACCES' });
    }
    return rename.call(this, source, destination);
  });
  try {
    const failed = await h.invokeUnpin('codex');
    assert.equal(rejected, true, '故障发生在目标文件的原子替换边界');
    assert.equal(failed.statusCode, 500);
    assert.equal(failed.body.code, 'env_write_failed');
    assert.equal(fs.readFileSync(envFile, 'utf8'), original);
    assert.equal(env.CODEX_CMD, '/fixture/codex');
    assert.deepEqual(fs.readdirSync(dir), ['isolated.env'], '失败后的临时文件已清理');
  } finally {
    mockedRename.mock.restore();
  }
  const retried = await h.invokeUnpin('codex');
  assert.equal(retried.statusCode, 200);
  assert.equal(env.CODEX_CMD, undefined);
  assert.match(fs.readFileSync(envFile, 'utf8'), /^FOO=1\r\n# CODEX_CMD=\/fixture\/codex/);
});

test('安装等待统一代理并将代理传给实际子进程', async () => {
  let resolveProxy;
  let childEnv;
  const child = new EventEmitter();
  child.kill = () => {};
  const harness = createHarness({
    availability: { codex: { available: false } },
    getChildProxyEnv: env => new Promise(resolve => { resolveProxy = () => resolve({ ...env, https_proxy: 'http://proxy.test:8080', no_proxy: 'localhost,127.0.0.1' }); }),
    spawnProcess: (_cmd, _args, options) => { childEnv = options.env; return child; },
  });
  const pending = harness.invokeInstall('codex');
  assert.equal(childEnv, undefined);
  assert.equal((await harness.invokeInstall('codex')).statusCode, 409);
  resolveProxy();
  const res = await pending;
  assert.equal(res.statusCode, 202);
  assert.equal(childEnv.https_proxy, 'http://proxy.test:8080');
  assert.equal(childEnv.no_proxy, 'localhost,127.0.0.1');
  child.emit('exit', 1);
});

test('安装代理准备失败不派生直连子进程', async () => {
  let spawned = false;
  const harness = createHarness({
    availability: { codex: { available: false } },
    getChildProxyEnv: async () => { throw new Error('proxy discovery failed'); },
    spawnProcess: () => { spawned = true; },
  });
  const response = await harness.invokeInstall('codex');
  const status = await harness.invokeStatus(response.body.jobId);
  assert.equal(status.body.job.status, 'error');
  assert.match(status.body.job.error, /proxy discovery failed/);
  assert.equal(spawned, false);
});

test('a turn after a CLI switch waits until the old resident process has exited', async () => {
  const { stageConfiguration } = require('./helpers/native-session-pending-configuration');
  const h = createHarness();
  stageConfiguration(h.session, { ...h.session, cli: 'codex' });
  assert.equal(await h.runtime.applyPendingConfiguration('s1'), true);
  assert.equal(h.session.cli, 'codex');
  const close = h.effects.indexOf('stream-close:s1'), settle = h.effects.indexOf('stream-settle:s1');
  assert.ok(close >= 0 && settle > close, 'the old process is closed, then its exit is awaited');
});

test('an unconfirmed exit of the old CLI process defers the turn instead of failing it', async () => {
  const { stageConfiguration } = require('./helpers/native-session-pending-configuration');
  const busy = Object.assign(new Error('process exit unconfirmed'), { code: 'workspace_busy' });
  const h = createHarness({ settleError: busy });
  stageConfiguration(h.session, { ...h.session, cli: 'codex' });
  assert.equal(await h.runtime.applyPendingConfiguration('s1'), false);
  assert.equal(h.session.cli, 'codex', 'the switch itself is applied; only the turn waits');
  assert.equal(h.session.pendingConfiguration, undefined);
});

test('线路准备与冻结入口保留返回值、输入展开顺序和失败边界', async () => {
  const current = require('../src/native/binding');
  const old = require('./helpers/frozen-file-batch7/switch-preparation');
  for (const method of ['prepareCliSwitchRoute','synchronizeCodexProfileRoute']) {
    async function trace(api) {
      const log = [], error = new Error('host getter');
      const v = { get cli() { log.push('cli'); return 'claude'; }, get homeDir() { log.push('homeDir'); throw error; } };
      try { await api[method](v); } catch (e) { assert.equal(e,error); }
      try { return [log, await api[method]({ cli:'claude', homeDir:'/unused' })]; }
      catch (e) { return [log,e.code,e.message,e.status,e.safe]; }
    }
    assert.deepEqual(await trace(current), await trace(old));
  }
});

test('Homebrew 归属与接管命令保留冻结版的路径和对象语义', () => {
  const current = require('../src/native/binding').cliTools.homebrewTakeover;
  const previous = require('./helpers/frozen-file-batch8/homebrew-takeover');
  for (const cmd of ['', 'not-in-test-path', './bin/tool', '/opt/homebrew/bin/tool']) {
    for (const target of ['', '/opt/homebrew/Cellar/tool/1/bin/tool', '/tmp/tool']) {
      const options = { envPath: '', realpath: () => target };
      assert.deepEqual(current.homebrewOwnerOf(cmd, options), previous.homebrewOwnerOf(cmd, options));
    }
  }
  for (const command of ['npm i -g tool', 'npm install -g tool', 'brew install tool', { toString: () => 'local' }]) {
    const owner = { kind: 'formula', name: 'tool' };
    assert.equal(current.takeoverCommand(owner, command), previous.takeoverCommand(owner, command));
  }
});

test('CLI tools Rust 宿主与独立冻结版保持挂载、缓存、互斥和回滚语义', async t => {
  const current = require('../src/native/binding').cliTools;
  const frozen = require('./helpers/frozen-batch35-platform/load').loadFile(require.resolve('./helpers/frozen-batch34/tools-host'));
  assert.deepEqual(current.OFFICIAL_INSTALL_SPECS, frozen.OFFICIAL_INSTALL_SPECS);
  assert.ok(Object.isFrozen(current.OFFICIAL_INSTALL_SPECS));
  for (const spec of Object.values(current.OFFICIAL_INSTALL_SPECS)) assert.ok(Object.isFrozen(spec));
  async function trace(api) {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-tools-b34-'));
    t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
    const envFile = path.join(dir, '.env');
    const original = 'OTHER=1\r\nCODEX_CMD=/fixture/codex\r\nCODEX_CMD=/second\r\n';
    fs.writeFileSync(envFile, original);
    const env = { CODEX_CMD: '/fixture/codex' };
    const effects = [], routes = new Map(), jobs = [], children = [];
    let releaseProxy, proxyFails = false, spawnFails = false;
    const apiHost = api.createCliToolsHost({
      supportedClis: ['claude', 'codex', 'codex-exp'],
      records: { values: () => [null, { id: 's', cli: 'codex' }] },
      chatSessions: new Map([['s', {}]]),
      hasLiveBackgroundTasks: () => { throw new Error('must short circuit'); },
      clock: () => 1000, envFile, env,
      cliCommands: { claude: '/fixture/claude', codex: '/fixture/codex', 'codex-exp': '/fixture/codex' },
      cliAvailabilitySummary: () => ({ codex: { available: true }, claude: { available: true } }),
      refreshCliEnvironment: async opts => { effects.push(['refresh', opts || null]); },
      homebrewOwnerOf: () => null,
      bundledClaudeCodeVersion: null,
      execFileVersion(cmd, args, opts, done) {
        effects.push(['probe', cmd, args, opts.maxBuffer]);
        done(null, 'fixture 1.0.0', '');
        done(null, 'fixture 9.0.0', ''); // A duplicate callback cannot change the cache.
      },
      fetchLatestVersionWithSource: async pkg => ({ version: '2.0.0', registry: 'fixture' }),
      getChildProxyEnv: value => {
        effects.push(['proxy']);
        if (proxyFails) throw new Error('proxy failure');
        return new Promise(resolve => { releaseProxy = () => resolve({ ...value, FIXTURE_PROXY: 'yes' }); });
      },
      spawnProcess(cmd, args, opts) {
        effects.push(['spawn', cmd, args, opts.env.FIXTURE_PROXY]);
        if (spawnFails) throw new Error('spawn failure');
        const child = new EventEmitter();
        child.stdout = new EventEmitter(); child.stderr = new EventEmitter();
        child.kill = signal => effects.push(['kill', signal]);
        children.push(child); return child;
      },
    });
    assert.ok(Object.isFrozen(apiHost));
    const mountResult = apiHost.mountRoutes({
      get: (url, handler) => routes.set(`GET ${url}`, handler),
      post: (url, handler) => routes.set(`POST ${url}`, handler),
    }, handler => handler);
    assert.equal(mountResult, undefined);
    async function invoke(key, params = {}, query = {}) {
      const res = createResponse();
      const pending = routes.get(key)({ params, query }, res);
      assert.ok(pending instanceof Promise, key);
      await pending;
      if (res.body.jobId && !jobs.includes(res.body.jobId)) jobs.push(res.body.jobId);
      return { status: res.statusCode, body: res.body };
    }
    const out = [Array.from(routes.keys())];
    out.push(await invoke('GET /api/cli/install-specs'));
    out.push(await invoke('GET /api/cli/versions'));
    out.push(await invoke('GET /api/cli/versions'));
    out.push(await invoke('GET /api/cli/versions', {}, { refresh: '1' }));
    out.push(await invoke('POST /api/cli/:cli/install', { cli: 'unknown' }));
    out.push(await invoke('GET /api/cli/install-status/:jobId', { jobId: 'missing' }));
    const pending = invoke('POST /api/cli/:cli/upgrade', { cli: 'codex' });
    assert.equal(children.length, 0);
    // The lock must exist before the first await, including sibling lanes.
    out.push(await invoke('POST /api/cli/:cli/upgrade', { cli: 'codex-exp' }));
    releaseProxy(); out.push(await pending);
    children[0].stdout.emit('data', '汉😀\ud800');
    children[0].stderr.emit('data', 'stderr');
    children[0].emit('error', new Error('child failure'));
    children[0].emit('exit', 0, null); // Late success cannot overwrite failure.
    out.push(await invoke('GET /api/cli/install-status/:jobId', { jobId: jobs[0] }));
    proxyFails = true;
    out.push(await invoke('POST /api/cli/:cli/upgrade', { cli: 'codex' }));
    out.push(await invoke('GET /api/cli/install-status/:jobId', { jobId: jobs[1] }));
    proxyFails = false; spawnFails = true;
    const failedSpawn = invoke('POST /api/cli/:cli/upgrade', { cli: 'codex' });
    releaseProxy(); out.push(await failedSpawn);
    out.push(await invoke('GET /api/cli/install-status/:jobId', { jobId: jobs[2] }));
    const rename = fs.renameSync;
    fs.renameSync = (from, to) => { if (to === envFile) throw new Error('rename failure'); return rename(from, to); };
    try { out.push(await invoke('POST /api/cli/:cli/unpin', { cli: 'codex' })); }
    finally { fs.renameSync = rename; }
    assert.equal(fs.readFileSync(envFile, 'utf8'), original);
    assert.equal(env.CODEX_CMD, '/fixture/codex');
    assert.deepEqual(fs.readdirSync(dir), ['.env']);
    out.push(await invoke('POST /api/cli/:cli/unpin', { cli: 'codex' }));
    out.push(await invoke('POST /api/cli/:cli/unpin', { cli: 'codex' }));
    out.push(fs.readFileSync(envFile, 'utf8'), { ...env }, effects);
    // Random job identity is intentionally nondeterministic; all references to
    // each identity retain their position, including mutex and status responses.
    return JSON.parse(JSON.stringify(out, (_key, value) =>
      typeof value === 'string' && jobs.includes(value) ? `job-${jobs.indexOf(value)}` : value));
  }
  assert.deepEqual(await trace(current), await trace(frozen));
});

test('CLI tools 退役入口由 Rust 宿主与现有生产端口接线', () => {
  const root = path.join(__dirname, '..');
  assert.equal(fs.existsSync(path.join(root, 'src/cli/tools-host.js')), false);
  const ports = fs.readFileSync(path.join(root, 'native/addon/src/runtime_bridge_ports/provider.rs'), 'utf8');
  assert.match(ports, /c"cliToolsHostApi"/);
  const host = fs.readFileSync(path.join(root, 'native/addon/src/cli_tools_host.rs'), 'utf8');
  for (const anchor of ['fn collect', 'fn launch', 'fn unpin', 'fn watch', 'cli_tools_host_api']) assert.ok(host.includes(anchor));
  const inventory = JSON.parse(fs.readFileSync(path.join(root, 'governance/runtime-write-inventory.json'), 'utf8'));
  const entry = inventory.entries.find(item => item.id === 'cli-tools-env-pin');
  assert.ok(entry);
  for (const source of entry.sources) assert.ok(fs.readFileSync(path.join(root, source.file), 'utf8').includes(source.anchor));
});

test('CLI tools 冻结差分保留更新监视器的单次挂载、unref 和失败日志', async () => {
  async function trace(api) {
    const effects = [], callbacks = [];
    const host = api.createCliToolsHost({
      supportedClis: [], records: new Map(), chatSessions: new Map(),
      clock: () => 1000, bundledClaudeCodeVersion: null, cliCommands: {},
      refreshCliEnvironment: async () => { effects.push('refresh'); },
      cliAvailabilitySummary: () => { throw new Error('availability failure'); },
      logger: { warn: message => effects.push(message) },
    });
    const timeout = global.setTimeout, interval = global.setInterval;
    const schedule = kind => (fn, ms) => {
      callbacks.push(fn); effects.push([kind, ms]);
      return { unref() { effects.push(['unref', kind]); } };
    };
    global.setTimeout = schedule('timeout'); global.setInterval = schedule('interval');
    try {
      assert.equal(host.startUpdateWatch(), true);
      assert.equal(host.startUpdateWatch(), true);
      assert.equal(callbacks.length, 2);
      const pending = callbacks[0]();
      assert.ok(pending instanceof Promise);
      assert.equal(effects.includes('refresh'), false, '首次探测通过 microtask 启动');
      await pending;
      return effects;
    } finally { global.setTimeout = timeout; global.setInterval = interval; }
  }
  assert.deepEqual(await trace(require('../src/native/binding').cliTools),
    await trace(require('./helpers/frozen-batch35-platform/load').loadFile(require.resolve('./helpers/frozen-batch34/tools-host'))));
});


test('CLI switch 宿主与独立冻结版保持同步响应、错误字段和本地请求边界', async () => {
  const current = require('../src/native/binding').cliSwitchHost;
  const frozen = require('./helpers/frozen-batch35-platform/load').loadFile(require.resolve('./helpers/frozen-batch34/cli-switch-host'));
  async function trace(api) {
    const seen = [], routes = [];
    const error = Object.assign(new Error('safe failure'), { status: 409, code: 'CONFLICT', safe: true });
    const options = {
      isLocal: req => req.local !== false,
      facts(id) { seen.push(['facts', id]); if (id === 'throw') throw error; return { id }; },
      noop(id) { seen.push(['noop', id]); return { ok: true }; },
      switch(id, cli, fresh) {
        seen.push(['switch', id, cli, fresh]);
        if (id === 'throw') throw error;
        if (id === 'reject') return Promise.reject(error);
        return Promise.resolve({ ok: true });
      },
    };
    api.mountCliSwitchHostRoute({ post(path, handler) { routes.push([path, handler]); } }, options);
    options.facts = options.noop = options.switch = () => { throw new Error('replaced after mount'); };
    const results = [];
    let serializationAttempts = 0;
    const recovered = routes[0][1]({ body: { op: 'facts', sessionId: 's' } }, {
      json(value) {
        if (++serializationAttempts === 1) throw new TypeError('serialization failed');
        return value;
      },
    });
    results.push({ serializationAttempts, recovered });
    for (const req of [
      { local: false, body: { op: 'switch' } }, { body: [] },
      { body: { op: 'facts', sessionId: 9 } }, { body: { op: 'facts', sessionId: 'throw' } },
      { body: { op: 'noop', sessionId: 's' } }, { body: { op: 'switch' } },
      ...['s', 'throw', 'reject'].map(sessionId => ({ body: { op: 'switch', sessionId, targetCli: 'codex', fresh: '1' } })),
      { body: { op: 'switch', sessionId: 's', targetCli: 'codex', fresh: true } },
    ]) {
      const res = createResponse();
      const pending = routes[0][1](req, res);
      const synchronous = res.body !== undefined;
      await pending;
      results.push({ synchronous, status: res.statusCode, body: res.body });
    }
    const failures = [null, false, 0, '', 'bad', {}, error,
      { status: 600, code: 2, message: 'private' },
      { status: 401, safe: true, message: 'safe' }].map(e => api.hostFailure(e));
    return { path: routes[0][0], seen, results, failures };
  }
  assert.deepEqual(await trace(current), await trace(frozen));
});

test('CLI switch Rust 与冻结宿主保持排队、预检冲突、单飞及提交顺序', async () => {
  const realNow = Date.now;
  Date.now = () => 1700000000000;
  async function trace(createRuntime) {
    const out = [];
    const h = createHarness({ createRuntime });
    out.push(await h.invoke({ body: { cli: 'claude' } }));
    out.push(await h.invoke({ body: { cli: 'codex' } }));
    out.push(h.runtime.consumePendingCliHandoff('s1'));
    out.push(h.runtime.consumePendingCliHandoff('s1'));
    out.push(h.effects);

    const queued = createHarness({ createRuntime });
    queued.chat.isStreaming = true;
    out.push(await queued.invoke({ body: { cli: 'codex' } }));
    queued.chat.isStreaming = false;
    out.push(await queued.runtime.applyPendingConfiguration('s1'));
    out.push(queued.session, queued.effects);

    let finish, started;
    const ready = new Promise(resolve => { started = resolve; });
    const conflict = createHarness({ createRuntime, prepareCliSwitchRoute: () => {
      started(); return new Promise(resolve => { finish = resolve; });
    } });
    const pending = conflict.invoke({ body: { cli: 'codex' } });
    await ready;
    conflict.session.model = 'new choice';
    finish({ probeHandled: true, nativeSessionExists: null });
    out.push(await pending, conflict.session, conflict.effects);

    let release;
    const locked = createHarness({ createRuntime });
    const first = locked.runtime.withConfigurationPreparation('s1', () => new Promise(resolve => { release = resolve; }));
    out.push(locked.runtime.withConfigurationPreparation('s1', () => 'must not run'));
    await Promise.resolve();
    release(42);
    out.push(await first);
    out.push(await locked.runtime.withConfigurationPreparation('s1', () => 43));
    await assert.rejects(locked.runtime.withConfigurationPreparation('s1', () => { throw new Error('prepare failed'); }), /prepare failed/);
    out.push(await locked.runtime.withConfigurationPreparation('s1', () => 44));
    // Staged configuration uses the wall clock; compare its presence separately
    // and normalize only that timestamp, not any state, result or effect.
    function normalize(value) {
      if (typeof value === 'string') return value.replace(/"updatedAt":"\d{4}-\d\d-\d\dT[^"]+"/g, '"updatedAt":"<wall-clock>"');
      if (Array.isArray(value)) return value.map(normalize);
      if (value && typeof value === 'object') return Object.fromEntries(Object.entries(value).map(([k, v]) => {
        if (k === 'updatedAt' && typeof v === 'string') {
          assert.ok(Number.isFinite(Date.parse(v))); return [k, '<wall-clock>'];
        }
        return [k, normalize(v)];
      }));
      return value;
    }
    return normalize(out);
  }
  try {
    assert.deepEqual(await trace(createCliSwitchRuntime), await trace(frozenSwitchRuntime));
  } finally { Date.now = realNow; }
});

test('CLI switch 冻结差分保留自动预约和事务失败后的发布边界', async () => {
  const realNow = Date.now;
  Date.now = () => 1700000000000;
  async function trace(createRuntime) {
    const out = [];
    let h, fail = true;
    h = createHarness({ createRuntime, sessionPersistence: { mutate(source, action) {
      const before = JSON.parse(JSON.stringify(h.session));
      try {
        const result = action();
        if (fail && source === 'http.switch-cli') throw new Error('disk full');
        return result;
      } catch (error) {
        for (const key of Object.keys(h.session)) delete h.session[key];
        Object.assign(h.session, before);
        throw error;
      }
    } } });
    const before = JSON.stringify(h.session);
    await assert.rejects(h.invoke({ body: { cli: 'codex' } }), /disk full/);
    assert.equal(JSON.stringify(h.session), before);
    assert.equal(h.effects.some(effect => /^(stream-close|message|chat|workspace):/.test(effect)), false);
    out.push([...h.effects]);
    fail = false;
    out.push(await h.invoke({ body: { cli: 'codex' } }), h.session, h.effects);
    for (const planner of [() => ({ cli: 'codex', providerId: 'codex-default' }),
      async () => ({ cli: 'codex', providerId: 'codex-default' }), () => null]) {
      const auto = createHarness({ createRuntime, planAutoCliSwitch: planner,
        pendingAutoCliSwitch: (_id, cli) => cli !== 'codex' });
      auto.session.providerSelection = { mode: 'auto', cliSwitch: true };
      out.push(await auto.runtime.applyPendingConfiguration('s1'), auto.session, auto.effects);
    }
    return out;
  }
  try {
    assert.deepEqual(await trace(createCliSwitchRuntime), await trace(frozenSwitchRuntime));
  } finally { Date.now = realNow; }
});

test('CLI switch 生产入口完全由 Rust 接管，冻结入口只供测试', () => {
  const binding = require('../src/native/binding');
  assert.deepEqual(Object.keys(binding.cliSwitchHost).sort(),
    Object.keys(require('./helpers/frozen-batch35-platform/load').loadFile(require.resolve('./helpers/frozen-batch34/cli-switch-host'))).sort());
  assert.equal(fs.existsSync(path.join(__dirname, '../src/routes/cli-switch-host.js')), false);
  const ports = fs.readFileSync(path.join(__dirname, '../native/addon/src/runtime_bridge_ports/provider.rs'), 'utf8');
  assert.match(ports, /c"cliSwitchHostApi",\s*binding\(p\)/);
  assert.match(ports, /bound\(p,\s*c"cliSwitchHost"\)\?\.get\(c"createSwitchHost"\)/);
  const owner = fs.readFileSync(path.join(__dirname, '../native/addon/src/cli_switch_host.rs'), 'utf8');
  for (const label of ['http.stage-cli-switch', 'http.switch-cli-noop', 'http.switch-cli',
    'runtime.auto-provider-cli-switch', 'runtime.apply-pending-configuration']) assert.ok(owner.includes('"' + label + '"'));
  const frozen = fs.readFileSync(path.join(__dirname, 'helpers/frozen-batch34/cli-switch-host.js'), 'utf8')
    .replaceAll("require('../../../src/native/binding')", "require('../native/binding')")
    .replace("require('./tools-host')", "require('../cli/tools-host')");
  assert.equal(require('node:crypto').createHash('sha256').update(frozen).digest('hex'),
    'fc5c47e94f06f0c829736e6b28ae75c6a4b1051ba201ada05c2b2301c3d84343');
});

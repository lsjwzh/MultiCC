'use strict';

// 宿主端口（host port）：`POST /api/sessions/:id/switch-cli` 已经由 Rust 前门
// （multicc-gateway，native/gateway/src/app/cli_switch.rs）独占。入口闸门的
// 四条拒绝分支（会话不存在 / 系统会话 / 非 chat / 不支持的 cli）由
// `multicc_core::cli_switch_runtime::plan("manualGate", …)` 在前门内直接判掉，
// 完全不进 Node。这里只剩跨 await 必须留在同一进程里的副作用：
//
//   facts  会话表查找 + `sessionFacts` 投影 + `taskExecutionSlot` 标记（前门
//          用它复现 publicSessionAccessGuard，且必须早于 body 解析与 OPTIONS）
//   noop   同 CLI 重选：ensureCliStates 持久化事务 + 清 auto provider 记录
//   switch 可用性/忙碌两段式 → 排队 → git 快照 → 签名比对 → 预检 → 提交
//
// `preparations` Map、session 对象身份、signature 比较、子进程、持久化事务与
// 广播全部留在 Node；`switch` 是一整段原样搬过来的代码，不拆成多次往返
// （signature 与 preparations 是跨 await 的 TOCTOU 保护，拆了就破）。
//
// 这不是一条公开 API：前门只在内部端口上以回环身份调用它。`isLocalRequest`
// 拒绝任何转发自真实远端客户端的请求，所以前门的公网端口也拿不到额外能力
// （docs/gateway.md 的内网端口模型）。

const { isLocalRequest } = require('../../../src/native/binding').requestLocality;

const HOST_PATH = '/api/__host/cli-switch';

// The answer a host-side throw becomes. The front door then replays
// `safeErrorHandler` from these fields (the same convention as
// `src/routes/host-read-host.js`): the status the error carried (if it was a
// 4xx/5xx), its `code`, the opt-in safe message, and the log detail. The raw
// message never reaches the client.
function hostFailure(error) {
  return {
    ok: false,
    status: Number.isInteger(error && error.status) && error.status >= 400 && error.status < 600
      ? error.status
      : 500,
    code: error && typeof error.code === 'string' ? error.code : null,
    safeMessage: error && error.safe && typeof error.message === 'string' ? error.message : null,
    detail: (error && (error.message || String(error))) || 'cli switch failed',
  };
}

/**
 * deps:
 *   facts(sessionId) -> { ok, exists, internalSlot, session, supported }
 *   noop(sessionId) -> { ok, body } | { ok:false, error }
 *   switch(sessionId, targetCli, fresh) -> Promise<{ ok, status, body } | { ok:false, error }>
 *   isLocal(req) -> bool (测试注入；生产与其余路由同一个实现)
 *
 * `facts`/`noop` are synchronous so the caller can keep the original Node
 * event-loop ordering (the retired handler's synchronous prologue).
 */
function mountCliSwitchHostRoute(app, options = {}) {
  if (!app || typeof app.post !== 'function') {
    throw new TypeError('[cli-switch-host] Express-compatible app is required');
  }
  const facts = options.facts;
  const noop = options.noop;
  const perform = options.switch;
  if (typeof facts !== 'function' || typeof noop !== 'function' || typeof perform !== 'function') {
    throw new TypeError('[cli-switch-host] facts, noop and switch are required');
  }
  // 测试注入；生产解析与其余路由同一个实现，每次请求现取。
  const isLocal = options.isLocal || isLocalRequest;

  app.post(HOST_PATH, (req, res) => {
    // 只认回环。前门转发到内网端口时写的是真实对端地址，远端客户端在这里就被挡住。
    if (!isLocal(req)) return res.status(404).json({ error: 'not found' });
    const body = (req.body && typeof req.body === 'object' && !Array.isArray(req.body)) ? req.body : {};
    if (body.op === 'facts') {
      const sessionId = typeof body.sessionId === 'string' ? body.sessionId : '';
      try {
        return res.json(facts(sessionId));
      } catch (error) {
        return res.json(hostFailure(error));
      }
    }
    if (body.op === 'noop') {
      const sessionId = typeof body.sessionId === 'string' ? body.sessionId : '';
      try {
        return res.json(noop(sessionId));
      } catch (error) {
        return res.json(hostFailure(error));
      }
    }
    if (body.op === 'switch') {
      const sessionId = typeof body.sessionId === 'string' ? body.sessionId : '';
      const targetCli = typeof body.targetCli === 'string' ? body.targetCli : '';
      if (!sessionId || !targetCli) {
        return res.json(hostFailure(new Error('sessionId and targetCli are required')));
      }
      let pending;
      try {
        pending = perform(sessionId, targetCli, body.fresh === true);
      } catch (error) {
        return res.json(hostFailure(error));
      }
      // The switch runs synchronously up to its first await (the Git snapshot),
      // so the retired route's observed ordering is preserved.
      return Promise.resolve(pending).then(
        answer => res.json(answer),
        error => res.json(hostFailure(error)),
      );
    }
    return res.status(400).json({ error: 'unknown host operation' });
  });
}

module.exports = { mountCliSwitchHostRoute, hostFailure, HOST_PATH };

// These callbacks hold the live preparation Promise and run persistence
// transactions in the isolate that owns the session and Express request.
module.exports.createSwitchHost = function createSwitchHost(options, ops) {
  const binding = require('../../../src/native/binding');
  const { getNative, autoProviderConfig: { selectionKey }, nativeVendor: { nativeVendorOf },
    sessionProbe: { nativeSessionExistsAsync } } = binding;
  const { call, sessionFacts, configurationBusy, cliSwitchBusyState, cliSwitchDefaults,
    followSubagentDefault, performCliSwitch, consumePendingCliHandoff, responseBody } = ops;
  const { records, chatSessions, sessionPersistence, supportedClis } = options;
  const preparations = new Map();
  const prepareRoute = options.prepareCliSwitchRoute || binding.prepareCliSwitchRoute;
  const tools = require('./tools-host').createCliToolsHost(options);
  async function cliSwitchGitSnapshot(session) {
    try {
      const snapshot = await options.gitWorktreeSnapshot(options.cwdForSession(session), session.branch || null);
      return { branch: snapshot.branch, head: snapshot.head, changes: snapshot.changes };
    } catch (_) { return { branch: session.branch || null, head: null, changes: [] }; }
  }
  async function prepareSwitch(session, targetCli, switchOptions = {}) {
    const target = JSON.parse(JSON.stringify(session));
    options.activateCliState(target, targetCli, { fresh: switchOptions.fresh === true,
      defaults: cliSwitchDefaults(targetCli) });
    const prepared = await prepareRoute(call('prepareRoute', { targetCli, sessionId: session.id,
      fresh: switchOptions.fresh === true, target: { cliSessionId: target.cliSessionId, provider: target.provider },
      providerSupplied: switchOptions.provider !== undefined, provider: switchOptions.provider }));
    if (!prepared.probeHandled) {
      try { prepared.nativeSessionExists = await (options.nativeSessionExists || nativeSessionExistsAsync)(targetCli, target.cliStates[targetCli]); }
      catch (_) { prepared.nativeSessionExists = null; }
    }
    return prepared;
  }
  function queueCliSwitch(session, targetCli, fresh) {
    const draft = JSON.parse(JSON.stringify(session));
    const plan = call('stagePlan', { cli: session.cli, pending: session.pendingConfiguration, targetCli, fresh });
    if (plan.action === 'desired') {
      draft.cli = session.pendingConfiguration.cli;
      Object.assign(draft, session.pendingConfiguration.profile);
    } else if (plan.action === 'activate') {
      options.activateCliState(draft, targetCli, { fresh, defaults: cliSwitchDefaults(targetCli) });
      followSubagentDefault(draft);
    }
    sessionPersistence.mutate('http.stage-cli-switch', () => {
      session.pendingConfiguration = call('stageConfiguration', { draft: { ...sessionFacts(draft),
        subagent: draft.subagent, rolePrompt: draft.rolePrompt }, fresh, nowIso: new Date().toISOString() });
    });
    const event = { type: 'session_configuration_pending', sessionId: session.id, pendingConfiguration: session.pendingConfiguration };
    options.chatBroadcast(session.id, event);
    options.workspaceBroadcast(session.dirId, event);
    return responseBody('staged', session);
  }
  function reservationFacts(sessionId) {
    try {
      const pending = options.pendingAutoCliSwitch?.(sessionId, records.get(sessionId)?.cli || 'claude');
      return { reservation: !!pending };
    } catch (error) {
      console.warn('[cli-switch] auto provider lane reservation unavailable; turn deferred:', error?.message);
      return { reservationFailed: true };
    }
  }
  function canContinueOnCurrentCli(sessionId) { return call('currentAllowed', reservationFacts(sessionId)); }
  function preparedAllowed(sessionId, session, signature) {
    const changed = records.get(sessionId) !== session || JSON.stringify(session) !== signature;
    return call('preparedGate', { changed, busy: changed ? false : configurationBusy(sessionId) });
  }
  function withConfigurationPreparation(sessionId, prepare) {
    if (preparations.has(sessionId)) return null;
    const operation = Promise.resolve().then(prepare);
    preparations.set(sessionId, operation);
    const clear = () => { if (preparations.get(sessionId) === operation) preparations.delete(sessionId); };
    operation.then(clear, clear);
    return operation;
  }
  function applyTurnConfiguration(sessionId, turnOptions = {}, text = '') {
    return withConfigurationPreparation(sessionId, async () => {
      if (await applyPendingConfiguration(sessionId, turnOptions) === false) return false;
      try { if (await autoSwitchCli(sessionId, turnOptions, text) === false) return false; }
      catch (error) {
        console.warn('[cli-switch] auto provider lane switch failed:', error?.message);
        if (!canContinueOnCurrentCli(sessionId)) return false;
      }
      try { await options.getChatStream()?.settle?.(sessionId); }
      catch (error) {
        console.warn('[cli-switch] previous CLI process has not exited yet; turn deferred:', error?.code || error?.message);
        return false;
      }
      return canContinueOnCurrentCli(sessionId);
    }) || Promise.resolve(false);
  }
  async function autoSwitchCli(sessionId, turnOptions, text) {
    const session = records.get(sessionId), pool = session?.providerSelection;
    const facts = { pool, pending: !!session?.pendingConfiguration, planner: typeof options.planAutoCliSwitch === 'function' };
    let gate = call('autoGate', facts);
    while (gate.action === 'observeBusy' || gate.action === 'observeReservation') {
      if (gate.action === 'observeBusy') facts.busy = configurationBusy(sessionId);
      else Object.assign(facts, reservationFacts(sessionId));
      gate = call('autoGate', facts);
    }
    if (gate.action === 'clear') options.clearAutoProviderSession?.(sessionId);
    if (gate.action === 'allow') return true;
    if (gate.action !== 'plan') return canContinueOnCurrentCli(sessionId);
    const availability = options.cliAvailabilitySummary() || {};
    const pendingPlan = options.planAutoCliSwitch({ session, text, turnOptions });
    const signatureBeforePlan = JSON.stringify(session);
    const plan = pendingPlan && typeof pendingPlan.then === 'function' ? await pendingPlan : pendingPlan;
    if (records.get(sessionId) !== session || JSON.stringify(session) !== signatureBeforePlan) return false;
    const fromCli = session.cli || 'claude';
    if (!call('autoPlanGate', { plan, cli: fromCli, available: !!availability[plan?.cli]?.available }).prepare) return canContinueOnCurrentCli(sessionId);
    const signature = JSON.stringify(session);
    const prepared = await prepareSwitch(session, plan.cli, { provider: plan.providerId });
    if (!preparedAllowed(sessionId, session, signature)) return canContinueOnCurrentCli(sessionId);
    const commit = call('autoCommit', { plan, fromCli, nativeVendor: nativeVendorOf(plan.providerId) !== null });
    let switched;
    sessionPersistence.mutate('runtime.auto-provider-cli-switch', () => {
      switched = performCliSwitch(session, plan.cli, { deferEffects: true, prepared });
      if (commit.restorePool) session.providerSelection = pool;
      Object.assign(session, commit.fields);
      session.pendingCliHandoff.reason = commit.reason;
      options.rememberActiveCliState(session);
    });
    switched.publish();
    options.chatBroadcast(sessionId, commit.event);
    return canContinueOnCurrentCli(sessionId);
  }
  async function applyPendingConfiguration(sessionId, turnOptions = {}) {
    const session = records.get(sessionId), pending = session?.pendingConfiguration;
    const facts = { pending: !!pending, options: turnOptions };
    let gate = call('pendingGate', facts);
    if (gate.action === 'observe') {
      Object.assign(facts, { observed: true, busy: configurationBusy(sessionId), chatBusy: getNative().sessionRuntimeIsChatStateBusy(chatSessions.get(sessionId)) });
      gate = call('pendingGate', facts);
    }
    if (gate.action === 'observeAvailability') gate = call('pendingGate', { ...facts,
      available: !!options.cliAvailabilitySummary()[pending?.cli]?.available });
    if (gate.action !== 'prepare') return gate.action === 'allow';
    const signature = JSON.stringify(session);
    const prepared = await prepareSwitch(session, pending.cli, { fresh: pending.fresh, provider: pending.profile.provider });
    if (!preparedAllowed(sessionId, session, signature)) return false;
    const plan = call('pendingCommit', { pending, cli: session.cli || 'claude', nativeSessionExists: prepared.nativeSessionExists,
      sessionId });
    let switched;
    sessionPersistence.mutate('runtime.apply-pending-configuration', () => {
      const before = selectionKey(session.providerSelection);
      if (plan.switch) switched = performCliSwitch(session, pending.cli, { fresh: pending.fresh, deferEffects: true, prepared });
      Object.assign(session, pending.profile);
      if (call('configurationChanged', { before, after: selectionKey(session.providerSelection) })) delete session.autoProviderLastRoute;
      delete session.pendingConfiguration;
      options.rememberActiveCliState(session);
    });
    options.clearAutoProviderSession?.(sessionId);
    if (switched) switched.publish();
    else if (plan.closeStream) options.getChatStream().close(session.id);
    options.chatBroadcast(sessionId, plan.event);
    options.workspaceBroadcast(session.dirId, plan.event);
    options.appendEvent(session.dirId, 'session_configuration_applied', '已应用下一轮 AI 配置', sessionId);
    return true;
  }
  // ── the host port behind `POST /api/sessions/:id/switch-cli` ─────────────
  //
  // The front door answers `manualGate`'s four refusals itself. These three ops
  // are the only facts/side effects it may ask Node for.

  function hostFacts(sessionId) {
    const session = records.get(sessionId);
    return {
      ok: true,
      exists: !!session,
      // `publicSessionAccessGuard`'s predicate, reproduced for the front door so
      // the 404 happens before the body is parsed and before OPTIONS.
      internalSlot: !!(session && session.taskExecutionSlot === true),
      session: sessionFacts(session),
      supported: supportedClis,
    };
  }

  function hostNoop(sessionId) {
    const session = records.get(sessionId);
    if (!session) return hostFailure(new Error('session not found'));
    sessionPersistence.mutate('http.switch-cli-noop', () => options.ensureCliStates(session));
    options.clearAutoProviderSession?.(session.id);
    return { ok: true, body: responseBody('noop', session, { pendingCliHandoff: call('handoffSummary', { handoff: session.pendingCliHandoff }) }) };
  }

  async function hostSwitch(sessionId, targetCli, fresh) {
    try {
      const session = records.get(sessionId);
      if (!session) return hostFailure(new Error('session not found'));
      // Retired route body, verbatim: availability → ready()/observeBusy →
      // queue → Git snapshot → ready() again → signature → prepare → commit.
      const availability = options.cliAvailabilitySummary();
      const ready = () => {
        const facts = { targetCli, available: !!availability[targetCli]?.available,
          pending: !!session.pendingConfiguration, preparing: preparations.has(session.id) };
        const stage = call('manualReady', facts);
        return stage.action === 'observeBusy' ? call('manualReady', { ...facts, busy: configurationBusy(session.id) }) : stage;
      };
      let stage = ready();
      if (stage.action === 'respond') return { ok: true, status: stage.status, body: stage.body };
      if (stage.action === 'queue') return { ok: true, status: 200, body: queueCliSwitch(session, targetCli, fresh) };
      const gitSnapshot = await cliSwitchGitSnapshot(session);
      stage = ready();
      if (stage.action === 'queue') return { ok: true, status: 200, body: queueCliSwitch(session, targetCli, fresh) };
      const signature = JSON.stringify(session);
      const preparation = prepareSwitch(session, targetCli, { fresh });
      preparations.set(session.id, preparation);
      let prepared;
      try { prepared = await preparation; }
      finally { if (preparations.get(session.id) === preparation) preparations.delete(session.id); }
      if (!preparedAllowed(session.id, session, signature)) {
        const conflict = call('manualConflict', {});
        return { ok: true, status: conflict.status, body: conflict.body };
      }
      const switched = sessionPersistence.mutate('http.switch-cli', () => performCliSwitch(session, targetCli, { fresh, gitSnapshot, prepared, deferEffects: true }));
      switched.publish();
      options.clearAutoProviderSession?.(session.id);
      return { ok: true, status: 200, body: responseBody('switched', session, { fromCli: switched.result.fromCli,
        handoffId: switched.handoff.id, reusedTarget: switched.result.reused, fresh, cliAvailability: availability }) };
    } catch (error) {
      return hostFailure(error);
    }
  }

  function mountRoutes(app, asyncHandler) {
    // The host port needs `app.post`; `tools.mountRoutes` still needs both verbs
    // and the async wrapper below.
    if (!app || typeof app.post !== 'function') throw new TypeError('[cli-switch-runtime] app.post is required');
    if (typeof app.get !== 'function') throw new TypeError('[cli-switch-runtime] app.get is required');
    if (typeof asyncHandler !== 'function') throw new TypeError('[cli-switch-runtime] asyncHandler is required');
    mountCliSwitchHostRoute(app, {
      facts: hostFacts,
      noop: hostNoop,
      switch: hostSwitch,
      isLocal: options.isLocalRequest,
    });
    tools.mountRoutes(app, asyncHandler);
  }
  return Object.freeze({ mountRoutes, startUpdateWatch: tools.startUpdateWatch, cliSwitchDefaults, cliSwitchGitSnapshot,
    cliSwitchBusyState, performCliSwitch, consumePendingCliHandoff, withConfigurationPreparation,
    applyPendingConfiguration: applyTurnConfiguration });
};

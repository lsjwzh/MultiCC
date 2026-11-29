'use strict';

const path = require('path');
const { createRouterToolRuntime } = require('./router-tool-runtime');
const { applyRouterMcpEnv } = require('./native/binding').routerMcp;
const secretsVault = require('./native/binding').secretsVault;
const { getWriterGroup } = require('./native/binding');

function createRouterToolHost({
  express,
  isLocalRequest,
  logger = console,
  activeTurnForSession = () => null,
  routerMcpNode = process.execPath,
  routerMcpScript = path.join(__dirname, '..', 'scripts', 'multicc-router-mcp.js'),
} = {}) {
  if (!express || typeof express.json !== 'function') {
    throw new TypeError('[router-tool-host] express port is required');
  }
  if (typeof isLocalRequest !== 'function') {
    throw new TypeError('[router-tool-host] locality port is required');
  }
  let runtime = null;
  let imageBridge = null;
  let configuredRecords = null;

  function configure({
    records,
    dispatchToSession,
    createTask,
    orchestrationRuntime,
    resolveContext,
    taskBoard,
    recordUserInput,
    subscribeDispatchProgress,
    recordRouterAdmission,
    cancelActiveTurn,
    onDispatchCancelled,
    getTaskContext,
    listSecrets,
    secretTools,
    imageBridge: configuredImageBridge,
    dataRoot,
    crossMachineBridge,
  } = {}) {
    imageBridge = configuredImageBridge || null;
    configuredRecords = records || null;
    runtime = createRouterToolRuntime({
      records,
      dispatchToSession,
      createTask,
      operations: orchestrationRuntime?.operations,
      completeDispatch: (id, result, opts) => orchestrationRuntime.completeDispatch(id, result, opts),
      dataRoot,
      crossMachineBridge,
      detachedResult: (sessionId, operationId, version) => orchestrationRuntime.sessionScheduler.detachedResult(sessionId, operationId, version),
      schedulerStatus: id => orchestrationRuntime.sessionScheduler.status(id),
      cancelQueuedEntry: (id, entryId, opts) => orchestrationRuntime.sessionScheduler.cancelQueued(id, entryId, opts),
      cancelActiveTurnFn: typeof cancelActiveTurn === 'function' ? cancelActiveTurn : null,
      onDispatchCancelled: typeof onDispatchCancelled === 'function' ? onDispatchCancelled : () => {},
      registerExternalWait: spec => orchestrationRuntime.register(spec),
      getExternalWait: id => orchestrationRuntime.waits.get(id),
      listExternalWaits: sessionId => orchestrationRuntime.listForSession(sessionId),
      cancelExternalWait: id => orchestrationRuntime.cancel(id),
      // Both of these run *after* the dispatch is durably admitted, so neither
      // owns the admission and neither may cancel the other. The task board
      // failing to file a card must not cost the live voice caller its terminal
      // outcome frame (and vice versa), so run them as isolated observers and
      // report each failure on its own.
      onAdmitted: async admission => {
        const observers = [
          ['task_board', taskBoard?.recordRouterAdmission?.bind(taskBoard)],
          ['voice_admission', recordRouterAdmission],
        ];
        const settled = await Promise.allSettled(observers.map(
          // The async wrapper also contains a *synchronous* throw, which would
          // otherwise escape before the other observer was ever scheduled.
          ([name, run]) => (async () => {
            if (typeof run !== 'function') return;
            const projected = await run(admission);
            // Projection APIs use false for a deliberate refusal. Treat that as
            // an observer failure for telemetry while keeping the durable
            // dispatch and every other observer independent.
            if (projected === false) throw new Error(`${name}_declined_admission`);
          })(),
        ));
        settled.forEach((outcome, index) => {
          if (outcome.status !== 'rejected') return;
          logger.warn?.('router_admission_observer_failed', {
            observer: observers[index][0],
            callerSessionId: admission?.callerSessionId || null,
            operationId: admission?.operationId || null,
            error: outcome.reason?.message || String(outcome.reason),
          });
        });
      },
      recordUserInput,
      listSecrets: typeof listSecrets === 'function' ? listSecrets : () => [],
      secretTools: secretTools || null,
      getTaskContext: typeof getTaskContext === 'function' ? getTaskContext : async () => null,
      subscribeDispatchProgress,
      resolveContext: resolveContext || (sessionId => {
        const turn = activeTurnForSession(sessionId);
        return turn ? {
          turnId: turn.turnId,
          // The caller's correlation key, resolved once at tool-call time. Post
          // admission observers must not re-read the live turn: it may already
          // have been replaced by the next one.
          requestId: turn.requestId || '',
          originDispatchId: turn.lineage?.kind === 'dispatch' ? turn.lineage.operationId : null,
          userText: turn.userText || '',
          taskId: turn.task?.id || null,
          taskStart: turn.task?.start === true,
          taskSource: turn.task?.source || null,
        } : null;
      }),
      imageBridge,
    });
  }

  function mount(app) {
    app.post(
      '/api/internal/router-tools/:tool',
      express.json({ limit: '768kb' }),
      async (req, res) => {
        const requestId = res.locals?.requestId || req.id || null;
        if (!isLocalRequest(req)) {
          return res.status(403).json({ ok: false, code: 'local_only', requestId });
        }
        if (!runtime) {
          return res.status(503).json({ ok: false, code: 'router_unavailable', requestId });
        }
        const controller = new AbortController();
        const abort = () => {
          if (!res.writableEnded) controller.abort();
        };
        req.once('aborted', abort);
        res.once('close', abort);
        const tool = String(req.params.tool || '');
        const streaming = tool === 'dispatch_master'
          && req.body?.arguments?.mode === 'sync';
        const writeFrame = (frame) => {
          if (!res.writableEnded) res.write(`${JSON.stringify(frame)}\n`);
        };
        if (streaming) {
          res.status(200);
          res.setHeader('content-type', 'application/x-ndjson; charset=utf-8');
          res.setHeader('cache-control', 'no-store');
          res.flushHeaders?.();
        }
        try {
          const result = await runtime.execute(
            req.get('x-multicc-router-capability') || '',
            tool,
            req.body?.arguments,
            {
              signal: controller.signal,
              onProgress: streaming
                ? progress => writeFrame({ type: 'progress', progress })
                : undefined,
            },
          );
          if (streaming) {
            writeFrame({ type: 'result', result, requestId });
            return res.end();
          }
          return res.json({ ok: true, result, requestId });
        } catch (error) {
          // Task-shell and context-access failures carry their HTTP status on
          // `status` (see src/task-shell/runtime.js failure()), not
          // `statusCode`; without the fallback every 4xx reads as 500 and the
          // real error code is replaced by router_internal_error.
          const status = Number.isInteger(error?.statusCode) ? error.statusCode
            : (Number.isInteger(error?.status) ? error.status : 500);
          const code = status >= 500 ? 'router_internal_error' : (error?.code || 'router_error');
          const retry = typeof error?.retryable === 'boolean' ? { retryable: error.retryable } : {};
          if (status >= 500) logger.error('router_tool_failure', {
            requestId,
            tool: String(req.params.tool || ''),
            code: error?.code || null,
            error: error?.message || String(error),
          });
          if (streaming) {
            writeFrame({
              type: 'error', code, requestId, ...retry,
              message: status >= 500 ? 'router_internal_error' : (error?.message || code),
            });
            return res.end();
          }
          return res.status(status).json({ ok: false, code, requestId, ...retry });
        } finally {
          req.removeListener('aborted', abort);
          res.removeListener('close', abort);
        }
      },
    );
  }

  const imageMarker = id => imageBridge?.isEligible?.(configuredRecords?.get?.(id)) ? '1' : '0';

  function processContext({
    sessionId,
    turnId,
    requestId = '',
    originDispatchId = null,
    userText = '',
    taskId = null,
    taskStart = false,
    taskSource = null,
    baseUrl,
    dynamic = false,
  } = {}) {
    if (!runtime) throw new Error('router tool runtime is not configured');
    const token = runtime.issueContext({
      sessionId, turnId, requestId, originDispatchId, userText,
      taskId, taskStart, taskSource, dynamic, baseUrl,
    });
    let revoked = false;
    const revoke = () => {
      if (revoked) return;
      revoked = true;
      runtime?.revoke(token);
    };
    return Object.freeze({
      env: Object.freeze({
        MULTICC_SESSION_ID: sessionId,
        MULTICC_DETACHED_CLIENT: require.resolve('./cli-adapters/detached-client'),
        MULTICC_BASE_URL: baseUrl,
        MULTICC_TURN_ID: turnId,
        MULTICC_ORIGIN_DISPATCH_ID: originDispatchId || '',
        MULTICC_ROUTER_CAPABILITY: token,
        MULTICC_IMAGE_BRIDGE: imageMarker(sessionId),
      }),
      expiresAt: runtime.capabilityExpiresAt(token),
      bind(proc) {
        proc.once('error', revoke);
        proc.once('close', revoke);
      },
      revoke,
    });
  }

  function clear() {
    runtime?.clear();
    imageBridge?.stopAll?.();
  }

  function refreshPersistentProcess(holder, env, context) {
    releasePersistentProcess(holder);
    const processCapability = processContext({ ...context, dynamic: true });
    Object.assign(env, processCapability.env);
    holder._routerToolProcess = processCapability;
  }

  function releasePersistentProcess(holder) {
    holder?._routerToolProcess?.revoke();
    if (holder) holder._routerToolProcess = null;
  }

  function spawnProcess({
    cli,
    spawn,
    command,
    args,
    cwd,
    env,
    sessionId,
    turnId,
    requestId,
    originDispatchId,
    userText,
    taskId,
    taskStart,
    taskSource,
    baseUrl,
  } = {}) {
    const processCapability = processContext({
      sessionId, turnId, requestId, originDispatchId, userText,
      taskId, taskStart, taskSource, baseUrl,
    });
    if (processCapability) Object.assign(env, processCapability.env);
    applyRouterMcpEnv(env, cli, routerMcpNode, routerMcpScript, { cwd });
    // Vault entries join every CLI child env under their own names so agents can
    // reference $NAME in commands. Set-if-absent + routing-namespace exclusion
    // (src/secrets-vault.js envOverlay) keep provider routing authoritative —
    // this runs AFTER the provider env, MCP env and MULTICC_* markers are set.
    secretsVault.applyEnvOverlay(env, { source: 'cli_spawn', sessionId, turnId, taskId });
    let proc;
    try {
      // Group leader on POSIX: the writer lease taken before this spawn is
      // released only once the child's whole process group is gone, covering
      // background descendants the CLI spawns without telling the host.
      proc = spawn(command, args, { cwd, env, windowsHide: true, ...getWriterGroup().detachedSpawn(), stdio: ['ignore', 'pipe', 'pipe'] });
    } catch (error) {
      processCapability?.revoke();
      throw error;
    }
    processCapability?.bind(proc);
    return proc;
  }

  return Object.freeze({
    clear,
    configure,
    mount,
    processContext,
    recoverRemoteDispatch(operation) {
      return runtime?.recoverRemoteDispatch?.(operation);
    },
    prepareResidentMcp(env, cli, cwd) {
      env.MULTICC_IMAGE_BRIDGE = imageMarker(env.MULTICC_SESSION_ID);
      applyRouterMcpEnv(env, cli, routerMcpNode, routerMcpScript, { cwd });
    },
    refreshPersistentProcess,
    releasePersistentProcess,
    spawnProcess,
  });
}

module.exports = { createRouterToolHost };

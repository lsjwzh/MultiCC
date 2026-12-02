'use strict';

// Adapters for live Node handles. Native APIs keep the policies and state;
// these ports can retire as their socket, Promise and timer owners move.
module.exports = function installRuntimePorts(binding, exposeHostApi, getNative, getSessionDto, getApiContract) {
  // Batch 35: V8 callbacks, native lane handles and child_process remain IO ports.
  // Rust owns routing, resident state, turn evidence and administrative operations.
  exposeHostApi('serverProcesses', () => getNative().serverProcessesApi({ process }));
  exposeHostApi('handoffEnv', () => getNative().handoffEnvApi({}));
  exposeHostApi('autoProviderRouting', () => getNative().autoProviderRoutingHostApi({
    native: getNative(), vault: binding.secretsVault, secretAudit: binding.secretAudit,
    ...binding.autoProviderConfig, createJevClient: binding.jevClient.createJevClient,
  }));
  exposeHostApi('turnLedgerOwner', () => getNative().turnLedgerOwnerApi({
    ...binding.getTurnLedgerContract(), ...binding.getTurnState(), ...binding.classifyVocab,
  }));
  exposeHostApi('turnHookInstaller', () => getNative().turnHookInstallerApi({
    path: require('node:path'), process, homedir: require('node:os').homedir,
    spawn: require('node:child_process').spawn,
    scriptSource: require('node:path').resolve(__dirname, '../../scripts/multicc-turn-hook.js'),
  }));
  exposeHostApi('taskGoal', () => getNative().taskGoalApi(binding.classifyVocab));
  exposeHostApi('sessionAdminRoute', () => getNative().sessionAdminRouteApi({
    GOAL_STATES: binding.classifyVocab.GOAL_STATES,
    providerSelectionDto: binding.autoProviderConfig.providerSelectionDto,
    isLocal: binding.requestLocality.isLocalRequest,
  }));
  exposeHostApi('streamRouter', () => getNative().streamRouterApi(binding.workspaceResidency));
  exposeHostApi('claudeSdkStream', () => getNative().claudeSdkStreamApi({
    RustClaudeLane: getNative().RustClaudeLane, randomUUID: require('node:crypto').randomUUID,
    writerGroup: binding.getWriterGroup(), ...binding.cliResultCompletion, ...binding.claudeSdkRoute,
    ...binding.claudeSdkConfig, envDigest: binding.secretsVault.envDigest,
    ...binding.getMonitorAdmission(), ...binding.backgroundHold, ...binding.missingResumeRecovery,
    bundledClaudeCodeBinary: binding.cliCapability.bundledClaudeCodeBinary,
  }));
  exposeHostApi('codexAppStream', () => getNative().codexAppStreamApi({
    spawn: require('node:child_process').spawn, process, writerGroup: binding.getWriterGroup(),
    closer: binding.getProcessCloser().createProcessCloser({ timeoutMs: 2500, code: 'CODEX_APP_STREAM_CLOSE_TIMEOUT' }),
    ...binding.codexResidentRoute, envDigest: binding.secretsVault.envDigest,
    agy: getNative().agyResidentProtocol(),
  }));
  // Express/OS service identities remain ports until native gateway composition owns them.
  exposeHostApi('hostWrite', () => getNative().hostWriteRoutesApi({ addon: getNative(), power: binding.hostPower }));
  // Git observations, repo-actor callbacks and Promise notifications stay on the
  // Node event loop until those host ports move. Rust owns the journal and facts.
  binding.createDeliveryEvidence = (store, {
    capture = binding.taskShellPorts.codeRevision.captureCodeRevision, now = Date.now, onIntegrationPublished = null,
  } = {}) => {
    const { observeCodeRevision } = binding.taskShellPorts.codeRevision;
    const { defaultRepoActor } = binding.repoActor;
    const journal = getNative().deliveryEvidenceJournal({
      store, facts: binding.createTaskFactsRepository(store), now, onPublished: onIntegrationPublished,
      digest: value => require('node:crypto').createHash('sha256').update(value).digest('hex'),
      notify: (callback, info) => Promise.resolve().then(() => callback(info)).catch(() => {}),
    });
    async function finalize(turnId, result, observation = null) {
      const plan = journal.finalizePlan(turnId, result);
      if ('value' in plan) return plan.value;
      let code = null, error = null;
      try {
        if (observation) { code = observation.code; error = observation.error; }
        else code = await capture(plan.path);
      } catch (cause) { error = journal.observationError(cause); }
      return journal.finalize(turnId, result, code, error);
    }
    function hooks(sessionId) {
      return {
        async prepared(input, execGit) {
          let code = null;
          try { code = await observeCodeRevision(input.worktreePath, execGit); } catch (_) {}
          journal.prepared(sessionId, input, code);
        },
        async published(operationId, execGit) {
          const entry = journal.journal(operationId);
          journal.checkHead(await execGit(entry.dirPath, ['rev-parse', entry.baseRef]), entry.integrationHead);
          const code = await observeCodeRevision(entry.dirPath, execGit);
          return journal.published(sessionId, operationId, entry, code);
        },
      };
    }
    async function recover(sessionId) {
      const outcomes = [];
      for (const entry of journal.pending(sessionId)) {
        outcomes.push(await defaultRepoActor.run(entry.dirPath, 'integration-reconcile', async ({ execGit }) => {
          try { return await hooks(sessionId).published(entry.id, execGit); }
          catch (_) { return { operationId: entry.id, state: 'unverified' }; }
        }));
      }
      return outcomes;
    }
    async function verifyBaseline(integration, cwd) {
      if (!integration) return null;
      return defaultRepoActor.run(cwd, 'integration-baseline', async ({ execGit }) => {
        const head = await execGit(cwd, ['rev-parse', integration.baseRef]);
        const dir = await execGit(cwd, ['rev-parse', '--git-common-dir']);
        const common = require('node:fs').realpathSync(require('node:path').resolve(cwd, dir));
        return journal.baseline(integration, head, common);
      });
    }
    const { begin, attempt, summary, recordWriterBarrier, recordSeparationApplication, deliveryFinalized } = journal;
    return { begin, attempt, finalize, hooks, recover, summary, verifyBaseline, recordWriterBarrier, recordSeparationApplication, deliveryFinalized };
  };
  // Signals and OS snapshots remain Node ports until the supervisor moves.
  binding.createWriterEscalation = ({
    table = binding.serverProcesses.processTable, log = () => {},
    termGraceMs = 1500, killGraceMs = 1500, signal,
  } = {}) => {
    const { sameProcess, protectedAncestors, descendants } = binding.serverProcesses;
    function send(record, name) {
      try { process.kill(record.pid, name); return true; }
      catch (error) {
        if (error.code === 'ESRCH') return false;
        if (error.code !== 'EPERM') throw error;
        log('writer_signal_denied', { pid: record.pid, signal: name, code: error.code });
        return false;
      }
    }
    return getNative().writerEscalation({ pid: process.pid, sameProcess, protectedAncestors, descendants,
      table, log, termGraceMs, killGraceMs, signal: signal || send, add: (left, right) => left + right });
  };
  // Node supplies platform IO and existing repository/stream owners only. Admission
  // policy, permit identity, rollback and Promise sequencing are implemented in Rust.
  // Remove these ports when the remaining repository/evidence/process owners expose
  // direct native composition; exec stays async while Node owns child_process.
  exposeHostApi('workspaceRegistry', () => getNative().workspaceRegistryApi({ crypto: require('node:crypto') }));
  exposeHostApi('workspaceAdmission', () => getNative().workspaceAdmissionApi({
    native: getNative(), fs: require('node:fs'), path: require('node:path'), crypto: require('node:crypto'),
    exec: require('node:util').promisify(require('node:child_process').execFile),
    createTaskShellStore: binding.taskShellPorts.store.createTaskShellStore,
    createWorkspaceRegistry: binding.workspaceRegistry.createWorkspaceRegistry,
    createDeliveryEvidence: binding.createDeliveryEvidence,
    createWriterEscalation: binding.createWriterEscalation,
    worktreeSubdir: binding.gitService.WORKTREE_SUBDIR,
    captureCodeRevision: binding.taskShellPorts.codeRevision.captureCodeRevision,
    prepareRoleContext: binding.taskShellPorts.roles.prepareRoleContext,
    repoActor: binding.repoActor.defaultRepoActor, getWriterGroup: binding.getWriterGroup,
  }));

  // Preserve the JS Error prototype and live catalog/routing ports until the
  // native host owns the remaining provider catalog and chat event loop.
  exposeHostApi('admissionProgress', () => getNative().admissionProgress({ sanitize: binding.apiErrorPolicy.sanitizeMessage }));
  exposeHostApi('autoRouteNotes', () => getNative().autoRouteNotes({ selectionKey: binding.autoProviderConfig.selectionKey }));
  exposeHostApi('autoProviderRuntime', () => {
    class AutoProviderError extends Error {
      constructor(message, code = 'AUTO_PROVIDER_UNAVAILABLE') {
        super(message);
        this.name = 'AutoProviderError';
        this.code = code;
      }
    }
    const catalog = binding.getNativeOpenCodeCatalog();
    const native = getNative();
    const createAutoProviderRuntime = native.autoProviderHost({
      AutoProviderError, RustAutoProviderRuntime: native.RustAutoProviderRuntime,
      retryNotBefore: native.autoProviderRetryNotBefore, ...binding.autoProviderConfig,
      nativePrefix: catalog.NATIVE_OPENCODE_PREFIX, nativeOpenCodeId: catalog.nativeOpenCodeId,
      syntheticNativeOpenCodeProvider: catalog.syntheticNativeOpenCodeProvider,
      vendorSet: binding.nativeVendor.VENDOR_NATIVE_SET, syntheticVendorProvider: binding.nativeVendor.syntheticVendorProvider,
      peekOpenCodeModels: binding.openCodeModels.peekOpenCodeModels, staleDefault: binding.providerLimitCache.STALE_MS_DEFAULT,
      limitState: binding.getAutoProviderPolicy().limitState, ...binding.getAutoProviderPricing(),
      sharedPriceTable: () => binding.priceTable.sharedPriceTable(),
      createRouting: binding.autoProviderRouting.createAutoProviderRouting,
      createRoutingAdmissionPhase: binding.admissionProgress.createRoutingAdmissionPhase,
    });
    return { createAutoProviderRuntime, AutoProviderError };
  });
  binding.createWaitInjector = () => getNative().waitInjectorOwner({
    process, prefix: binding.SESSION_DELIVERY_SYSTEM_PREFIX,
    add: (left, right) => left + right,
    randomHex: length => require('node:crypto').randomBytes(length).toString('hex'),
  });
  exposeHostApi('waitInjector', binding.createWaitInjector);
  exposeHostApi('chatStream', () => {
    const lane = getNative().legacyStreamOwner({
      spawn: require('node:child_process').spawn, process, randomUUID: require('node:crypto').randomUUID,
      writerGroup: binding.getWriterGroup(),
      closer: binding.getProcessCloser().createProcessCloser({ timeoutMs: 2500, code: 'CHAT_STREAM_CLOSE_TIMEOUT' }),
      isMainResult: binding.cliResultCompletion.isMainResult,
      isMonitorHandoffResult: binding.getMonitorAdmission().isMonitorHandoffResult,
      createMonitorControl: binding.getMonitorControl().createMonitorControl,
      createBackgroundHold: binding.backgroundHold.createBackgroundHold,
      decideMissingResume: binding.missingResumeRecovery.decideMissingResume,
      envDigest: binding.secretsVault.envDigest,
    });
    return binding.streamRouter.createStreamRouter(lane,
      binding.claudeSdkStream.createSdkStream(), binding.codexAppStream.createCodexAppStream());
  });
  exposeHostApi('proxyBroadcast', () => getNative().proxyBroadcastApi({
    ...binding.getQuotaBarView(), ...binding.claudeBarState,
    redactProviderRouteCapability: binding.observability.redactProviderRouteCapability,
  }));
  exposeHostApi('directoryHost', () => getNative().directoryHostApi({
    native: getNative(), stateStore: binding.stateStore, path: require('node:path'), uuid: require('node:crypto').randomUUID,
    sessionId: session => session.id, createFsDirectoryRepository: binding.createFsDirectoryRepository,
    isLocal: binding.requestLocality.isLocalRequest, quickCommitMessage: binding.quickCommitMessage, unknown: Symbol('unknown'),
  }));
  exposeHostApi('directories', () => getNative().directoryHelpersApi({
    native: getNative(), state: binding.stateContainer, git: binding.gitService, safety: binding.pathSafety,
    path: require('node:path'), process,
  }));
  exposeHostApi('tmux', () => {
    const fs = require('node:fs');
    const os = require('node:os');
    const { Socket } = require('node:net');
    return getNative().tmuxRuntimeApi({
      native: getNative(), mergeEnv: binding.proxyPolicy.mergeLoopbackNoProxy, homedir: () => os.homedir(),
      fifoDir: require('node:path').join(os.tmpdir(), 'multicc-fifos'), joinPath: require('node:path').join,
      greater: (a, b) => a > b,
      commandError(result) {
        return Object.assign(new Error(result.message), {
          code: result.code ?? result.status ?? null, signal: result.signal ?? null, killed: result.killed,
          path: result.path, spawnargs: result.spawnargs, stdout: result.stdout, stderr: result.stderr,
        });
      },
      async openSocket(fifoPath) {
        const fd = await new Promise((resolve, reject) => {
          fs.open(fifoPath, fs.constants.O_RDWR | fs.constants.O_NONBLOCK, (error, fd) => error ? reject(error) : resolve(fd));
        });
        try { return { stream: new Socket({ fd, readable: true, writable: false }), fifoPath }; }
        catch (error) { fs.close(fd, () => {}); throw error; }
      },
    });
  });
  exposeHostApi('machines', () => ({
    createMachineRuntime(options) {
      let owner;
      // Keep machines fail-closed even when the machine-specific addon cannot load.
      function current() {
        if (!owner) {
          try { owner = getNative().machineRuntimeOwner(options, getNative); } catch (_) {}
        }
        return owner;
      }
      const unavailable = () => ({ status: 503, data: {
        code: 'machine_native_unavailable', error: '多电脑组件尚未就绪，请更新后手动重启服务',
      } });
      function closeRevoked() {
        const runtime = current();
        if (runtime) return runtime.closeRevoked();
        for (const ws of options.getWss?.()?.clients || []) {
          if (ws._machineGrantId) ws.close(4003, '电脑授权已撤销');
        }
      }
      const handler = op => async (req, res) => {
        const runtime = current();
        if (runtime) return runtime.handle(op, req, res);
        if (op === 'pair' && !options.authSecurity.verifyAccessToken(req.headers['x-access-token'])) {
          return res.status(403).json({ error: '目标电脑访问密码不正确，或尚未设置访问密码' });
        }
        if (op === 'disconnect' && !req.machineGrantId) return res.status(403).json({ error: '缺少电脑授权' });
        if (['pair', 'disconnect', 'revoke'].includes(op)) closeRevoked();
        const stream = op === 'proxy' && req.method === 'GET' && req.headers.accept?.includes('text/event-stream');
        res.set('Cache-Control', 'no-store').status(503).json(stream ? { error: '电脑实时连接不可用' } : unavailable().data);
      };
      function mountProxy(app, express) {
        app.use('/api/machines', (req, res, next) => {
          if (String(req.headers['sec-fetch-site'] || '').toLowerCase() === 'cross-site') {
            return res.status(403).json({ ok: false, code: 'machine_cross_site_denied', error: '不允许从其他网站访问多电脑接口' });
          }
          next();
        });
        app.use('/api/machines/:machineId/proxy', express.raw({ type: () => true, limit: '48mb' }), handler('proxy'));
      }
      function mountRoutes(app, express) {
        const json = express.json({ limit: '16kb' });
        for (const [method, path, op] of [
          ['get', '', 'list'], ['get', '/self', 'self'], ['get', '/grants', 'grants'], ['post', '/pair', 'pair'],
          ['delete', '/connection', 'disconnect'], ['delete', '/grants/:grantId', 'revoke'], ['post', '', 'add'],
          ['patch', '/:machineId', 'rename'], ['delete', '/:machineId', 'remove'], ['post', '/:machineId/ws-ticket', 'websocket'],
        ]) {
          const handlers = op === 'disconnect' || op === 'revoke' ? [] : [json];
          app[method]('/api/machines' + path, ...handlers, handler(op));
        }
      }
      return {
        operate: async (op, input) => current()?.operate(op, input) ?? unavailable(),
        authorize: req => current()?.authorize(req) ?? false, active: id => current()?.active(id) ?? false,
        closeRevoked, mountProxy, mountRoutes, mount(app, express) { mountProxy(app, express); mountRoutes(app, express); },
      };
    },
  }));
  exposeHostApi('turnLedgerRuntime', () => {
    const fs = require('node:fs');
    return getNative().turnLedgerRuntimeApi({
      native: getNative(), createLedger: binding.turnLedgerOwner.createTurnLedger,
      createInstaller: binding.turnHookInstaller.createHookInstaller,
      normalize: binding.getTurnLedgerContract().normalizeEnvelope, supportsEffort: binding.cliCapability.supportsEffort,
      now: () => Date.now(), node: process.execPath, increment: value => value + 1,
      codexHome: () => process.env.CODEX_HOME || require('node:path').join(require('node:os').homedir(), '.codex'),
      watch(dir, period, sweep) {
        let debounce, watcher;
        try {
          watcher = fs.watch(dir, { recursive: true }, () => {
            if (debounce) return;
            debounce = setTimeout(() => { debounce = null; sweep(true); }, 25);
            debounce.unref?.();
          });
          watcher.on('error', () => {});
          watcher.unref?.();
        } catch (_) {}
        const timer = setInterval(sweep, period);
        timer.unref?.();
        return () => {
          try { watcher?.close(); } catch (_) {}
          clearInterval(timer); clearTimeout(debounce);
        };
      },
    });
  });
  exposeHostApi('serverCoreHost', () => getNative().serverCoreHostApi({
    isLocal: binding.requestLocality.isLocalRequest, chatSessionsOwner: binding.chatSessions.chatSessionsOwner,
    uptime: () => process.uptime(), add: (a, b) => a + b,
  }));
  exposeHostApi('wsConnectionRouter', () => {
    const { randomUUID } = require('node:crypto');
    const { startChatBridge } = binding.gatewayChild;
    function mountWsConnectionRouter(wss, deps) {
      const native = getNative();
      const host = deps.wsHost || binding.wsHost.createWsHost();
      const registry = new Map();
      // The transport owns timers and raw ws handles. The Rust registry owns
      // liveness, retry and per-connection queue state.
      const transport = {
        ping: socket => socket.ping(),
        terminate: socket => socket.terminate(),
        close: (socket, code, reason) => socket.close(code, reason),
        schedule(id, ms) {
          const timer = setTimeout(() => {
            const port = registry.get(id);
            if (port) { try { host.flushClient(id, port); } catch (_) {} }
          }, ms);
          timer?.unref?.();
          return timer;
        },
        cancelSchedule: timer => clearTimeout(timer),
        metric(name, value, op) {
          try { deps.metrics[op === 'set' ? 'set' : 'inc'](name, value); } catch (_) {}
        },
        backpressureLog(socket, event, fields) {
          try { deps.logger.warn(event, { ...fields, correlationId: socket._correlationId }); } catch (_) {}
        },
        connPort: id => registry.get(id),
        heartbeatTimeout(fields, socket, missedPongs) {
          try { deps.logger.warn('ws_pong_timeout', { ...fields, correlationId: socket._correlationId, missedPongs }); } catch (_) {}
        },
        now: () => Date.now(),
      };
      host.bindPorts(transport);
      const ports = {
        now: transport.now, uuid: randomUUID, assign: binding.assignHostProperty,
        identify: (ws, id) => Object.defineProperty(ws, '_multiccConnId', { value: id, configurable: true }),
      };
      const router = { deps, native, host, transport, registry, ports };
      wss.on('connection', async (ws, req) => native.wsRouterConnection(router, ws, req, new URL(req.url, 'http://localhost')));
      const wsPingInterval = setInterval(() => {
        try { host.tick(transport); } catch (err) {
          deps.logger.warn('ws_heartbeat_tick_failed', { error: String(err?.message || err) });
        }
        deps.workspaceRuntime.tickHeartbeat?.();
      }, 30_000);
      const bridge = startChatBridge({ wss, logger: deps.logger });
      wss.on('close', () => {
        if (bridge) bridge.stop();
        clearInterval(wsPingInterval);
        try { host.close(transport); } catch (_) {}
        registry.clear();
      });
      return { wsPingInterval };
    }
    return { mountWsConnectionRouter };
  });
  // V8 Error subclass identity is the only JS-specific source-sharing adapter.
  // Retire it when consumers no longer require an ECMAScript Error subclass;
  // validation, metadata, FIFO and live host snapshots are owned by N-API.
  exposeHostApi('fleetSharing', () => {
    class FleetSharingError extends Error {
      constructor(code, message, status = 400, metadata = {}) {
        super(message);
        getNative().workspaceSharingErrorInit(this, code, message, status, metadata);
      }
    }
    return getNative().workspaceSharingHostApi({ native: getNative(), FleetSharingError,
      connect: binding.gatewayChild.connectWorkspaceControl });
  });

  // Express and the existing live query/workspace and state-writer ports remain
  // Node adapters until those owners move behind the native host boundary.
  // Runtime policy, projection and mounting order are owned by session_admin_host.rs.
  exposeHostApi('sessionAdmin', () => getNative().sessionAdminHostApi({
    ...binding.sessionAdminRoute,
    ...binding.taskGoal,
    createSessionQueryService: binding.sessionQueries.query.createSessionQueryService,
    createWorkspaceService: binding.sessionQueries.workspace.createWorkspaceService,
    classifyDisplay: binding.classifyVocab.classifyDisplay,
    taskShortCode: binding.taskDomainHost.taskShortCode,
    auxVerdictStaleness: binding.auxVerdictStaleness,
    mountUnattendedRoutes: binding.orchestrationRoutesHost.mountUnattendedRoutes,
  }));

  // CommonJS composition only: live registry/callback handles stay in the Node
  // host until their owners migrate; all targeting policy is native. This export
  // adapter can retire when consumers use the native host directly.
  exposeHostApi('dispatchTargeting', () => getNative().dispatchTargetingApi({
    dispatchIsTerminalGateway: getNative().dispatchIsTerminalGateway,
    sanitizePublicText: getSessionDto().sanitizePublicText,
    labelWithCode: binding.taskDomainHost.labelWithCode,
    nameOf: binding.cliCapability.nameOf,
  }));

  // CommonJS/host callback ports retain live WS, SDK and late runtime identity.
  // They can retire when those host owners expose native entry points directly.
  // Gateway decisions, state, admission and Promise continuations are all Rust.
  exposeHostApi('gatewayHost', () => getNative().gatewayHostApi({
    bus: binding.eventBus,
    nameOf: binding.cliCapability.nameOf,
    sanitizeVoiceSpeech: binding.voiceSpeech.sanitizeVoiceSpeech,
    recentTasksFor: binding.dispatchTargeting.recentTasksFor,
    routingStateFor: binding.dispatchTargeting.routingStateFor,
  }));

  // Node ports retain injectable clocks/loggers, V8 Set identity and Promise/Error
  // identity. Remove this adapter when callers and those ports are native.
  // All scanning, retention, copytruncate and summary policy runs on Rust workers.
  const LOG_HOUSEKEEPING_ACTIVE_FILES = Object.freeze(['multicc.log', 'multicc-error.log']);
  function createLogHousekeeping(deps = {}) {
    if (!deps.logsDir || typeof deps.logsDir !== 'string') {
      throw new TypeError('[log-housekeeping] logsDir is required');
    }
    const now = typeof deps.now === 'function' ? deps.now : Date.now;
    const logger = deps.logger || console;
    const native = getNative();
    const [retain, tail] = native.logHousekeepingOptions(Number(deps.retainDays), Number(deps.keepTailBytes));
    const activeFiles = new Set(deps.activeFiles || LOG_HOUSEKEEPING_ACTIVE_FILES);
    async function runOnce() {
      const at = now();
      const result = JSON.parse(await native.logHousekeepingSweep(
        deps.logsDir, retain, tail, Number(at), [...activeFiles].filter(name => typeof name === 'string')));
      if (result.error) {
        const { message, ...fields } = result.error;
        throw Object.assign(new Error(message), fields);
      }
      if (result.info) {
        result.info.truncated = result.summary.truncated;
        // Preserve the own undefined errors property of the historical log call.
        if (!Object.hasOwn(result.info, 'errors')) result.info.errors = undefined;
        logger.info?.('log_housekeeping', result.info);
      }
      return result.summary;
    }
    return Object.freeze({ runOnce, ACTIVE_LOG_FILES: activeFiles });
  }
  Object.assign(binding, {
    createLogHousekeeping, LOG_HOUSEKEEPING_ACTIVE_FILES,
    LOG_HOUSEKEEPING_INTERVAL_MS: 3600000,
    DEFAULT_LOG_RETAIN_DAYS: 3,
    DEFAULT_LOG_KEEP_TAIL_BYTES: 5 * 1024 * 1024,
  });

  // Node-only WS callbacks, timers and logger/metrics adapters. Retire these ports
  // when the transport and its timer/event-loop lifecycle move to Rust. Projection,
  // hydration, ownership and lifecycle policy live in workspace_runtime.rs.
  exposeHostApi('workspaceRuntime', () => {
    const native = getNative();
    return native.workspaceRuntimeApi({
      native, createWsEnvelope: getApiContract().createWsEnvelope,
      socketPorts(sockets, options, prepareFrame) {
        const metrics = options.metrics || null, logger = options.logger || null;
        const BACKPRESSURE_DEFAULTS = native.wsBackpressureLimits();
        const socketPorts = { prepare: prepareFrame,
          sendFrame(socket, data, id) {
            try {
              socket.send(data, undefined, error => {
                try { sockets.backpressureResult(id, error || null, socketPorts); } catch (_) {}
              });
            } catch (error) {
              try { sockets.backpressureResult(id, error, socketPorts); } catch (_) {}
            }
          },
          schedule(id) {
            const timer = setTimeout(() => {
              try { sockets.flushClient(id, socketPorts); } catch (_) {}
            }, BACKPRESSURE_DEFAULTS.retryMs);
            if (timer && typeof timer.unref === 'function') timer.unref();
            return timer;
          },
          cancelSchedule(timer) { clearTimeout(timer); },
          disconnect(socket) {
            try { socket.close(1013, 'slow client; reconnect to resync'); }
            catch (_) { try { socket.terminate(); } catch (_) {} }
          },
          metric(name, value, op) {
            if (!metrics) return;
            if (op === 'set') metrics.set(name, value); else metrics.inc(name, value);
          },
          backpressureLog(socket, reason, queueBytes, queueMessages) {
            logger?.warn?.('ws_backpressure_disconnect', { reason, queueBytes, queueMessages,
              bufferedAmount: socket.bufferedAmount || 0, correlationId: socket._correlationId });
          },
          heartbeatTimeout(fields, socket, missedPongs) {
            logger?.warn?.('ws_pong_timeout', { ...fields, correlationId: socket._correlationId, missedPongs });
          },
          ping(socket) { socket.ping(); },
          terminate(socket) { socket.terminate(); },
          close(socket) { socket.close(); },
        };
        return socketPorts;
      },
    });
  });

  // Keep live SDK Promises, timers and their V8 exceptions at the Node boundary.
  exposeHostApi('backgroundTaskRuntime', () => getNative().backgroundRuntimeApi({
    native: getNative(),
    defaultLedger: () => binding.appPaths.createPaths({ dataDir: process.env.MULTICC_DATA_DIR }).backgroundNudgeFile,
    makePorts(deps, owner, arm) {
      const { now, observeTask, deliverSystem, broadcast, noteBgResultInjected,
        readFile, realpath, tmpdir, getuid, setTimer } = deps;
      const fetchTaskOutput = typeof deps.fetchTaskOutput === 'function' && deps.fetchTaskOutput;
      const stopTaskById = typeof deps.stopTask === 'function' && deps.stopTask;
      const logger = deps.logger || {};
      const redact = binding.observability.redactProviderRouteCapability;
      function log(level, message, error) {
        const sink = logger && logger[level];
        if (typeof sink !== 'function') return;
        const code = error && /^[A-Z0-9_]{1,64}$/.test(String(error.code || ''))
          ? String(error.code)
          : '';
        const suffix = code ? ` [${code}]` : '';
        try { sink.call(logger, `${message}${suffix}`); } catch (_) {}
      }

      // `observe` is fire-and-forget in the legacy runtime: sync throws and
      // rejections are logged, never surfaced to the event handler.
      function observe(observation, label) {
        try {
          Promise.resolve(observeTask(observation)).catch(error => log('warn', `${label} failed`, error));
        } catch (error) { log('warn', `${label} failed`, error); }
      }

      function deliverCompleted(sessionName, text, origin) {
        try { deliverSystem(sessionName, text, origin); }
        catch (error) { log('warn', 'background task completion injection failed', error); }
      }

      // The resident query's control channel is the authoritative output source.
      // The buffered item keeps its file-read fallback until (and if) this lands.
      function requestEnrich(sessionName, taskId, token, hasOwnResult) {
        if (!fetchTaskOutput || !taskId || hasOwnResult) return;
        void Promise.resolve()
          .then(() => fetchTaskOutput(sessionName, String(taskId)))
          .then(result => {
            const text = result && typeof result.output === 'string'
              ? redact(result.output)
              : '';
            if (!text.trim()) return;
            owner.applyControlOutput(token, text, !!result.truncated);
            arm();
          })
          .catch(() => {});
      }

      function requestStopTask(sessionName, taskId) {
        if (!stopTaskById) return;
        void Promise.resolve(stopTaskById(sessionName, taskId)).catch(() => {});
      }

      const ports = {
        now: () => Number(now()),
        broadcast: (sessionName, frame) => broadcast(sessionName, frame),
        observe,
        noteBgResultInjected: sessionName => noteBgResultInjected(sessionName),
        deliverSystem: deliverCompleted,
        logWarn: (message, error) => log('warn', message, error),
        safeText: binding.codexBackground.safeText,
        readFile,
        redactEvent: value => redact(value),
        redactText: text => redact(text),
        tmpdir: () => tmpdir(),
        realpath: path => realpath(path),
        getuid: () => getuid(),
        requestEnrich,
        requestStopTask,
      };

      return {
        ports,
        tick() {
          try { owner.tick(ports); } catch (error) { log('warn', 'background task timer failed', error); }
        },
        schedule(owner, _deps, wake, setHandle) {
          let due;
          try { due = owner.nextDue(); } catch (error) { log('warn', 'background task timer failed', error); return; }
          if (!Number.isFinite(due)) return;
          const timer = setTimer(wake, Math.max(0, due - now()));
          setHandle(timer);
          if (timer && typeof timer.unref === 'function') timer.unref();
        },
      };
    },
  }));

  // The process owns the shared instance and the package-specific data path.
  exposeHostApi('turnEventJournal', () => {
    const path = require('node:path');
    const { createTurnEventJournal } = getNative().turnEventJournalApi({ native: getNative(), fs: require('node:fs'), path });
    let shared;
    return Object.freeze({ createTurnEventJournal, sharedTurnEventJournal(paths) {
      if (!shared) {
        const base = paths?.chatHistoryDir || path.join(process.cwd(), 'chat_history');
        shared = createTurnEventJournal({ dir: () => path.join(base, 'turn-events') });
      }
      return shared;
    } });
  });

  // The task-shell object and its variadic callbacks belong to the live JS host.
  // Resolve the addon on construction so loading a consumer still works during bootstrap.
  binding.taskContextHost = { createTaskContextHost(options) {
    const ports = {
      native: getNative(), prefix: binding.SESSION_DELIVERY_SYSTEM_PREFIX,
      scope: payload => binding.providerAttemptRuntime.scopeHostProviderEvent(payload),
      tag: () => binding.unattendedHost.kernel.tag(),
      shellPorts(api, getTaskShells = () => null) {
        Object.assign(api, {
          guardAdmission: (...args) => getTaskShells()?.guardAdmission(...args),
          ownsTaskShell: id => getTaskShells()?.owns(id),
          requiresTaskShell: id => getTaskShells()?.accepts(id),
          dispatchTaskShell: (...args) => getTaskShells().dispatchFromSession(...args),
          sendTaskShellInput: (id, message, shellId) => getTaskShells().sendClientInput(id, message, shellId),
          taskShellChatScope: (id, sessionId) => getTaskShells().chatScope(id, sessionId),
          taskShellChatHistory: (id, options) => getTaskShells().chatHistory(id, options),
          clearTaskShellHistory: (id, sessionId, keep, options) => getTaskShells().clearChatHistory(id, sessionId, keep, options),
          watchTaskShellChat: (id, sessionId, emit) => getTaskShells().watchChatHistory(id, sessionId, emit),
          taskShellContextSeed: (id, fallback, first) => getTaskShells()?.contextSeed(id, fallback, first) ?? fallback,
          prepareTaskContext: (id, options) => getTaskShells()?.prepareContext(id, options),
          taskContextSent: (...args) => getTaskShells()?.contextSent(...args),
          taskContextComplete: (...args) => getTaskShells()?.contextComplete(...args),
          taskShellRecentTasks: (id, receiptId) => getTaskShells()?.recentTasks(id, receiptId) || [],
          taskShellContextTrace: (id, receiptId, options) => receiptId
            ? getTaskShells()?.contextTrace(id, receiptId, options) || null
            : null,
          proposeTaskSeparation: (id, receiptId, result) => getTaskShells()?.proposeSeparation(id, receiptId, result) || null,
          proposeTaskShellAttribution: (id, receiptId, result) => getTaskShells()?.proposeAttribution(id, receiptId, result) || null,
          settleTaskShellAttribution: (id, receiptId, result) => getTaskShells()?.settleAttribution(id, receiptId, result) || null,
        });
      },
    };
    return getNative().taskContextHostApi(ports).createTaskContextHost(options);
  } };

  // The supervisor consumes live Promise, queue and timer ports. Boot migration,
  // persistence and rearming order are handled by the native runtime factory.
  exposeHostApi('unattendedRuntime', () => {
    const unattended = binding.unattendedHost;
    return getNative().unattendedRuntimeApi({ kernel: unattended.kernel, connect({
      persistedSessions, loadHistory, setTaskState, userInputSignalHost, getAuxQueue,
      taskContextHost, waitInjector, deliverInjection, withdrawQueued, triggerPush,
      chatBroadcast, logger, appendMessage, isRunActive = () => false,
      hasQueuedDeliveries = () => false, getRetryNotBefore = () => null,
      getTaskState = () => ({}), getSchedulerStatus = () => null,
      listSessionIds = () => [...persistedSessions.keys()],
    }, { getRecord, persistState }) {
      return unattended.createUnattendedHost({
        getRecord,
        persistState,
        getHistory: id => loadHistory(id),
        setTaskState,
        getPendingQuestion: id => typeof userInputSignalHost.pendingAsync === 'function'
          ? userInputSignalHost.pendingAsync(id) : userInputSignalHost.pending(id),
        getAuxQueue,
        deliver: (...args) => taskContextHost.deliverSessionMessage(...args),
        inject: (id, text, options) => (typeof deliverInjection === 'function'
          ? deliverInjection(id, text, options)
          : waitInjector.injectSystemMsg(id, text, 0, { ...options, unattendedSystem: true })),
        withdrawQueued: typeof withdrawQueued === 'function' ? withdrawQueued : null,
        notify: (...args) => triggerPush(...args),
        broadcast: (...args) => chatBroadcast(...args),
        appendMessage: appendMessage ? (id, message) => appendMessage(id, message) : null,
        hasQueuedDeliveries: id => hasQueuedDeliveries(id),
        isRunActive: id => isRunActive(id) === true,
        getRetryNotBefore: id => getRetryNotBefore(id),
        getTaskState: id => getTaskState(id),
        getSchedulerStatus: id => getSchedulerStatus(id),
        listSessionIds: () => listSessionIds(),
        log: message => logger.log?.(message) || console.log(message),
      });
    } });
  });
};

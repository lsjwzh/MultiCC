'use strict';

// Adapters for live Node handles. Native APIs keep the policies and state;
// these ports can retire as their socket, Promise and timer owners move.
module.exports = function installRuntimePorts(binding, exposeHostApi, getNative, getSessionDto, getApiContract) {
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
    ...require('../routes/session-admin-host'),
    ...require('../routes/task-goal'),
    createSessionQueryService: require('../session/query-service').createSessionQueryService,
    createWorkspaceService: require('../session/workspace-service').createWorkspaceService,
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
      tag: () => require('../unattended/native-host').kernel.tag(),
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
    const unattended = require('../unattended/native-host');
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

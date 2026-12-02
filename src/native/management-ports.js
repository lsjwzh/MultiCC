'use strict';

// These factories load Node-only dependencies lazily, after binding.js has
// exported its API. Each native owner keeps the state for its mounted runtime.
function installManagementPorts(binding, expose) {
  require('./platform-ports').installPlatformPorts(binding, expose);
  const native = binding.getNative;
  expose('quotaSources', () => native().quotaSourcesApi(require('./quota-ports')(binding)));
  // Child-process streams remain Node ports until native supervision owns them.
  // Rust owns probes, bounded jobs, auditing and Express route registration.
  expose('opsTerminal', () => native().opsTerminalApi({
    ...binding.runtimeBridgePorts.make('opsProcess'), platform: process.platform, log: console, get now() { return Date.now; },
    runGit: binding.runtimeBridgePorts.make('opsProcess').execGitFile, refreshEnv: binding.windowsEnv.refresh,
    findGit() {
      if (process.platform === 'win32') binding.windowsEnv.augmentPath(process.env);
      return binding.cliCommands.findExecutableOnPath('git', { isWindows: process.platform === 'win32' });
    },
  }));
  // Node execFile and timers preserve injectable callback/event-loop behavior.
  // Remove these ports when native Agent IPC and process supervision own the handles;
  // all privacy policy, response construction and restart coordination live in Rust.
  expose('macosPrivacy', () => native().macosPrivacyApi({
    platform: process.platform, run: require('node:child_process').execFile, log: console,
    permissionTargets: binding.directories.macPermissionTargets,
    get agentBin() { return process.env.MULTICC_AGENT_BIN || require('node:path').join(require('node:os').homedir(), '.multicc', 'bin', 'multicc-agent'); },
    get uid() { return process.getuid?.(); }, delay: ms => new Promise(resolve => setTimeout(resolve, ms)),
    realpath: require('node:fs').realpathSync, resolve: require('node:path').resolve,
    provision: logger => binding.macosAgentProvision.sharedMacosAgentProvisioner({
      rootDir: require('node:path').join(__dirname, '..', '..'), logger,
    }),
  }));
  // Injectable Node child processes, streams, timers and environment owners remain
  // ports until native supervisors own these handles. All route/job policy is Rust.
  expose('developerTools', () => native().developerToolsApi({
    platform: process.platform, run: require('node:child_process').execFile,
    spawnProcess: require('node:child_process').spawn, log: console,
    portableGit: binding.portableGit, refreshEnv: binding.windowsEnv.refresh,
    childEnv: () => binding.outbound.getChildProxyEnv(process.env),
    findExecutable: binding.cliCommands.findExecutableOnPath, setTimeout, clearTimeout,
  }));
  // Express and live session callbacks remain ports until HTTP/session owners migrate.
  expose('subagentDefaultsHost', () => native().subagentDefaultsHostApi({
    native: native(), assign: binding.assignHostProperty, sanitize: binding.getPublicSafety().sanitizePublicText,
    isLocal: binding.requestLocality.isLocalRequest,
  }));
  // Live session callbacks retain Node identity until the session owner migrates.
  // Rust owns detachment sequencing; this factory only injects the desired view.
  expose('providerForceDetach', () => native().providerForceDetachApi({
    desiredSession: binding.pendingDesiredSession,
  }));
  // Live PATCH callbacks retain session/stream identity until their owners migrate.
  // Rust owns reassignment policy, bounded results and serial Promise sequencing.
  expose('providerReassign', () => native().providerReassignApi({
    sanitize: binding.getPublicSafety().sanitizePublicText,
  }));
  // Express objects are passed directly to native handlers (no Node route policy).
  expose('providersHostRoutes', () => native().providersHostRoutesApi({
    native: native(), binding, safety: binding.getPublicSafety(), quota: binding.getQuotaBarView(),
    detachProviderReferences: binding.providerForceDetach.detachProviderReferences,
    reassignProviderSessions: binding.providerReassign.reassignProviderSessions,
  }));
  // Node filesystem SDK ports preserve synchronous error objects and Buffer/path
  // semantics; fs.promises performs all search IO off the event loop. Rust owns
  // traversal, policy, edits and audit order. Remove SDK ports once the native IO
  // ABI preserves these legacy errors; remove execFile with process supervision.
  expose('doctorTools', () => native().doctorToolsApi({
    fs: require('node:fs'), path: require('node:path'), process,
    run(argv, cwd) {
      return new Promise(resolve => require('node:child_process').execFile(argv[0], argv.slice(1), {
        windowsHide: true, cwd, timeout: 15000, maxBuffer: 2 * 1024 * 1024,
        env: { ...process.env, LC_ALL: 'C', GIT_TERMINAL_PROMPT: '0' },
      }, (err, stdout, stderr) => resolve({ code: err ? (err.code ?? 1) : 0,
        stdout: String(stdout || ''), stderr: String(stderr || '') })));
    },
  }));
  expose('doctorLlmLoop', () => native().doctorLlmLoopApi({
    createPost: binding.runtimeBridgePorts.make('doctorPost').createPost,
    parseResponsesStream: binding.auxHttp.parseResponsesStream,
  }));
  // Environment probing remains a port until its owner migrates; run
  // admission, state, snapshot sequencing, cancellation and issue policy are Rust.
  expose('doctorService', () => native().doctorServiceApi({
    process, homedir: require('node:os').homedir, join: require('node:path').join,
    randomBytes: require('node:crypto').randomBytes,
    createTools: binding.doctorTools.createDoctorTools,
    redact: binding.doctorTools.redact, loop: binding.doctorLlmLoop.runToolLoop,
    createEnvironment: binding.environmentDoctor.createEnvironmentDoctor,
    httpTarget: native().doctorHttpTarget,
    probe: () => {
      const { probeEnv, execShell } = binding.opsTerminal;
      return probeEnv(execShell, process.platform);
    },
    version: () => { try { return require('../../package.json').version; } catch (_) { return '?'; } },
  }));
  // Express registration and caller-owned live callbacks remain ports until their
  // owners migrate. Dispatch, response capture and error policy are native.
  expose('taskRoutesHost', () => native().taskRoutesHostApi({
    isLocal: binding.requestLocality.isLocalRequest,
    responseStatus: binding.taskPlanningRoutes.responseStatus,
  }));
  // Lazy native-owner wiring only. Caller-owned live store callbacks remain
  // ports until their stores migrate; aggregation and error policy are Rust.
  expose('taskGraphRoutes', () => native().taskGraphRoutesApi({
    taskDirId: binding.taskBoardCore.taskDirId,
    sanitizePublicText: binding.getPublicSafety().sanitizePublicText,
  }));
  // Node owns timer/UUID/Buffer handles; orchestration, DTO policy and all
  // state transitions are native. These ports retire with the Node event loop.
  expose('taskOrchestration', () => native().taskOrchestrationApi({
    binding, setTimeout, clearTimeout, setInterval, clearInterval, queueMicrotask, Buffer,
    randomUUID: require('node:crypto').randomUUID,
  }));
  expose('sessionQueries', () => native().sessionQueriesApi({
    addon: native(), dto: binding.getSessionDto(),
  }));
  expose('unattendedHost', () => native().unattendedAdapterApi({
    addon: native(), setTimeout, clearTimeout, setImmediate,
  }));
  expose('taskShellHost', () => {
    const shell = binding.taskShellPorts;
    const runtime = binding.taskOrchestration.runtime;
    return native().taskShellOwnerApi({
      createRuntime: runtime.createTaskShellRuntime, failure: runtime.failure, cleanError: runtime.cleanError,
      createStore: shell.store.createTaskShellStore, createCandidates: binding.createCandidateStore,
      createWorkspace: shell.workspace.createShellWorkspaceHost,
      createTransfer: shell.transfer.createSeparationTransfer,
      createSettings: binding.taskDomainHost.createAttributionSettingsFromEnv,
      createOperations: binding.taskOrchestration.operations.createTaskOperations,
      createDecisions: binding.taskOrchestration.decisions.createAttributionDecisions,
      snapshotHistory: binding.taskShellContext.snapshotHistory,
      taskDirId: binding.taskBoardCore.taskDirId, resolveTask: binding.taskBoardCore.resolveTask,
      taskDomainAsync: binding.taskDomainHost.taskDomainAsync,
      isTerminalLetter: binding.classifyVocab.isTerminalLetter,
      rollback: binding.gitService.gitWorktreeRollbackCreate,
      execFile: require('node:util').promisify(require('node:child_process').execFile),
      uuid: require('node:crypto').randomUUID,
      collectIndex: shell.index.collectTaskIndex,
      clearHistory: shell.history.clearShellHistory, historyPage: shell.history.shellHistoryPage,
      watchHistory: shell.history.watchShellHistory,
      createArtifactsMemo: shell.artifacts.createArtifactsMemo,
      collectArtifacts: shell.artifacts.collectTaskArtifacts, artifactFileExists: shell.artifacts.artifactFileExists,
      listDocs: () => binding.docsRegistry.list(),
      isLocal: binding.requestLocality.isLocalRequest,
      setTimeout, clearTimeout, setInterval, clearInterval,
    });
  });
  // Only lazy native-owner wiring remains here. Live store/read callbacks are
  // supplied by the caller until those stores migrate; graph policy is Rust.
  expose('taskGraphContext', () => native().taskGraphContextApi({
    hash: binding.taskShellContext.hash, estimateTokens: binding.taskShellContext.estimateTokens,
    relevance: binding.getContextSelection().relevance, selectContext: binding.getContextSelection().selectContext,
    rank: native().rankTaskContextCandidates, relatedTaskGroup: binding.taskBoardCore.relatedTaskGroup,
  }));
  // Live session stores, queued history writes and hibernation locks remain host
  // ports until their owners migrate. Rust owns all lifecycle decisions and async
  // sequencing; the existing native Git service keeps process IO asynchronous.
  expose('taskLifecycleHost', () => native().taskLifecycleApi({
    git: binding.gitService,
    isOpenRunState: binding.classifyVocab.isOpenRunState,
    taskDirId: binding.taskBoardCore.taskDirId,
  }));
  // Node ports preserve injected filesystem errors, shared child stdio descriptors
  // and ChildProcess event delivery. Retire with the injectable process/fs API.
  expose('detached', () => native().detachedApi({
    fs: require('node:fs'), path: require('node:path'), process, crypto: require('node:crypto'),
    homedir: require('node:os').homedir, spawn: require('node:child_process').spawn,
    kill: process.kill.bind(process),
    defaultRoot: binding.appPaths.createPaths({ dataDir: process.env.MULTICC_DATA_DIR }).detachedDir,
  }));

  // Host URL/String semantics and native durable-writer ABI are preserved. No Node
  // share business logic remains; these ports retire with the synchronous host API.
  binding.createSessionShareStore = function createSessionShareStore({ dataDir = process.env.MULTICC_DATA_DIR } = {}) {
    return native().sessionShareApi({
      file: binding.appPaths.createPaths({ dataDir }).sharesFile,
      write: binding.runtimeSecurity.atomicWriteJson,
      equal: binding.authSecurity.timingSafeEqualText,
      crypto: require('node:crypto'),
    });
  };
  expose('share', () => binding.createSessionShareStore());
  // Child-process streams and injected runners remain Node ports; remove this
  // adapter when the CLI process owner migrates. Rust owns slot commands,
  // credential adoption, scheduling, locking and failure handling. fs.promises
  // keeps directory scans off the event loop; security writes use the existing
  // native runtimeSecurity owner (including its synchronous persistence contract).
  expose('claudeAccountsRefresh', () => native().claudeAccountRefreshApi({
    process, path: require('node:path'), fs: require('node:fs').promises,
    username: () => require('node:os').userInfo().username,
    now: Date.now, random: Math.random,
    security: binding.runtimeSecurity,
    parseCredentials: binding.claudeCliUsage.parseCredentials,
    isCliCopy: binding.officialAccounts.isCliCopy,
    planExpired: binding.planClaudeExpiredRefresh,
    createRefresher: binding.claudeOAuthRefresh.createClaudeOAuthRefresher,
    maxProbes: binding.claudeOAuthRefresh.DEFAULT_MAX_PROBES_PER_WINDOW,
    run(file, args, { timeoutMs, cwd, env, input } = {}) {
      return new Promise(resolve => {
        const child = require('node:child_process').execFile(file, args, {
          cwd, env, timeout: timeoutMs, killSignal: 'SIGKILL', maxBuffer: 1024 * 1024, windowsHide: true,
        }, (error, stdout, stderr) => resolve({
          code: error ? (Number.isInteger(error.code) ? error.code : 1) : 0,
          stdout: String(stdout || ''), stderr: String(stderr || ''),
          timedOut: !!(error && error.killed), error: error ? error.message : null,
        }));
        if (input != null && child.stdin) child.stdin.end(input);
      });
    },
  }));
  // Node supplies its platform path rules, descriptor/URL reads and existing
  // profile transport. Rust owns the reminder state and account matching.
  expose('officialCliLogin', () => native().officialCliLoginApi({
    process, path: require('node:path'), homedir: require('node:os').homedir,
    readFile: file => require('node:fs').readFileSync(file, 'utf8'),
    fetch: binding.outbound.outboundFetch,
    readClaude: () => binding.claudeCliUsage.readCliCredentials(),
    get fetchProfile() { return binding.claudeOfficialOAuth.fetchProfile; },
  }));
  const captured = family => native().capturedRoutesApi({
    addon: native(),
    crypto: require('node:crypto'),
    isLocal: binding.requestLocality.isLocalRequest,
    createCaptureApp: require('./release-history-ports').createCaptureApp,
    mountShareRoutes: (app, deps) => binding.shareRoutes.mountShareRoutes(app, deps),
    homedir: require('node:os').homedir,
    readLoginFile: (home, suffix) => require('node:fs').readFileSync(
      require('node:path').join(home, '.commandcode', suffix), 'utf8'),
    ensureHome: home => require('node:fs').mkdirSync(home, { recursive: true, mode: 0o700 }),
    get isKeyAccountCli() { return binding.cliKeyAccounts.isKeyAccountCli; },
    get releaseCliAccountReferences() { return binding.cliKeyAccounts.releaseCliAccountReferences; },
  }, family);
  expose('claudeOAuthRoutes', () => native().claudeOauthRoutesApi({ addon: native() }));
  expose('cliAuthRoutes', () => native().cliAuthRoutesApi({
    auth: family => family === 'kimi' ? binding.kimiAuth : binding.zcodeAuth,
    getBrowser: () => binding.quotaSources.managed.getManagedQuotaBrowser(),
  }));
  expose('accountRoutesHost', () => captured('account-routes'));
  expose('sessionGitRuntime', () => native().sessionGitRuntimeApi({
    addon: native(), join: require('node:path').join,
    mountHost: (app, deps) => binding.sessionGitHost.mountSessionGitHostRoute(app, deps),
  }));
  expose('sessionRoutesHost', () => captured('session-routes'));
  expose('shareMachinesHost', () => captured('share-machines'));
  expose('officialAccountRoutes', () => {
    const egress = binding.egressFetch;
    return native().officialAccountRoutesApi({
      oauth: family => family === 'codex' ? binding.codexOfficialOAuth : binding.claudeOfficialOAuth,
      createEgress: egress.createAccountEgressFetch,
      parseBinding: egress.parseEgressBinding,
      registerReader: binding.accountReader.registerAccountSubscriptionReader,
      accountProviderId: binding.officialCatalog.accountProviderId,
      officialAccountIdFromProvider: binding.officialAccounts.officialAccountIdFromProvider,
      fetch: binding.outbound.outboundFetch,
      modelCatalog: () => binding.codexModelCatalog.defaultRuntime,
    });
  });
  expose('accountCredentials', () => native().accountCredentialReaderApi({
    credential: binding.providerCredentials.credential,
    readCli: options => binding.claudeCliUsage.readCliCredentials(options),
    withTimeout(job, ms) {
      let timer;
      const deadline = new Promise((_, reject) => {
        timer = setTimeout(() => reject(new Error('delegated refresh timed out after ' + ms + 'ms')), ms);
      });
      return Promise.race([job, deadline]).finally(() => clearTimeout(timer));
    },
  }));
  // Express/live supervisor handles remain Node ports until those transports
  // migrate. All orchestration relay decisions and registration are Rust-owned.
  expose('orchestrationRoutesHost', () => native().orchestrationHostApi({
    addon: native(), isLocal: binding.requestLocality.isLocalRequest,
    getLimits: () => binding.unattendedHost.kernel.LIMITS,
  }));
  // Node owns the supervisor child process, process environment and event loop.
  // Remove these ports when the Rust supervisor owns the host shutdown callback
  // and timers; admission, rollback, DTOs and route mounting already live in Rust.
  expose('serverRestartRoute', () => native().serverRestartRouteApi({
    process, console, setTimeout: (...args) => setTimeout(...args),
    setImmediate: (...args) => setImmediate(...args),
    scheduleRestart: binding.serverRestart.scheduleRustRestart,
  }));
  // Existing updater owns Node child events, proxy SDK and filesystem launch ports.
  // Node retains process/console identity while Rust owns update policy;
  // all update-route admission, state, rollback and HTTP DTOs are native now.
  expose('updateRoute', () => native().updateRouteApi({
    process, console, ...binding.updateRunner,
    resolveVersionInfo: binding.releaseHistoryHost.resolveVersionInfo,
  }));
  // Express parsers and live host callbacks remain ports until the gateway owns
  // these transports/stores. Validation, mounting and async admission are Rust.
  expose('authRuntime', () => native().authRuntimeApi({
    getNative: native, isGatewayChild: binding.gatewayChild.isGatewayChild,
  }));
  // Node supplies startup paths and the live state registry until Rust owns both.
  expose('skills', () => {
    const path = require('node:path');
    const { homedir } = require('node:os');
    return native().skillsApi({
      state: binding.stateContainer, homedir, cwd: () => process.cwd(),
      repo: path.resolve(__dirname, '../..'), claudeHome: path.join(homedir(), '.claude'),
    });
  });
  // Node ports supply its timer handles, crypto Buffer and lazy SDK/module loading.
  // Remove these ports once the corresponding integrations have native owners;
  // defaults, reader caching, queue driving, settling and Express mounting live in Rust.
  expose('opencodeContext', () => native().opencodeContextHost({
    env: process.env, homedir: require('node:os').homedir, join: require('node:path').join, getNative: native,
    get cliSwitchState() { return binding.cliSwitchState; },
    checkpointId: () => 'checkpoint_' + require('node:crypto').randomBytes(8).toString('hex'),
  }));
  expose('chatHistoryRuntime', () => native().chatHistoryRuntimeApi({
    native: native(), serviceApi: binding.chatHistoryService,
    sanitizePublicText: binding.getPublicSafety().sanitizePublicText,
    defaultCheckpoint: binding.cliSwitchState.buildHandoffCheckpoint,
    randomBytes: require('node:crypto').randomBytes, setImmediate, setTimeout, clearTimeout,
    pruning: () => binding.getTranscriptPruning(),
    createReader: options => binding.opencodeContext.createOpencodeContextReader(options),
  }));
  expose('agentResources', () => native().agentResourcesApi({}));
  expose('vaultRoutesHost', () => native().vaultRoutesHostApi(binding.requestLocality.isLocalRequest));
  // Express owns raw body parsing. Node supplies Buffer coercions, entropy and
  // OpenSSL's extended GCM IV/tag compatibility until the gateway owns binary
  // transport and those legacy formats can use the native implementation.
  expose('sessionBundleRoutes', () => native().sessionBundleApi({
    addon: native(), raw: require('express').raw,
    Buffer, crypto: require('node:crypto'), path: require('node:path'), os: require('node:os'),
    // Non-string legacy JSON entries use the filesystem SDK's data validation.
    writeLegacyFile: require('node:util').promisify(require('node:fs').writeFile),
    git: binding.gitService,
    createHandoffEnvService: binding.handoffEnv.createHandoffEnvService,
    builtinRuleText: binding.builtinMemoryRules.DOCS_REGISTRY_RULE,
  }));
  // Express, live process/stream handles and Node timers are injected ports.
  // Remove these ports when the gateway and native supervisors own those handles;
  // all session lifecycle decisions, persistence callbacks and ordering are Rust.
  // Node supplies process.env and os.homedir until native bootstrap owns host defaults.
  // Provider callbacks/logger remain live injected handles; Rust owns their composition.
  expose('nativeSessionGuard', () => native().nativeSessionGuardHost({ addon: native(), env: process.env, homedir: require('node:os').homedir }));
  expose('codexRolloutGuard', () => native().codexRolloutHost({ addon: native(), env: process.env, homedir: require('node:os').homedir }));
  expose('sessionLifecycle', () => native().sessionLifecycleApi({
    addon: native(), console, clearInterval,
    createGuard: binding.codexRolloutGuard.createCodexRolloutGuard,
  }));
  // Express, persistence and the live stream remain host-owned. The crypto
  // port supplies fork IDs until their entropy source moves into Rust.
  expose('sessionProfileRoutes', () => native().sessionProfileApi({
    addon: native(), assign: binding.assignHostProperty, crypto: require('node:crypto'),
    nameOf: binding.cliCapability.nameOf,
    normalizeMemory: binding.memoryRuntime.normalizeManualMemory,
    taskShortCode: binding.taskDomainHost.taskShortCode,
    isGoalState: binding.classifyVocab.isGoalState, staleness: binding.auxVerdictStaleness,
    selectionKey: binding.autoProviderConfig.selectionKey,
    selectionDto: binding.autoProviderConfig.providerSelectionDto,
    validateSelection: binding.autoProviderConfig.validateProviderSelection,
    primaryCandidate: binding.autoProviderConfig.primaryProviderCandidate,
    mergeAccounts: binding.cliKeyAccounts.mergeCliAccountsPatch,
    releaseAccounts: binding.cliKeyAccounts.releaseCliAccountReferences,
    retainAccounts: binding.cliKeyAccounts.retainExistingCliAccounts,
    sharedStore: binding.cliKeyAccounts.sharedCliKeyAccountStore,
    vendorOf: binding.nativeVendor.nativeVendorOf, vendorName: binding.nativeVendor.nativeVendorName,
    openCodeId: binding.getNativeOpenCodeCatalog().nativeOpenCodeId,
    openCodeName: binding.getNativeOpenCodeCatalog().nativeOpenCodeName,
  }));
  expose('sessionCreateRoutes', () => native().sessionCreateRoutesApi({
    uuid: require('node:crypto').randomUUID,
    vendor: binding.getVendorLogin().vendorLoginForCli,
    mergeAccounts: binding.cliKeyAccounts.mergeCliAccountsPatch,
    sharedStore: binding.cliKeyAccounts.sharedCliKeyAccountStore,
  }));
  expose('balanceRoutesHost', () => native().balanceRoutesHostApi({
    isLocal: binding.requestLocality.isLocalRequest,
    outboundFetch: binding.outbound.outboundFetch,
    url: native().providerBalanceUrl,
    path: native().providerBalancePath,
    codexAuth: binding.readCodexAuth,
    peek: id => binding.accountCredentials.createClaudeAccountCredentialService({
      accounts: binding.officialAccounts.createOfficialAccountStore(),
    }).peekAccountToken(id),
    cliAuth: () => binding.claudeCliUsage.readCliCredentials(),
    refresh: options => binding.usageLimitPoller.runCodexAuthRefresh(options),
    snapshot: binding.providerLimitSnapshot,
    sanitize: binding.getPublicSafety().sanitizePublicText,
    get virtualProvider() { return binding.virtualProvider; },
    checkEgress: provider => binding.egressIpPolicy.checkEgressIpAllowed(provider),
  }));
  expose('quotaRoutesHost', () => native().quotaRoutesHostApi({
    isLocal: binding.requestLocality.isLocalRequest,
    defaultDeps: () => quotaPorts(binding),
  }));
}
module.exports = { installManagementPorts };

function quotaPorts(binding) {
  const { sharedPriceTable } = binding.priceTable;
  const { opencode, qoder, codex, kimi, claude, aliyun, managed } = binding.quotaSources;
  const ark = binding.getArkQuotaHost();
  const queue = binding.claudeUsageQueue;
  const barState = binding.claudeBarState;
  return {
    priceTable: sharedPriceTable(),
    fetchOpenCodeUsage: opencode.fetchOpenCodeUsage,
    fetchQoderUsage: qoder.fetchQoderUsage,
    fetchCodexUsage: codex.fetchCodexUsage,
    fetchArkUsage: ark.fetchArkUsage,
    fetchKimiUsage: kimi.fetchKimiUsage,
    fetchAliyunUsage: aliyun.fetchAliyunUsage,
    loginUrl: {
      opencode: opencode.OPENCODE_AUTH_URL,
      qoder: qoder.LOGIN_PAGE_URL,
      kimi: kimi.KIMI_SUBSCRIPTION_URL,
      claude: claude.CLAUDE_USAGE_URL,
      aliyun: aliyun.ALIYUN_CONSOLE_URL,
    },
    openLogin: url => managed.getManagedQuotaBrowser().openVisibleLogin(url),
    resolveAccountAuthFile: null,
    resolveArkcliBin: ark.resolveArkcliBin,
    installArkcli: ark.installArkcli,
    spawn: require('node:child_process').spawn,
    loadSavedCookies: qoder.loadSavedCookies,
    rememberKimiBalance: kimi.rememberKimiBalance,
    lastKimiBalance: kimi.lastKimiBalance,
    claudeUsageKey: queue.claudeUsageKey,
    readClaudeUsage: queue.readClaudeUsage,
    enqueueClaudeUsage: queue.enqueueClaudeUsage,
    readClaudeLive: barState.readClaudeLive,
    codexFetch: undefined,
    arkUsageDeps: {},
    kimiUsageDeps: {},
    aliyunUsageDeps: {},
    recordVendor: null,
    recordClaude: null,
    quotaBarCache: null,
    now: () => Date.now(),
  };
}

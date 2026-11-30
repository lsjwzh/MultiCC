'use strict';

// These factories load Node-only dependencies lazily, after binding.js has
// exported its API. Each native owner keeps the state for its mounted runtime.
function installManagementPorts(binding, expose) {
  const native = binding.getNative;
  const captured = family => native().capturedRoutesApi({
    addon: native(),
    crypto: require('node:crypto'),
    isLocal: binding.requestLocality.isLocalRequest,
    createCaptureApp: require('./release-history-ports').createCaptureApp,
    mountShareRoutes: (app, deps) => require('../routes/share').mountShareRoutes(app, deps),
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
    getBrowser: () => require('../quota-managed-browser').getManagedQuotaBrowser(),
  }));
  expose('accountRoutesHost', () => captured('account-routes'));
  expose('sessionGitRuntime', () => native().sessionGitRuntimeApi({
    addon: native(), join: require('node:path').join,
    mountHost: (app, deps) => require('../routes/session-git-host').mountSessionGitHostRoute(app, deps),
  }));
  expose('sessionRoutesHost', () => captured('session-routes'));
  expose('shareMachinesHost', () => captured('share-machines'));
  expose('officialAccountRoutes', () => {
    const egress = require('../network/egress-fetch');
    return native().officialAccountRoutesApi({
      oauth: family => family === 'codex' ? require('../codex-auth/official-oauth') : binding.claudeOfficialOAuth,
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
    getLimits: () => require('../unattended/native-host').kernel.LIMITS,
  }));
  // Node owns the supervisor child process, process environment and event loop.
  // Remove these ports when the Rust supervisor owns the host shutdown callback
  // and timers; admission, rollback, DTOs and route mounting already live in Rust.
  expose('serverRestartRoute', () => native().serverRestartRouteApi({
    process, console, setTimeout: (...args) => setTimeout(...args),
    setImmediate: (...args) => setImmediate(...args),
    scheduleRestart: require('../server-restart').scheduleRustRestart,
  }));
  // Existing updater owns Node child events, proxy SDK and filesystem launch ports.
  // Remove this bridge when update-runner's process/IO lifecycle moves to Rust;
  // all update-route admission, state, rollback and HTTP DTOs are native now.
  expose('updateRoute', () => native().updateRouteApi({
    process, console, ...require('../update-runner'),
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
  expose('chatHistoryRuntime', () => native().chatHistoryRuntimeApi({
    native: native(), serviceApi: binding.chatHistoryService,
    sanitizePublicText: binding.getPublicSafety().sanitizePublicText,
    defaultCheckpoint: binding.cliSwitchState.buildHandoffCheckpoint,
    randomBytes: require('node:crypto').randomBytes, setImmediate, setTimeout, clearTimeout,
    pruning: () => binding.getTranscriptPruning(),
    createReader: options => require('../chat/opencode-context').createOpencodeContextReader(options),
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
    createHandoffEnvService: require('../session/handoff-env').createHandoffEnvService,
    builtinRuleText: binding.builtinMemoryRules.DOCS_REGISTRY_RULE,
  }));
  // Express, live process/stream handles and Node timers are injected ports.
  // Remove these ports when the gateway and native supervisors own those handles;
  // all session lifecycle decisions, persistence callbacks and ordering are Rust.
  expose('sessionLifecycle', () => native().sessionLifecycleApi({
    addon: native(), console, clearInterval,
    createGuard: require('../chat/codex-rollout-guard').createCodexRolloutGuard,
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
    mountAgy: (app, deps) => binding.accountRoutesHost.mountAgyAccountRoutes(app, deps),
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
  const { sharedPriceTable } = require('../pricing/price-table');
  const opencode = require('../routes/opencode-quota');
  const qoder = require('../routes/qoder-quota');
  const codex = require('../routes/codex-quota');
  const ark = binding.getArkQuotaHost();
  const kimi = require('../routes/kimi-quota');
  const claude = require('../routes/claude-usage-quota');
  const aliyun = require('../routes/aliyun-quota');
  const { getManagedQuotaBrowser } = require('../quota-managed-browser');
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
    openLogin: url => getManagedQuotaBrowser().openVisibleLogin(url),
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

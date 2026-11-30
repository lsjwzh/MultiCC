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
  expose('agentResources', () => native().agentResourcesApi({}));
  expose('vaultRoutesHost', () => native().vaultRoutesHostApi(binding.requestLocality.isLocalRequest));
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

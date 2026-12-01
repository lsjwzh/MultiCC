'use strict';
const path = require('node:path');
const fs = require('node:fs');
const os = require('node:os');

function installProviderCliPorts(binding, exposeHostApi) {
  const { getNative } = binding;
  // CPR and the SDKs are loaded on demand, after the provider binding is initialized.
  exposeHostApi('rustCpr', () => getNative().cprHostApi({
    ...require('./cpr-stream-ports'), process, native: getNative(),
    get virtualProvider() { return binding.virtualProvider; },
    get codexRelay() { return binding.codexOfficialRelay; },
    get claudeUsage() { return binding.claudeCliUsage; },
  }));
  exposeHostApi('providerRouterRuntime', () => getNative().providerRouterRuntimeApi({
    path, process,
    get routerPort() { return binding.providerRouterPort; },
    get rustCpr() { return binding.rustCpr; },
    get keyAccountApi() { return binding.cliKeyAccounts; },
    get adapters() { return binding.providerRouterAdapter; },
    get providerBinding() { return binding.providerBinding; },
    get vendorNativeSet() { return binding.nativeVendor.VENDOR_NATIVE_SET; },
    get agyAccounts() { return binding.agyAccounts; },
    get proxyPolicy() { return binding.proxyPolicy; },
    get globalProxy() { return binding.globalProxy; },
    loadRouter: () => require('cli-provider-router'),
    packageVersion: () => require('cli-provider-router/package.json').version,
  }));

  // Preserve the public Error subclass and instanceof identity across the N-API boundary.
  class ProviderRouterPortError extends Error {
    constructor(message, code) {
      super(message);
      this.name = 'ProviderRouterPortError';
      this.code = code || 'PROVIDER_ROUTER_PORT_ERROR';
    }
  }
  exposeHostApi('providerRouterPort', () => getNative().providerRouterPortApi({
    path, crypto: require('node:crypto'), PortError: ProviderRouterPortError,
    get providerBinding() { return binding.providerBinding; },
    get usageObserved() { return binding.usageObserved; },
    get proxyGuard() { return binding.providerProxyGuard; },
    get oauthRecovery() { return binding.providerOAuthRecovery; },
    get codexTrace() { return binding.codexProxyTrace; },
    get officialRelay() { return binding.codexOfficialRelay; },
    get historyHooks() { return binding.codexHistoryHooks; },
    get quotaBridge() { return binding.claudeQuotaBridge; },
  }));

  // Native code owns retry eligibility and buffering. Node supplies the stream
  // and async-iterator interfaces required by Express and cli-provider-router.
  exposeHostApi('providerOAuthRecovery', () => getNative().providerOauthRecoveryApi({
    AsyncLocalStorage: require('node:async_hooks').AsyncLocalStorage, Buffer,
    responseStream(res, options, writeHead) {
      const sink = new (require('node:stream').Writable)(options);
      Object.defineProperty(sink, 'headersSent', { get: () => res.headersSent });
      sink.writeHead = (...args) => writeHead(args);
      return sink;
    },
    requestStream(req, replay, capture) {
      return new Proxy(req, { get(target, key) {
        if (key === Symbol.asyncIterator) return async function* () {
          if (replay) { yield* replay; return; }
          for await (const chunk of target) { capture(chunk); yield chunk; }
        };
        const value = Reflect.get(target, key, target);
        return typeof value === 'function' ? value.bind(target) : value;
      } });
    },
  }));

  class ProviderProxyAdmissionError extends Error {
    constructor(detail = {}) {
      super('provider route attempt is no longer active');
      this.name = 'ProviderProxyAdmissionError';
      this.code = 'PROVIDER_PROXY_ADMISSION_REJECTED';
      for (const key of ['providerId', 'sessionId', 'role', 'reason']) {
        if (detail[key]) this[key] = detail[key];
      }
    }
  }
  exposeHostApi('providerProxyGuard', () => getNative().providerProxyGuardApi({
    AdmissionError: ProviderProxyAdmissionError,
    AsyncLocalStorage: require('node:async_hooks').AsyncLocalStorage,
    get connectWatch() { return binding.modelConnectWatch; },
    get trace() { return binding.codexProxyTrace; },
    get outcome() { return binding.proxyOutcome; },
    get stallWatch() { return binding.providerStallWatch; },
  }));

  // Node supplies response methods with their original receivers and child-process handles.
  exposeHostApi('providerStallWatch', () => getNative().providerStallWatchApi({
    native: getNative(), Buffer, performance: require('node:perf_hooks').performance,
    get outcome() { return binding.proxyOutcome; },
    createModelStreamProgress: binding.createModelStreamProgress,
    observeResponse(res, onWrite, finish, disconnect) {
      const write = res.write;
      if (typeof write === 'function') res.write = function (...args) {
        onWrite(args[0]); return write.apply(this, args);
      };
      const end = res.end;
      if (typeof end === 'function') res.end = function (...args) {
        finish(); return end.apply(this, args);
      };
      if (typeof res.once === 'function') {
        res.once('finish', finish); res.once('close', disconnect); res.once('error', disconnect);
      }
    },
    processStopper: schedule => (proc, graceMs) => {
      try { proc.kill('SIGTERM'); } catch (_) {}
      const timer = schedule(() => {
        if (proc.exitCode == null && proc.signalCode == null) { try { proc.kill('SIGKILL'); } catch (_) {} }
      }, graceMs);
      timer?.unref?.();
      proc.once?.('exit', () => clearTimeout(timer));
    },
  }));

  exposeHostApi('cliKeyAccounts', () => getNative().cliKeyAccountsApi({
    path, fs: require('node:fs'), crypto: require('node:crypto'),
    official: binding.officialAccounts, security: binding.runtimeSecurity,
    capability: binding.cliCapability, agy: binding.agyAccounts,
  }));

  exposeHostApi('sessionProbe', () => {
    const os = require('node:os');
    const native = getNative();
    function opencodeDbPath(env = process.env) {
      return path.join(env.XDG_DATA_HOME || path.join(os.homedir(), '.local', 'share'), 'opencode', 'opencode.db');
    }
    function resumeId(cli, state) {
      const id = cli === 'claude' ? state?.streamSessionId || state?.cliSessionId : state?.cliSessionId;
      return id ? String(id) : null;
    }
    function probe(cli, state, opts, async) {
      const env = opts.env || process.env;
      const id = resumeId(cli, state);
      if (!id || env.MULTICC_NATIVE_SESSION_PROBE === '0') return null;
      const input = JSON.stringify({ cli: String(cli), id, home: opts.homeDir || os.homedir(),
        claudeConfig: env.CLAUDE_CONFIG_DIR || null, codexHome: env.CODEX_HOME || null,
        dbPath: opts.dbPath === undefined ? opencodeDbPath() : opts.dbPath });
      return async && !opts.fs ? native.nativeSessionProbeAsync(input) : native.nativeSessionProbeSync(input, opts.fs);
    }
    return { opencodeDbPath, resumeId,
      opencodeSessionExists: (id, { dbPath = opencodeDbPath() } = {}) => id && dbPath ? native.opencodeSessionProbe(dbPath, String(id)) : null,
      nativeSessionExists: (cli, state, opts = {}) => probe(cli, state, opts, false),
      nativeSessionExistsAsync: (cli, state, opts = {}) => probe(cli, state, opts, true),
    };
  });

  // Node-only ports preserve injected child processes, streams, filesystem mocks
  // and CommonJS package lookup. Remove these when their callers and transports
  // move out of the Node isolate; all lifecycle/route decisions are Rust-owned.
  exposeHostApi('cliTools', () => getNative().cliToolsHostApi({
    addon: getNative(), binding, capability: binding.cliCapability,
    path, fs, os, process, crypto: require('node:crypto'),
    childProcess: require('node:child_process'),
    upstream: require('../cli/cli-upstream-version'),
    envFile: path.join(__dirname, '..', '..', '.env'),
    versionTimeout: Number(process.env.CLI_VERSION_TIMEOUT_MS || 8000),
    declaredEngine: () => require('../../package.json').dependencies?.['@anthropic-ai/claude-agent-sdk'],
  }));

  // Express callbacks and live session/process handles still belong to Node.
  // Rust owns switch orchestration; remove this binding when those owners leave the isolate.
  exposeHostApi('cliSwitchHost', () => getNative().cliSwitchHostApi(binding));

  exposeHostApi('cliSwitch', () => getNative().cliSwitchPortsApi({
    native: getNative(), capability: binding.cliCapability,
    installSpecs: binding.cliTools.OFFICIAL_INSTALL_SPECS,
    mountHost: binding.cliSwitchHost.createSwitchHost,
    handoffId: () => 'handoff_' + require('node:crypto').randomBytes(8).toString('hex'),
    appendNotice(options, sessionId, message, fromCli, toCli) {
      const log = options.logger || console;
      const failed = error => log.warn?.('chat_cli_switch_notice_persist_failed',
        { sessionId, fromCli, toCli, message: error?.message || String(error) });
      try {
        const saved = options.appendMessage(sessionId, message);
        if (saved && typeof saved.then === 'function') saved.then(value => {
          if (value === false) log.warn?.('chat_cli_switch_notice_not_persisted', { sessionId, fromCli, toCli });
        }, failed);
      } catch (error) { failed(error); }
    },
  }));
  exposeHostApi('sessionPolicy', () => getNative().sessionPolicyApi({
    fs, path, process, homedir: os.homedir, pollCodexSessionId,
    native: getNative(), capability: binding.cliCapability, claudeModels: binding.claudeModels,
    readTail(fs, file, cap) {
      const fd = fs.openSync(file, 'r');
      try {
        const size = fs.fstatSync(fd).size, length = Math.min(size, cap), buffer = Buffer.alloc(length);
        fs.readSync(fd, buffer, 0, length, size - length);
        return buffer.toString('utf8');
      } finally { fs.closeSync(fd); }
    },
  }));
}

function pollCodexSessionId(lookup, isCurrent, finish) {
  let ticks = 0;
  let scanning = false;
  const timer = setInterval(async () => {
    if (!isCurrent()) { clearInterval(timer); return; }
    if (++ticks === 30) clearInterval(timer);
    if (scanning) return;
    scanning = true;
    let captured;
    try { captured = await lookup(); }
    catch (error) {
      clearInterval(timer);
      if (isCurrent()) finish(null, error);
      return;
    } finally { scanning = false; }
    if (isCurrent() && (captured || ticks >= 30)) {
      clearInterval(timer);
      finish(captured);
    }
  }, 1000);
  return timer;
}

module.exports = { installProviderCliPorts };

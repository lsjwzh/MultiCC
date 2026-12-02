'use strict';

// Node-only Error identity, SDK transports, streams and CommonJS resources.
// Remove these ports when their callers run outside the Node isolate.
function installPlatformPorts(binding, expose) {
  const path = require('node:path');
  const fs = require('node:fs');
  const os = require('node:os');
  const crypto = require('node:crypto');
  const child = require('node:child_process');
  const native = binding.getNative;
  class CodexOAuthError extends Error {
    constructor(message, { status = null } = {}) {
      super(message); this.name = 'CodexOAuthError'; this.status = status;
    }
  }
  class RestartPreflightError extends Error {
    constructor(code, message, cause) {
      super(message, cause ? { cause } : undefined);
      this.name = 'RestartPreflightError'; this.code = code;
    }
  }
  class UpdatePreflightError extends Error {
    constructor(code, message, cause) {
      super(message, cause ? { cause } : undefined);
      this.name = 'UpdatePreflightError'; this.code = code;
    }
  }
  expose('priceTable', () => native().priceTableApi({
    path, homedir: os.homedir, process, seedPath: path.resolve(__dirname, '../pricing/seed-prices.json'),
  }));
  expose('cliUpstreamVersion', () => native().cliUpstreamHostApi({
    native: native(), capability: binding.cliCapability, path, os, process,
    trustRoots() {
      const tls = require('node:tls');
      return typeof tls.getCACertificates === 'function' ? tls.getCACertificates('default') : tls.rootCertificates;
    },
  }));
  expose('egressFetch', () => native().egressFetchHostApi({
    http: require('node:http'), https: require('node:https'),
    ProxyAgent: require('proxy-agent').ProxyAgent, Buffer,
    get claudeEgress() { return binding.claudeEgress; },
  }));
  expose('codexOfficialOAuth', () => native().codexOfficialOauthApi({
    http: require('node:http'), crypto, Buffer, CodexOAuthError,
  }));
  expose('windowsStandaloneUpdate', () => native().windowsUpdateHostApi({
    fs, path, os, process, spawn: child.spawn,
    workerSource: path.join(__dirname, '..', 'windows-standalone-update.ps1'),
  }));
  expose('serverRestart', () => native().serverRestartHostApi({
    fs, path, crypto, process, spawn: child.spawn, net: require('node:net'), RestartPreflightError,
    readEnvFile: () => binding.hostEnv.readEnvFile(),
  }));
  expose('updateRunner', () => native().updateRunnerHostApi({
    fs, path, process, UpdatePreflightError,
    get getChildProxyEnv() { return binding.outbound.getChildProxyEnv; },
    get startWindowsStandaloneUpdate() { return binding.windowsStandaloneUpdate.startWindowsStandaloneUpdate; },
  }));
  expose('shareRoutes', () => native().shareRoutesHostApi({
    sanitizePublicText: binding.getPublicSafety().sanitizePublicText,
  }));
  expose('sessionGitHost', () => native().sessionGitHostApi({
    path, get isLocalRequest() { return binding.requestLocality.isLocalRequest; },
  }));
  expose('environmentDoctor', () => native().environmentDoctorApi({
    fs, path, os, crypto, process, execFile: child.execFile,
    redact: binding.doctorTools.redact, runToolLoop: binding.doctorLlmLoop.runToolLoop,
  }));
}

module.exports = { installPlatformPorts };

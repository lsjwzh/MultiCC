'use strict';
// Only Node SDK constructors and live injected IO handles cross this boundary.
// Rust owns quota selection, parsing, caches, Chrome lifecycle and CDP policy.
// Remove these SDK ports when their callers accept native transport/process handles.
module.exports = binding => {
  const native = binding.getNative();
  class ChromeUnavailableError extends Error {
    constructor(message, tried) { super(message); native.quotaInitializeChromeError(this, tried); }
  }
  const ports = {
    native, process, Buffer,
    fs: require('node:fs'), fsAsync: require('node:fs').promises,
    path: require('node:path'), os: require('node:os'),
    http: require('node:http'), net: require('node:net'),
    EventEmitter: require('node:events').EventEmitter, WebSocket: require('ws'),
    ChromeUnavailableError,
    spawn: require('node:child_process').spawn,
    execFileAsync: require('node:util').promisify(require('node:child_process').execFile),
    get cdpd() { return binding.cdpd; },
    get outboundFetch() { return binding.outbound.outboundFetch; },
    readCodexAuth: binding.readCodexAuth, requestCodexUsage: binding.requestCodexUsage,
    refreshCodexAuth: input => binding.usageLimitPoller.runCodexAuthRefresh(input),
    get keyHash() { return binding.usageLimitPoller.keyHash; },
    get providers() { return binding.providersHost; },
    get queue() { return binding.claudeUsageQueue; },
    get claudeOAuth() { return binding.claudeOfficialOAuth; },
    get cliUsage() { return binding.claudeCliUsage; },
    get officialAccounts() { return binding.officialAccounts; },
    get accountCredentials() { return binding.accountCredentials; },
    get upstreamError() { return binding.upstreamError; },
  };
  return ports;
};

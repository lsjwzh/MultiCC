'use strict';
// Node net streams, injected filesystem objects, detached child-process handles
// and timer unref preserve the host ABI. Remove these ports when callers and
// tests can use native transport/process handles; policy and cache live in Rust.
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { spawn, execFile } = require('node:child_process');
function request(body, socketPath, netModule, timeoutMs) {
  return new Promise((resolve) => {
    let settled = false;
    let buffer = '';
    let connection;
    const done = (value) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      try { connection && connection.destroy(); } catch (_) { /* gone */ }
      resolve(value);
    };
    const timer = setTimeout(() => done(null), timeoutMs);
    timer.unref?.();
    try { connection = netModule.createConnection({ path: socketPath() }); }
    catch (_) { done(null); return; }
    connection.on('connect', () => connection.write(`${JSON.stringify(body)}\n`));
    connection.on('data', (chunk) => {
      buffer += chunk.toString('utf8');
      const nl = buffer.indexOf('\n');
      if (nl < 0) return;
      try { done(JSON.parse(buffer.slice(0, nl))); } catch (_) { done(null); }
    });
    connection.on('error', () => done(null));
    connection.on('close', () => done(null));
  });
}

module.exports = () => ({
  env: process.env, platform: process.platform, arch: process.arch,
  binName: process.platform === 'win32' ? 'multicc-cdpd.exe' : 'multicc-cdpd',
  prebuilt: path.join(__dirname, '..', '..', 'native', 'prebuilt'),
  fs, fileSystem: fs, os, path, netModule: require('node:net'),
  logger: console, spawnFn: spawn,
  deadline: delay => Date.now() + delay,
  beforeDeadline: deadline => Date.now() < deadline,
  wait: ms => new Promise(resolve => setTimeout(resolve, ms)),
  startTimeoutMs: 4000,
  safeUserName() { try { return os.userInfo().username; } catch (_) { return 'default'; } },
  run(file) {
    return new Promise(resolve => execFile(file, ['--version'],
      { windowsHide: true, encoding: 'utf8', timeout: 10000 },
      (_error, stdout) => resolve({ stdout })));
  },
  request,
});

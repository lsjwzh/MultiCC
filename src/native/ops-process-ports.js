'use strict';
// Node owns child-process events, stream decoding and process-group signals.
// Retire this adapter when Rust owns those handles and their cancellation lifetime.
// Probe policy, output bounds, job state, audit and HTTP routes live in Rust.
const { spawn, execFile } = require('node:child_process');
const JOB_TIMEOUT_MS = 600000, STOP_GRACE_MS = 2000, PROBE_TIMEOUT_MS = 15000;
function homeDir() {
  return process.env.HOME || process.env.USERPROFILE || undefined;
}

// One shell command with a hard deadline. stdin is closed so a command that
// asks a question (apt without -y, sudo wanting a password) fails at once
// instead of waiting out the deadline. `detached` on POSIX makes the shell a
// process-group leader so stop() brings down the whole command tree.
function startShell(command, { timeoutMs = JOB_TIMEOUT_MS, onOutput = () => {} } = {}) {
  const isWin = process.platform === 'win32';
  let child;
  try {
    child = isWin
      ? spawn('cmd.exe', ['/c', command], { cwd: homeDir(), windowsHide: true, stdio: ['ignore', 'pipe', 'pipe'] })
      : spawn('/bin/sh', ['-c', command], { cwd: homeDir(), detached: true, stdio: ['ignore', 'pipe', 'pipe'] });
  } catch (error) {
    return { done: Promise.resolve({ code: null, timedOut: false, error: error.message }), stop() {} };
  }
  let settled = false;
  let timedOut = false;
  let killTimer = null;
  const killTree = (signal) => {
    try {
      if (isWin) child.kill(signal);
      else process.kill(-child.pid, signal);
    } catch (_) {
      try { child.kill(signal); } catch (_ignored) { /* already gone */ }
    }
  };
  const stop = () => {
    if (settled || killTimer) return;
    killTree('SIGTERM');
    killTimer = setTimeout(() => { if (!settled) killTree('SIGKILL'); }, STOP_GRACE_MS);
    killTimer.unref?.();
  };
  const deadline = setTimeout(() => { timedOut = true; stop(); }, timeoutMs);
  deadline.unref?.();
  const done = new Promise((resolve) => {
    let spawnError = null;
    const finish = (code) => {
      if (settled) return;
      settled = true;
      clearTimeout(deadline);
      // Cleared so a late SIGKILL can never land on a recycled process group.
      clearTimeout(killTimer);
      resolve({ code, timedOut, error: spawnError });
    };
    child.stdout.setEncoding('utf8');
    child.stderr.setEncoding('utf8');
    child.stdout.on('data', (chunk) => onOutput(chunk, 'stdout'));
    child.stderr.on('data', (chunk) => onOutput(chunk, 'stderr'));
    child.on('error', (error) => { spawnError = error.message; finish(null); });
    child.on('close', (code) => finish(code));
  });
  return { done, stop };
}


function execGitFile(file, args) {
  return new Promise(resolve => {
    execFile(file, args, { timeout: PROBE_TIMEOUT_MS, windowsHide: true }, (error, stdout) => {
      resolve({ code: error ? (error.code || 1) : 0, stdout: String(stdout || '') });
    });
  });
}


module.exports = { startShell, execGitFile };

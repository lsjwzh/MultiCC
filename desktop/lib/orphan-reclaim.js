'use strict';

// Reclaim an orphaned backend from a previous desktop run. If the desktop app
// itself is force-killed, the detached server group survives and keeps serving
// the user's data dir. The next launch reads desktop-runtime.json, asks that
// server to drain over HTTP, and only falls back to a tree kill — guaranteeing
// one server per data dir instead of two instances fighting over SQLite.

const fs = require('fs');
const os = require('os');
const { matchesGatewayPid } = require('./health-probe');
const { killProcessTree } = require('./backend-supervisor');

function pidAlive(pid) {
  if (!Number.isInteger(pid) || pid <= 0) return false;
  try { process.kill(pid, 0); return true; }
  catch (error) { return error && error.code === 'EPERM'; }
}

function readRuntimeInfo(infoFile) {
  try { return JSON.parse(fs.readFileSync(infoFile, 'utf8')); }
  catch (_) { return null; }
}

function sleep(ms) { return new Promise(resolve => setTimeout(resolve, ms)); }

async function waitGone(pid, timeoutMs, intervalMs = 250) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (!pidAlive(pid)) return true;
    await sleep(intervalMs);
  }
  return !pidAlive(pid);
}

// Only a local, numeric origin written by our supervisor can identify a
// gateway. Do not follow redirects or trust a recycled PID on its own.
function localOrigin(info) {
  try {
    const url = new URL(info.origin);
    if (url.protocol !== 'http:' || url.username || url.password || url.pathname !== '/'
        || url.search || url.hash || Number(url.port || 80) !== info.port) return null;
    const host = url.hostname;
    if (host === '[::1]' || /^127\.\d+\.\d+\.\d+$/.test(host)) return url.origin;
    for (const addresses of Object.values(os.networkInterfaces())) {
      for (const { address } of addresses || []) {
        const name = address.includes(':') ? `[${address}]` : address;
        if (new URL(`http://${name}`).hostname === host) return url.origin;
      }
    }
  } catch (_) {}
  return null;
}

// deps (all injectable for tests):
//   infoFile    desktop-runtime.json path
//   fetchImpl   what it says (default global fetch)
//   spawn       child_process.spawn (forwarded to killProcessTree for Windows)
//   logger      console-like
//   drainMs     how long to wait after the HTTP drain request
async function reclaimOrphan({
  infoFile,
  fetchImpl = fetch,
  spawn,
  logger = console,
  postTimeoutMs = 6_000,
  drainMs = 20_000,
  killWaitMs = 5_000,
  killTree = killProcessTree,
} = {}) {
  if (!infoFile) return { reclaimed: false, reason: 'no-info-file' };
  const info = readRuntimeInfo(infoFile);
  if (!info || !info.pid) {
    try { fs.unlinkSync(infoFile); } catch (_) {}
    return { reclaimed: false, reason: 'stale' };
  }
  if (!pidAlive(info.pid)) {
    try { fs.unlinkSync(infoFile); } catch (_) {}
    return { reclaimed: false, reason: 'stale' };
  }

  const origin = localOrigin(info);
  async function identify() {
    if (!origin || info.pid === process.pid) return false;
    try {
      const res = await fetchImpl(`${origin}/readyz`, {
        redirect: 'error', cache: 'no-store', signal: AbortSignal.timeout(postTimeoutMs),
      });
      await res.body?.cancel();
      return matchesGatewayPid(res, info.pid);
    } catch (error) {
      // A slow or stalled gateway may still own the data directory.
      return error?.cause?.code === 'ECONNREFUSED' ? false : null;
    }
  }
  const verified = await identify();
  if (verified === false) {
    try { fs.unlinkSync(infoFile); } catch (_) {}
    return { reclaimed: false, reason: 'stale' };
  }
  if (!verified) return { reclaimed: false, reason: 'unkillable', pid: info.pid };
  logger.log(`[desktop] reclaiming previous backend (pid ${info.pid}, ${origin})`);
  try {
    const res = await fetchImpl(`${origin}/api/desktop-shutdown`, {
      method: 'POST', redirect: 'error', signal: AbortSignal.timeout(postTimeoutMs),
    });
    await res.arrayBuffer();
  } catch (_) { /* the backend may have closed its listener while draining */ }
  if (await waitGone(info.pid, drainMs)) {
    try { fs.unlinkSync(infoFile); } catch (_) {}
    return { reclaimed: true, method: 'http-drain' };
  }
  // Identity can change while waiting, particularly after Windows reuses a PID.
  if (!(await identify())) return { reclaimed: false, reason: 'unkillable', pid: info.pid };
  killTree(info.pid, { spawn });
  await waitGone(info.pid, killWaitMs);
  if (pidAlive(info.pid)) {
    logger.error(`[desktop] could not stop orphaned backend pid ${info.pid}`);
    return { reclaimed: false, reason: 'unkillable', pid: info.pid };
  }
  try { fs.unlinkSync(infoFile); } catch (_) {}
  return { reclaimed: true, method: 'kill-tree' };
}

module.exports = { reclaimOrphan, pidAlive, readRuntimeInfo };

'use strict';

const fs = require('node:fs');
const path = require('node:path');
const { spawn } = require('node:child_process');

class SecretToolError extends Error {
  constructor(code, message, statusCode = 400) {
    super(message);
    Object.assign(this, { name: 'SecretToolError', code, statusCode, secretToolError: true });
  }
}

// Node owns the child process group, its streams and the lifetime of the abort listener.
async function runCommand(spawnImpl, { command, cwd, env, timeout, signal, out, err }) {
  const shell = fs.existsSync('/bin/bash') ? '/bin/bash' : '/bin/sh';
  const started = Date.now();
  const child = spawnImpl(shell, ['-c', command], {
    cwd, env, stdio: ['ignore', 'pipe', 'pipe'], detached: true,
  });
  return new Promise((resolve, reject) => {
    let aborted = false;
    let timedOut = false;
    let killTimer;
    const killGroup = sig => {
      try { process.kill(-child.pid, sig); }
      catch (_) { try { child.kill(sig); } catch (_) {} }
    };
    const stop = () => {
      killGroup('SIGTERM');
      killTimer ??= setTimeout(() => killGroup('SIGKILL'), 2000);
    };
    const onAbort = () => { aborted = true; stop(); };
    const timer = setTimeout(() => { timedOut = true; stop(); }, timeout);
    if (signal?.aborted) onAbort();
    else signal?.addEventListener('abort', onAbort, { once: true });
    const clean = () => {
      clearTimeout(timer);
      clearTimeout(killTimer);
      signal?.removeEventListener('abort', onAbort);
    };
    child.stdout.setEncoding('utf8');
    child.stderr.setEncoding('utf8');
    child.stdout.on('data', out.push);
    child.stderr.on('data', err.push);
    child.once('error', error => { clean(); reject(error); });
    child.once('close', (code, sig) => {
      clean();
      killGroup('SIGKILL');
      resolve({ exit_code: code, signal: sig || null, timed_out: timedOut, aborted, duration_ms: Date.now() - started });
    });
  });
}

async function readBody(response, collector) {
  if (!response.body) return;
  const reader = response.body.getReader();
  const decoder = new TextDecoder('utf-8');
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    collector.push(decoder.decode(value, { stream: true }));
    if (collector.isCapped()) {
      await reader.cancel().catch(() => {});
      break;
    }
  }
}

function secretTools(addon, audit) {
  return addon.secretToolsApi({
    SecretToolError, audit, runCommand, readBody, exists: fs.existsSync,
    spawn, fetch: (...args) => fetch(...args), baseEnv: () => process.env,
    dropBody: async response => { await response.body?.cancel?.().catch(() => {}); },
  });
}

// Express owns the request/response streams. Native code decides local access,
// streaming mode and the public error/status (including masking internal errors).
function mountRoute(app, parser, bridge) {
  app.post('/api/internal/router-tools/:tool', parser, async (req, res) => {
    const requestId = res.locals?.requestId || req.id || null;
    const opened = bridge.open(req, requestId);
    if (opened.status) return res.status(opened.status).json(opened.body);
    const controller = new AbortController();
    const abort = () => { if (!res.writableEnded) controller.abort(); };
    const frame = payload => { if (!res.writableEnded) res.write(JSON.stringify(payload) + '\n'); };
    req.once('aborted', abort);
    res.once('close', abort);
    const { runtime, tool, streaming } = opened;
    if (streaming) {
      res.status(200);
      res.setHeader('content-type', 'application/x-ndjson; charset=utf-8');
      res.setHeader('cache-control', 'no-store');
      res.flushHeaders?.();
    }
    try {
      const result = await runtime.execute(req.get('x-multicc-router-capability') || '', tool,
        req.body?.arguments, { signal: controller.signal,
          onProgress: streaming ? progress => frame({ type: 'progress', progress }) : undefined });
      if (!streaming) return res.json({ ok: true, result, requestId });
      frame({ type: 'result', result, requestId });
      return res.end();
    } catch (error) {
      const failure = bridge.failure(error, requestId, tool, streaming);
      if (!streaming) return res.status(failure.status).json(failure.body);
      frame(failure.body);
      return res.end();
    } finally {
      req.removeListener('aborted', abort);
      res.removeListener('close', abort);
    }
  });
}

function routerToolHost(addon, binding) {
  return addon.routerHostApi({
    getRuntime: options => binding.routerToolRuntime.createRouterToolRuntime(options),
    applyMcp: (...args) => binding.routerMcp.applyRouterMcpEnv(...args),
    overlay: (env, context) => binding.secretsVault.applyEnvOverlay(env, context),
    detachedSpawn: () => binding.getWriterGroup().detachedSpawn(),
    routerMcpScript: path.resolve(__dirname, '../../scripts/multicc-router-mcp.js'),
    detachedClient: require.resolve('../cli-adapters/detached-client'),
    mountRoute,
  });
}

module.exports = { secretTools, routerToolHost };

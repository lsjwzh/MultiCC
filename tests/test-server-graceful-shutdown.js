'use strict';

// Isolated process-level proof that SIGTERM follows the real graceful shutdown
// path. The child owns a temporary MULTICC_DATA_DIR and never starts an AI turn.

const assert = require('node:assert/strict');
const { spawn } = require('node:child_process');
const fs = require('node:fs');
const net = require('node:net');
const os = require('node:os');
const path = require('node:path');
const WebSocket = require('ws');
const { assertTestDir } = require('../src/native/binding').appPaths;
const { waitServerReady } = require('./helpers/wait-server-ready');

const ROOT = path.join(__dirname, '..');
const testRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-shutdown-'));
const dataDir = assertTestDir(path.join(testRoot, 'data'));
fs.mkdirSync(dataDir, { recursive: true });

function freePort() {
  return new Promise((resolve, reject) => {
    const probe = net.createServer();
    probe.unref();
    probe.once('error', reject);
    probe.listen(0, '127.0.0.1', () => {
      const port = probe.address().port;
      probe.close(() => resolve(port));
    });
  });
}

function openMetaSocket(port) {
  return new Promise((resolve, reject) => {
    const ws = new WebSocket(`ws://127.0.0.1:${port}/ws/meta`);
    const timeout = setTimeout(() => reject(new Error('WebSocket did not open')), 5000);
    ws.once('open', () => { clearTimeout(timeout); resolve(ws); });
    ws.once('error', reject);
  });
}

(async () => {
  const port = await freePort();
  let output = '';
  let failureLog = null;
  const capture = chunk => {
    output += chunk.toString();
    if (failureLog) {
      try { fs.appendFileSync(failureLog, chunk); }
      catch (error) { console.error(`shutdown diagnostic append failed: ${error.message}`); }
    }
  };
  const child = spawn(process.execPath, ['server.js'], {
    cwd: ROOT,
    env: {
      ...process.env,
      NODE_ENV: 'test',
      PORT: String(port),
      MULTICC_DATA_DIR: dataDir,
      MULTICC_ORCHESTRATION_WORKER_INTERVAL_MS: '60000',
    },
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  child.stdout.on('data', capture);
  child.stderr.on('data', capture);
  child.once('error', error => capture(`\n[child error] ${error.stack || error}\n`));
  child.once('exit', (code, signal) => capture(`\n[child exit] code=${code} signal=${signal}\n`));
  const childStatus = () => `[child status] pid=${child.pid} exitCode=${child.exitCode} signalCode=${child.signalCode}`;

  let ws = null;
  try {
    await waitServerReady(`http://127.0.0.1:${port}`, { attempts: 150,
      message: 'isolated shutdown server did not become ready',
      child, output: () => `${childStatus()}\n${output}` });
    ws = await openMetaSocket(port);
    const wsClosed = new Promise(resolve => ws.once('close', (code) => resolve(code)));
    const startedAt = Date.now();
    child.kill('SIGTERM');
    const exit = await Promise.race([
      new Promise(resolve => child.once('exit', (code, signal) => resolve({ code, signal }))),
      new Promise(resolve => setTimeout(() => resolve(null), 10000)),
    ]);
    assert.ok(exit, `SIGTERM did not exit within 10s\n${output}`);
    assert.equal(exit.code, 0, `graceful child exit failed\n${output}`);
    assert.equal(exit.signal, null);
    assert.ok(Date.now() - startedAt < 10000);
    assert.match(output, /\[shutdown\] starting \(SIGTERM\)/);
    assert.match(output, /\[shutdown\] done \(SIGTERM\)/);
    const closeCode = await Promise.race([
      wsClosed,
      new Promise(resolve => setTimeout(() => resolve(null), 1000)),
    ]);
    assert.ok(closeCode === 1012 || closeCode === 1006 || closeCode === 1001,
      `unexpected WebSocket close code: ${closeCode}`);
    console.log('server graceful shutdown: SIGTERM + open WebSocket passed');
  } catch (error) {
    try {
      const logDir = process.env.MULTICC_TEST_DIAGNOSTICS_DIR || path.join(os.tmpdir(), 'multicc-test-diagnostics');
      fs.mkdirSync(logDir, { recursive: true, mode: 0o700 });
      const file = path.join(logDir, `server-graceful-shutdown-${process.pid}-${Date.now()}.log`);
      fs.writeFileSync(file, `${childStatus()}\n${error.stack || error}\n\n[child stdout/stderr]\n${output}`,
        { flag: 'wx', mode: 0o600 });
      failureLog = file;
      console.error(`shutdown startup diagnostics: ${file}`);
    } catch (logError) {
      console.error(`shutdown diagnostic save failed: ${logError.message}\n${childStatus()}\n${output}`);
    }
    throw error;
  } finally {
    try { ws?.terminate(); } catch (_) {}
    if (child.exitCode === null && child.signalCode === null) child.kill('SIGKILL');
    assertTestDir(testRoot);
    fs.rmSync(testRoot, { recursive: true, force: true });
  }
})().catch(error => {
  console.error(error);
  process.exit(1);
});

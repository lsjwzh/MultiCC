'use strict';

// Isolated process-level proof for the bidirectional dispatch closed loop.
// Spawns a real server with a temporary data root and fake CLI binaries.
// Tests D1 (completed dispatch + result backflow) and S3 (callback instruction
// in the slave prompt) through the process-scoped Router MCP.

const assert = require('node:assert/strict');
const { execFileSync, spawn } = require('node:child_process');
const fs = require('node:fs');
const net = require('node:net');
const os = require('node:os');
const path = require('node:path');
const Database = require('better-sqlite3');
const WebSocket = require('ws');
const { randomUUID } = require('node:crypto');
const { assertTestDir } = require('../src/native/binding').appPaths;
const { _loadDatabaseState } = require('./helpers/orchestration-sqlite-oracle');

const ROOT = path.join(__dirname, '..');

// The session-admin cluster's public routes are claimed by the Rust front door
// (native/gateway/src/app/session_admin.rs), so an isolated host has to start
// the real gateway with server.js as its child instead of bare node.
function gatewayBinary() {
  const addon = process.env.MULTICC_RUST_ADDON
    || path.join(process.env.MULTICC_RUST_PREBUILT_DIR || path.join(ROOT, 'native', 'prebuilt'),
      `${process.platform}-${process.arch}`, 'multicc_core.node');
  return path.join(path.dirname(addon),
    process.platform === 'win32' ? 'multicc-gateway.exe' : 'multicc-gateway');
}

const TOKEN = 'dispatch-loop-isolated';
const NEW_TASK = process.argv.includes('--new-task');
const testRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-dispatch-loop-'));
const dataRoot = path.join(testRoot, 'data');
const project = path.join(testRoot, 'project');
const fakeCli = path.join(testRoot, 'fake-cli.js');
const homeRoot = path.join(testRoot, 'home');
fs.mkdirSync(homeRoot, { recursive: true });
// HOME is isolated below, so the runner's global identity is not visible here.
const gitConfig = path.join(homeRoot, '.gitconfig');
const commitPolicy = require('./helpers/git-test-identity');
for (const field of ['name', 'email']) {
  execFileSync('git', ['config', '--file', gitConfig, `user.${field}`, commitPolicy[field]]);
}
const slaveLog = path.join(testRoot, 'slave-prompts.jsonl');
const invocationLog = path.join(testRoot, 'cli-invocations.jsonl');
const dispatchStageLog = path.join(testRoot, 'dispatch-stages.jsonl');
fs.mkdirSync(dataRoot, { recursive: true });
fs.mkdirSync(project, { recursive: true });

// Fake CLI: master calls dispatch_master; slave calls dispatch_slave.
fs.writeFileSync(fakeCli, `#!/usr/bin/env node
const fs = require('node:fs');
const path = require('node:path');
async function main() {
  const base = process.env.MULTICC_BASE_URL;
  const capability = process.env.MULTICC_ROUTER_CAPABILITY || '';
  const sessionId = process.env.MULTICC_SESSION_ID || '';
  const headers = {
    'Content-Type': 'application/json',
    'x-multicc-router-capability': capability,
    ...(process.env.ACCESS_TOKEN ? { Authorization: 'Bearer ' + process.env.ACCESS_TOKEN } : {}),
  };
  process.stdout.write(JSON.stringify({ type: 'thread.started', thread_id: 'fake-' + sessionId }) + '\\n');
  // Task-first: a directory-created chat session is a task-bound hidden room, so
  // the fleet list never contains it. Address it directly instead of listing.
  const meRes = await fetch(base + '/api/sessions/' + encodeURIComponent(sessionId), { headers });
  const me = meRes.ok ? ((await meRes.json()) || null) : null;
  const label = me && me.label || '';
  const sessionsDir = path.join(process.env.HOME || require('node:os').homedir(), '.codex', 'sessions');
  fs.mkdirSync(sessionsDir, { recursive: true });
  fs.writeFileSync(path.join(sessionsDir, 'rollout-fake-' + sessionId + '.jsonl'),
    JSON.stringify({ type: 'session_meta', payload: { id: 'fake-' + sessionId, cwd: process.cwd() } }) + '\\n');
  fs.appendFileSync(${JSON.stringify(invocationLog)}, JSON.stringify({
    sessionId, label, args: process.argv.slice(2), cwd: process.cwd(),
  }) + '\\n');

  if (label.includes('master')) {
    const recordStage = (stage, status = null) => fs.appendFileSync(${JSON.stringify(dispatchStageLog)},
      JSON.stringify({ stage, status }) + '\\n');
    const args = process.argv.slice(2);
    const prompt = String(args[args.length - 1] || '');
    if (prompt.includes('dispatch 结果回流')) {
      process.stdout.write(JSON.stringify({
        type: 'item.completed',
        item: { type: 'agent_message', text: 'BACKFLOW_RECEIVED:' + prompt },
      }) + '\\n');
    } else {
      const createTask = ${NEW_TASK};
      let slave = null;
      if (!createTask) {
        // Task-first: every chat session is adopted onto the task board, and an
        // adopted session becomes a task-bound hidden room (hidden from the
        // fleet list). A real master discovers an existing worker the same way
        // — through the board card that owns it — so look there, with a bounded
        // wait for the adoption that the Air producer triggers.
        recordStage('search_started');
        for (let attempt = 0; attempt < 50 && !slave; attempt += 1) {
          const snap = await fetch(base + '/api/air', { headers });
          if (snap.ok) {
            const board = await snap.json();
            const card = (board.tasks || []).find(t => t.dirId === me.dirId && t.title === 'slave-session');
            if (card && card.sessionId) slave = { id: card.sessionId };
          }
          if (!slave) await new Promise(resolve => setTimeout(resolve, 200));
        }
        recordStage(slave ? 'slave_found' : 'slave_missing');
        if (!slave) throw new Error('no slave found');
      }
      const mode = prompt.includes('FAIL_MODE') ? 'failed' : 'completed';
      const body = {
        arguments: {
          ...(createTask ? { new_task: { title: 'slave-created-by-mcp', cli: 'codex' } } : { target_session_id: slave.id }),
          message: 'do the work: ' + mode,
          mode: 'async',
        },
      };
      recordStage('dispatch_started');
      const res = await fetch(base + '/api/internal/router-tools/dispatch_master', {
        method: 'POST', headers, body: JSON.stringify(body),
      });
      recordStage('dispatch_response', res.status);
      const result = await res.json();
      const text = 'MASTER_RESULT:' + JSON.stringify(result.result || result);
      process.stdout.write(JSON.stringify({
        type: 'item.completed',
        item: { type: 'agent_message', text },
      }) + '\\n');
    }
  } else {
    const args = process.argv.slice(2);
    const prompt = String(args[args.length - 1] || '');
    fs.appendFileSync(${JSON.stringify(slaveLog)}, JSON.stringify({ sessionId, prompt }) + '\\n');
    const failMode = prompt.includes('FAIL_MODE');
    const status = failMode ? 'failed' : 'completed';
    const resultText = failMode ? 'intentional failure' : 'work done successfully';
    // Receipt by id, exactly like a real worker: the operation id is printed
    // in the dispatched task text (【回传要求】 dispatch_slave({operation_id:...})).
    const operationId = (prompt.match(/operation_id:"(op_[A-Za-z0-9_-]+)"/) || [])[1];
    if (!operationId) throw new Error('slave prompt carries no operation_id');
    const res = await fetch(base + '/api/internal/router-tools/dispatch_slave', {
      method: 'POST', headers,
      body: JSON.stringify({ arguments: { operation_id: operationId, result: resultText, status } }),
    });
    const body = await res.json();
    if (!res.ok) throw new Error('dispatch_slave failed: ' + JSON.stringify(body));
    process.stdout.write(JSON.stringify({
      type: 'item.completed',
      item: { type: 'agent_message', text: 'SLAVE_DONE:' + status },
    }) + '\\n');
  }
  process.stdout.write(JSON.stringify({
    type: 'turn.completed', usage: { input_tokens: 1, output_tokens: 1 },
  }) + '\\n');
}
main().catch(error => {
  process.stderr.write(String(error && error.stack || error) + '\\n');
  process.exitCode = 1;
});
`);
fs.chmodSync(fakeCli, 0o755);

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

async function waitUntil(check, message, attempts = 200) {
  for (let attempt = 0; attempt < attempts; attempt += 1) {
    try {
      const value = await check();
      if (value) return value;
    } catch (_) {}
    await new Promise(resolve => setTimeout(resolve, 100));
  }
  throw new Error(message);
}

function sendWsMessage(port, sessionId, text) {
  return new Promise((resolve, reject) => {
    const ws = new WebSocket(
      `ws://127.0.0.1:${port}/ws/chat?session=${encodeURIComponent(sessionId)}&token=${TOKEN}`,
    );
    let assistantText = '';
    const deadline = setTimeout(() => {
      try { ws.close(); } catch (_) {}
      resolve({ ok: false, assistantText, error: 'timeout' });
    }, 60000);
    ws.on('open', () => {
      // Task-bound rooms only accept the task-shell inbox envelope.
      ws.send(JSON.stringify({ type: 'user_message', text, taskShell: true, clientMsgId: randomUUID() }));
    });
    ws.on('message', raw => {
      try {
        const evt = JSON.parse(raw.toString());
        if (evt.type === 'assistant') {
          let content = evt.message?.content || evt.content || evt.text || '';
          if (Array.isArray(content)) {
            content = content.map(b => b.text || b.content || '').join('');
          } else if (typeof content === 'object' && content !== null) {
            content = JSON.stringify(content);
          }
          assistantText += String(content);
        }
        if (evt.type === 'text' && evt.text) {
          assistantText += evt.text;
        }
        if (evt.type === 'stream_end' || evt.type === 'turn_end' || evt.type === 'done') {
          clearTimeout(deadline);
          try { ws.close(); } catch (_) {}
          resolve({ ok: true, assistantText });
        }
      } catch (_) {}
    });
    ws.on('error', err => {
      clearTimeout(deadline);
      reject(err);
    });
  });
}

(async () => {
  const port = await freePort();
  const base = `http://127.0.0.1:${port}`;
  let output = '';
  const server = spawn(gatewayBinary(), ['serve', '--cwd', ROOT, '--node', process.execPath, 'server.js'], {
    cwd: ROOT,
    env: {
      ...process.env,
      NODE_ENV: 'test', PORT: String(port), ACCESS_TOKEN: TOKEN,
      MULTICC_DATA_DIR: dataRoot,
      MULTICC_MEMORY_ROOT: path.join(dataRoot, 'memories'),
      MULTICC_ORCHESTRATION_WORKER_INTERVAL_MS: '100',
      // The codex rollout guard walks $HOME/.codex; keep it inside the test root.
      HOME: path.join(testRoot, 'home'),
      GIT_CONFIG_GLOBAL: gitConfig,
      GIT_CONFIG_SYSTEM: os.devNull,
      CLAUDE_CMD: fakeCli,
      CODEX_CMD: fakeCli,
      OPENCODE_CMD: path.join(testRoot, 'missing-opencode'),
      QODER_CMD: path.join(testRoot, 'missing-qoder'),
    },
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  server.stdout.on('data', chunk => { output = (output + chunk).slice(-80000); });
  server.stderr.on('data', chunk => { output = (output + chunk).slice(-80000); });

  async function api(method, route, body) {
    const response = await fetch(base + route, {
      method,
      headers: { 'Content-Type': 'application/json', Authorization: `Bearer ${TOKEN}` },
      body: body === undefined ? undefined : JSON.stringify(body),
    });
    const raw = await response.text();
    const data = raw ? JSON.parse(raw) : null;
    if (!response.ok) throw new Error(`${method} ${route}: HTTP ${response.status} ${raw}`);
    return data;
  }

  async function stop() {
    if (server.exitCode !== null || server.signalCode !== null) return;
    const exited = new Promise(resolve => server.once('exit', resolve));
    server.kill('SIGTERM');
    await Promise.race([exited, new Promise(resolve => setTimeout(resolve, 5000))]);
    if (server.exitCode === null && server.signalCode === null) server.kill('SIGKILL');
  }

  function contentText(msg) {
    const c = msg?.content;
    if (typeof c === 'string') return c;
    if (Array.isArray(c)) return c.map(b => b.text || b.content || '').join('');
    if (c && typeof c === 'object') return JSON.stringify(c);
    return '';
  }

  function normalizeHistory(response) {
    if (Array.isArray(response)) return response;
    if (response && Array.isArray(response.messages)) return response.messages;
    if (response && Array.isArray(response.history)) return response.history;
    if (response && Array.isArray(response.data)) return response.data;
    return [];
  }

  try {
    await waitUntil(async () => (await fetch(`${base}/readyz`)).status === 200,
      'isolated dispatch server did not become ready');

    const directory = await api('POST', '/api/directories', {
      name: 'Dispatch loop test', path: project, create: true,
    });
    const master = await api('POST', `/api/directories/${directory.id}/sessions`, {
      cli: 'codex', kind: 'chat', label: 'master-session',
    });
    // Existing-worker mode exercises adoption; new-task mode must create its
    // dedicated task/session through MCP with no REST precreation.
    const slave = { id: null };
    if (!NEW_TASK) {
      const fork = await api('POST', `/api/sessions/${master.id}/fork`, {
        label: 'slave-session', includeMemory: false,
      });
      slave.id = fork.sessionId;
      assert.ok(slave.id, 'slave session created');
    }
    assert.ok(master.id, 'master session created');

    // ── D1 + S3: master dispatches → slave returns completed → master gets result
    const d1 = await sendWsMessage(port, master.id, 'dispatch a task to the slave');

    let slaveEntry;
    try {
      slaveEntry = await waitUntil(() => {
        if (!fs.existsSync(slaveLog)) return null;
        const lines = fs.readFileSync(slaveLog, 'utf8').trim().split(/\n/).filter(Boolean).map(JSON.parse);
        // Version probes (`fake-cli.js --version`) are logged too; the dispatched
        // turn is the first record carrying a real prompt.
        return lines.find(entry => entry.prompt && entry.prompt !== '--version') || null;
      }, 'D1: slave did not receive the dispatched message');
    } catch (error) {
      // Fixed flags only: prompts and router responses may contain private data.
      let stages = [];
      try { stages = fs.readFileSync(dispatchStageLog, 'utf8').trim().split(/\n/).filter(Boolean).map(JSON.parse); } catch (_) {}
      const lastStage = stages.at(-1);
      const stage = ['search_started', 'slave_found', 'slave_missing', 'dispatch_started', 'dispatch_response'].includes(lastStage?.stage)
        ? lastStage.stage : 'unrecorded';
      const status = Number.isInteger(lastStage?.status) ? lastStage.status : null;
      error.message += ` (masterTurnEnded=${d1.ok}, masterTimedOut=${d1.error === 'timeout'}, `
        + `receiptSeen=${d1.assistantText.includes('MASTER_RESULT:')}, slaveLogExists=${fs.existsSync(slaveLog)}, `
        + `stage=${stage}, status=${status})`;
      throw error;
    }

    if (NEW_TASK) {
      slave.id = slaveEntry.sessionId;
      const record = await api('GET', `/api/sessions/${slave.id}`);
      assert.match(record.taskBoundTaskId, /^tsk_[a-f0-9]{32}$/);
      const task = await api('GET', `/api/air/tasks/${record.taskBoundTaskId}`);
      assert.equal(task.task.title, 'slave-created-by-mcp');
      assert.equal(task.sessionId, slave.id);
    }

    // S3: verify callback instruction present in slave prompt
    assert.match(slaveEntry.prompt, /dispatch_slave/, 'S3: slave prompt must mention dispatch_slave');
    assert.match(slaveEntry.prompt, /Receipt required/, 'S3: slave prompt must contain callback keyword');
    assert.match(slaveEntry.prompt, /status:"completed"/, 'S3: must show completed example');
    assert.match(slaveEntry.prompt, /master never receives the result/, 'S3: must warn about missing result');

    // D1: verify register-and-return + backflow outbox emission
    // (a) Master's first turn output contains the admitted receipt
    const masterHistory = await waitUntil(async () => {
      const history = normalizeHistory(await api('GET', `/api/sessions/${master.id}/history`));
      const msgs = history.filter(m => m.role === 'assistant');
      return msgs.find(m => contentText(m).includes('MASTER_RESULT')) || null;
    }, 'D1: master history did not contain the dispatch receipt');
    assert.match(contentText(masterHistory), /admitted/, 'D1: master got admitted receipt');

    // (b) Slave completed and called dispatch_slave
    const slaveHistory = await waitUntil(async () => {
      const history = normalizeHistory(await api('GET', `/api/sessions/${slave.id}/history`));
      const msgs = history.filter(m => m.role === 'assistant');
      return msgs.find(m => contentText(m).includes('SLAVE_DONE')) || null;
    }, 'D1: slave history did not contain SLAVE_DONE');
    assert.match(contentText(slaveHistory), /SLAVE_DONE:completed/, 'D1: slave completed');

    // (c) Backflow outbox entry emitted with correct format
    const orchFile = path.join(dataRoot, 'orchestration.sqlite');
    const backflowEntry = await waitUntil(() => {
      if (!fs.existsSync(orchFile)) return null;
      const db = new Database(orchFile, { readonly: true });
      let state;
      try { state = _loadDatabaseState(db, orchFile); } finally { db.close(); }
      const entries = Object.values(state.outbox || {}).filter(
        v => v.payload?.type === 'dispatch.result' && v.sessionId === master.id,
      );
      return entries.length > 0 ? entries[0] : null;
    }, 'D1: backflow outbox entry not emitted for master');
    assert.match(backflowEntry.payload.deliveryText, /dispatch 结果回流/, 'D1: backflow format correct');
    assert.match(backflowEntry.payload.deliveryText, /work done successfully/, 'D1: backflow contains result');

    const masterBackflow = await waitUntil(async () => {
      const history = normalizeHistory(await api('GET', `/api/sessions/${master.id}/history`));
      return history.find(message => (
        message.role === 'assistant' && contentText(message).includes('BACKFLOW_RECEIVED')
      )) || null;
    }, 'D1: master did not consume the result backflow');
    assert.match(contentText(masterBackflow), /work done successfully/,
      'D1: master consumed the worker result in a follow-up turn');

    await stop();
    console.log(`Bidirectional dispatch closed-loop integration (${NEW_TASK ? 'new_task' : 'existing target'}): ALL PASSED`);
    console.log('  D1: master dispatches → admitted receipt + backflow outbox emitted ✓');
    console.log('  S3: slave prompt contains dispatch_slave callback instruction ✓');
  } catch (error) {
    await stop();
    let invocations = '';
    try { invocations = fs.readFileSync(invocationLog, 'utf8'); } catch (_) {}
    throw Object.assign(error, {
      message: `${error.message}\n--- cli invocations ---\n${invocations}\n--- server output ---\n${output.slice(-5000)}`,
    });
  } finally {
    assertTestDir(testRoot);
    fs.rmSync(testRoot, { recursive: true, force: true });
  }
})().catch(error => {
  console.error(error);
  process.exitCode = 1;
});

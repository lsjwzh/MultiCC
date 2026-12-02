'use strict';

// Isolated end-to-end check for the codex pre-resume rollout size guard. A
// fake codex (CODEX_CMD) establishes a native thread on turn 1; we then plant
// an over-budget rollout file for that thread id and send turn 2. The guard
// must archive the rollout, clear cliSessionId, and spawn turn 2 as a FRESH
// thread (no `resume <id>`), instead of handing the oversized file to codex —
// which would hang internally before its first upstream request.
//
// HOME is redirected to a temp dir so the guard's ~/.codex walk never touches
// the real codex sessions tree.

const assert = require('node:assert/strict');
const { spawn, execSync } = require('node:child_process');
const { randomUUID } = require('node:crypto');
const fs = require('node:fs');
const net = require('node:net');
const os = require('node:os');
const path = require('node:path');
const { createCodexSessionHomeRuntime } = require('../src/native/binding').codexSessionHome;
const { assertTestDir } = require('../src/native/binding').appPaths;
const WebSocket = require('ws');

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

const testRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-rolloutguard-e2e-'));
const dataDir = assertTestDir(path.join(testRoot, 'data'));
const homeDir = path.join(testRoot, 'home');
fs.mkdirSync(dataDir, { recursive: true });
fs.mkdirSync(homeDir, { recursive: true });
// Routed codex keeps native history in a per-session home, so the rollout the
// guard inspects is not under $HOME/.codex. Derive it with the product runtime
// instead of hard-coding the fingerprint scheme.
const codexSessionHome = createCodexSessionHomeRuntime({
  sessionHomesDir: path.join(homeDir, '.multicc', 'codex-session-homes'),
  codexHomesDir: path.join(homeDir, '.multicc', 'codex-homes'),
  globalCodexHome: path.join(homeDir, '.codex'),
}).codexSessionHome;

const THREAD_ID = 'fake-thread-guard-e2e';
const invocationLog = path.join(testRoot, 'codex-invocations.jsonl');
const serverOutputLog = path.join(testRoot, 'server-output.log');
const socketEventLog = path.join(testRoot, 'socket-events.jsonl');
const fakeCodex = path.join(testRoot, 'fake-codex-guard.js');
fs.writeFileSync(fakeCodex, [
  `#!${process.execPath}`,
  "const fs = require('node:fs');",
  'const args = process.argv.slice(2);',
  "const resumeIndex = args.indexOf('resume');",
  // Only capture identities and resume arguments, not prompts or credentials.
  `fs.appendFileSync(${JSON.stringify(invocationLog)}, JSON.stringify({`,
  '  sessionId: process.env.MULTICC_SESSION_ID, turnId: process.env.MULTICC_TURN_ID,',
  '  command: args[0], resumeIndex, resumeTarget: resumeIndex < 0 ? null : args[resumeIndex + 1],',
  "}) + '\\n');",
  `console.log(JSON.stringify({ type: 'thread.started', thread_id: ${JSON.stringify(THREAD_ID)} }));`,
  "console.log(JSON.stringify({ type: 'item.completed', item: { type: 'agent_message', text: 'ROLLOUT_GUARD_DONE' } }));",
  "console.log(JSON.stringify({ type: 'turn.completed', usage: { input_tokens: 1, output_tokens: 1 } }));",
  '',
].join('\n'), { mode: 0o755 });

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

async function waitReady(base) {
  for (let i = 0; i < 120; i += 1) {
    try { if ((await fetch(`${base}/readyz`)).status === 200) return; } catch (_) {}
    await new Promise(r => setTimeout(r, 100));
  }
  throw new Error('isolated rollout-guard server did not become ready');
}

// The public session contract redacts native-CLI ids (src/session-dto.js
// SENSITIVE_KEY) and this task-bound room is unlisted by design, so the durable
// sessions store is the only place a test can observe the persisted native id —
// which is exactly what the next spawn reads back.
function persistedCliSessionId(sid) {
  try {
    const document = JSON.parse(fs.readFileSync(path.join(dataDir, 'sessions.json'), 'utf8'));
    const records = Array.isArray(document) ? document : (document.data || []);
    const hit = records.find(record => record && record.id === sid);
    return hit ? (hit.cliSessionId || null) : null;
  } catch (_) { return null; }
}

// Task-shell admissions are queued and claimed by the session scheduler, so a
// send is not synchronous: liveness can still read 'idle' for a moment after it.
// Wait for the observable effect of the turn instead of sampling once.
async function waitFor(check, message, tries = 60, delayMs = 500) {
  for (let i = 0; i < tries; i += 1) {
    let value = null;
    try { value = await check(); } catch (_) { value = null; }
    if (value) return value;
    await new Promise(r => setTimeout(r, delayMs));
  }
  throw new Error(message);
}

function jsonLines(file) {
  if (!fs.existsSync(file)) return [];
  return fs.readFileSync(file, 'utf8').split('\n').filter(Boolean).map(JSON.parse);
}

function turnEvents(sid) {
  return jsonLines(path.join(dataDir, 'chat_history', 'turn-events', `${sid}.events.jsonl`));
}

async function main() {
  const port = await freePort();
  const base = `http://127.0.0.1:${port}`;
  let serverOut = '';
  const child = spawn(gatewayBinary(), ['serve', '--cwd', ROOT, '--node', process.execPath, 'server.js'], {
    cwd: ROOT,
    env: {
      ...process.env,
      PORT: String(port),
      HOME: homeDir, // guard walks $HOME/.codex — never the real one
      MULTICC_DATA_DIR: dataDir,
      // Task-shell turns are scheduler-mediated: a queued user message whose
      // first delivery attempt lands while the workspace is still occupied is
      // retried on the next orchestration tick. Keep the tick short or the
      // retry looks like a permanently dropped turn.
      MULTICC_ORCHESTRATION_WORKER_INTERVAL_MS: '100',
      CODEX_CMD: fakeCodex,
      MULTICC_CODEX_ROLLOUT_MAX_BYTES: '1024',
    },
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  const captureOutput = chunk => {
    const text = chunk.toString();
    serverOut += text;
    fs.appendFileSync(serverOutputLog, text);
  };
  child.stdout.on('data', captureOutput);
  child.stderr.on('data', captureOutput);

  let failed = 0;
  const check = (name, cond) => {
    if (cond) { console.log(`  ok - ${name}`); } else { failed += 1; console.log(`  NOT OK - ${name}`); }
  };

  let ws = null;
  try {
    await waitReady(base);

    const repoDir = path.join(testRoot, 'repo');
    fs.mkdirSync(repoDir, { recursive: true });
    execSync('git init -q && git config user.email t@t.co && git config user.name t '
      + '&& echo x > README.md && git add -A && git commit -qm init', { cwd: repoDir });

    const dirRes = await fetch(`${base}/api/directories`, {
      method: 'POST', headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ name: 'rollout-guard-test', path: repoDir }),
    });
    const dir = await dirRes.json();
    const dirId = dir.id || (dir.directory && dir.directory.id);
    assert.ok(dirId, `directory create returned an id (got ${JSON.stringify(dir).slice(0, 200)})`);

    const sessRes = await fetch(`${base}/api/directories/${dirId}/sessions`, {
      method: 'POST', headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ cli: 'codex', kind: 'chat', label: 'rollout-guard-target' }),
    });
    const sess = await sessRes.json();
    const sid = sess.id || (sess.session && sess.session.id);
    assert.ok(sid, 'codex chat session create returned an id');

    const socketEvents = [];
    ws = new WebSocket(`${base}/ws/chat?session=${encodeURIComponent(sid)}`);
    ws.on('message', data => {
      const event = JSON.parse(String(data));
      socketEvents.push(event);
      fs.appendFileSync(socketEventLog, JSON.stringify(event) + '\n');
    });
    await new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error('ws connect timeout')), 10_000);
      ws.once('open', () => { clearTimeout(timer); resolve(); });
      ws.once('error', reject);
    });

    async function sendAndWaitForTurn(text) {
      const clientMsgId = randomUUID();
      const socketCursor = socketEvents.length;
      const sequenceCursor = turnEvents(sid).at(-1)?.seq || 0;
      const invocationCursor = jsonLines(invocationLog).length;
      const outputOffset = serverOut.length;
      const events = () => turnEvents(sid).filter(row => row.seq > sequenceCursor).map(row => row.event);
      ws.send(JSON.stringify({ type: 'user_message', text, taskShell: true, clientMsgId }));
      // Queue/history clientMsgId is the receipt id, not the original UUID.
      const routed = await waitFor(() => socketEvents.slice(socketCursor).find(event =>
        event.type === 'task_shell_routed' && event.clientMsgId === clientMsgId),
      `turn ${clientMsgId} was never routed`);
      assert.equal(routed.sessionId, sid, 'routed turn stays in the target session');
      assert.ok(routed.receiptId, 'routed turn has a receipt id');
      const queued = await waitFor(() => events().find(event =>
        event.type === 'session_queue' && event.event === 'queued'
          && event.clientMsgId === routed.receiptId), `receipt ${routed.receiptId} was never queued`);
      assert.ok(queued.entryId, 'queued turn has an entry id');
      const user = await waitFor(() => events().find(event =>
        event.type === 'chat_msg_meta' && event.role === 'user'
          && event.clientMsgId === routed.receiptId && event.message?.turnId),
      `receipt ${routed.receiptId} has no user turn`);
      const turnId = user.message.turnId;
      const invocations = () => jsonLines(invocationLog).slice(invocationCursor)
        .filter(call => call.sessionId === sid && call.turnId === turnId);
      await waitFor(() => invocations().length > 0, `turn ${turnId} never spawned fake codex`);
      await waitFor(() => events().some(event => event.type === 'session_queue'
        && event.event === 'started' && event.entryId === queued.entryId),
      `queue entry ${queued.entryId} never started`);
      await waitFor(() => events().some(event => event.type === 'result' && event.turnId === turnId),
        `turn ${turnId} never reported a result`);
      await waitFor(() => events().some(event => event.type === 'session_queue'
        && event.event === 'completed' && event.entryId === queued.entryId),
      `queue entry ${queued.entryId} never completed`);
      // stdout and the durable event file use separate channels; await the log too.
      // Accept either boolean here so first=false still fails the real assertion.
      await waitFor(() => /Spawning codex \(turn \d+, first=(?:true|false)/.test(serverOut.slice(outputOffset)),
        `turn ${turnId} never logged its spawn`);
      return { clientMsgId, receiptId: routed.receiptId, entryId: queued.entryId,
        turnId, invocations: invocations(), output: serverOut.slice(outputOffset) };
    }

    // Turn 1: fake codex establishes the native thread; server persists it.
    await sendAndWaitForTurn('first turn');
    await waitFor(() => persistedCliSessionId(sid) === THREAD_ID,
      'turn 1 never captured the fake native session id');
    check('turn 1 captured the fake native session id', persistedCliSessionId(sid) === THREAD_ID);

    // Plant an over-budget rollout for that thread (budget is 1KB in this run).
    const sessionHome = codexSessionHome(sid);
    const sessionsDir = path.join(sessionHome, 'sessions', '2026', '01', '01');
    fs.mkdirSync(sessionsDir, { recursive: true });
    const rollout = path.join(sessionsDir, `rollout-2026-01-01T00-00-00-${THREAD_ID}.jsonl`);
    fs.writeFileSync(rollout, 'x'.repeat(4096));

    // Turn 2: the guard must fire before the spawn decision.
    const secondTurn = await sendAndWaitForTurn('second turn must not resume');
    check('server logged codex_rollout_archived', secondTurn.output.includes('codex_rollout_archived'));
    check('oversized rollout removed from sessions tree', !fs.existsSync(rollout));
    const archived = path.join(sessionHome, 'multicc-archived-rollouts', path.basename(rollout));
    check('rollout preserved in archive dir', fs.existsSync(archived));
    // indexOf === -1 must not silently degrade slice() into a one-char tail and
    // turn the two post-archive checks vacuous.
    const archiveIndex = secondTurn.output.indexOf('codex_rollout_archived');
    const afterArchive = archiveIndex === -1 ? '' : secondTurn.output.slice(archiveIndex);
    check('no spawn after the archive resumes the old thread',
      archiveIndex !== -1 && !afterArchive.includes(`resume ${THREAD_ID}`)
        && secondTurn.invocations.length > 0
        && secondTurn.invocations.every(call => call.resumeIndex === -1));
    check('the post-archive turn spawned as a fresh first turn',
      /Spawning codex \(turn \d+, first=true/.test(afterArchive));
    // The fake codex reports the SAME thread id again, so the server captures
    // it anew — exactly what a real fresh codex thread would produce.
    const recaptured = await waitFor(
      () => persistedCliSessionId(sid) === THREAD_ID,
      'the fresh thread id was never captured back',
    );
    check('the fresh thread id was captured back', recaptured === true);

    // 上一轮的文件已归档，当前线程没有 rollout；本轮必须自动重建。
    const thirdTurn = await sendAndWaitForTurn('历史缺失后继续');
    const missingIndex = thirdTurn.output.indexOf('codex_rollout_missing_recovered');
    check('缺失历史触发重建', missingIndex !== -1);
    const afterMissing = missingIndex === -1 ? '' : thirdTurn.output.slice(missingIndex);
    check('历史缺失后按首轮启动', /Spawning codex \(turn \d+, first=true/.test(afterMissing));
    check('历史缺失后不再恢复旧线程', missingIndex !== -1
      && !afterMissing.includes(`resume ${THREAD_ID}`)
      && thirdTurn.invocations.length > 0
      && thirdTurn.invocations.every(call => call.resumeIndex === -1));
    await waitFor(() => persistedCliSessionId(sid) === THREAD_ID, '缺失历史重建后的新线程身份未保存');
    check('新线程身份已重新保存', persistedCliSessionId(sid) === THREAD_ID);

  } finally {
    try { if (ws) ws.close(); } catch (_) {}
    child.kill('SIGKILL');
    console.log(`rollout guard diagnostics: ${testRoot} (server-output.log, socket-events.jsonl, codex-invocations.jsonl, data/chat_history/turn-events)`);
  }

  console.log(`\nrollout guard e2e: ${failed === 0 ? 'all checks passed' : failed + ' FAILED'}`);
  process.exit(failed === 0 ? 0 : 1);
}

main().catch(err => { console.error(err); process.exit(1); });

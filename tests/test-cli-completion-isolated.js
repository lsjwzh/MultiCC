'use strict';

// Exercise actual turn-engine wiring with deterministic native CLI subprocesses.
// All state and CLIs live in a temporary directory; no model requests are made.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const net = require('node:net');
const { spawn, execFileSync } = require('node:child_process');
const WebSocket = require('ws');
const { assertTestDir } = require('../src/native/binding').appPaths;
const isolatedHostEnv = require('./helpers/isolated-host-env');
const { waitServerReady } = require('./helpers/wait-server-ready');

const ROOT = path.join(__dirname, '..');

// The directory/session clusters are answered by the Rust front door
// (native/gateway/src/app/directory_routes.rs), so an isolated host has to start
// the real gateway with server.js as its child instead of bare node.
function gatewayBinary() {
  const addon = process.env.MULTICC_RUST_ADDON
    || path.join(process.env.MULTICC_RUST_PREBUILT_DIR || path.join(ROOT, 'native', 'prebuilt'),
      `${process.platform}-${process.arch}`, 'multicc_core.node');
  return path.join(path.dirname(addon),
    process.platform === 'win32' ? 'multicc-gateway.exe' : 'multicc-gateway');
}


const root = assertTestDir(fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-completion-e2e-')));
const dataDir = path.join(root, 'data');
fs.mkdirSync(dataDir);
const scenarios = [
  ['codex', 'completed', false], ['codex', 'failed', true], ['codex', 'unknown', true],
  ['codex', 'late-exit-error', true], ['claude', 'completed', false], ['claude', 'failed', true],
  ['opencode', 'completed', false], ['opencode', 'tool-stop', true],
  ['pi', 'completed', false], ['pi', 'failed', true], ['pi', 'unknown', true],
  ['pi', 'late-exit-error', true],
  ['codex', 'recovered-http', false], ['codex', 'recovered-transport', false],
  ['codex', 'recovered-disconnect', false],
];
const write = (kind, data) => fs.writeFileSync(path.join(dataDir, kind + '.json'), JSON.stringify({
  __multiccSchema: { kind, version: 1, writtenAt: new Date().toISOString() }, data,
}));
write('sessions', []);
write('directories', []);
const scenarioFile = path.join(root, 'scenario');
const commands = {};
for (const cli of ['codex', 'claude', 'opencode', 'pi']) {
  const file = path.join(root, `fake-${cli}.cjs`);
  commands[cli.toUpperCase() + '_CMD'] = file;
  fs.writeFileSync(file, `#!/usr/bin/env node
const fs = require('node:fs');
const readline = require('node:readline');
const cli = ${JSON.stringify(cli)};
const mode = fs.readFileSync(${JSON.stringify(scenarioFile)}, 'utf8');
const emit = event => process.stdout.write(JSON.stringify(event) + '\\n');
const rpc = message => emit({ jsonrpc: '2.0', ...message });
function reply() {
  const text = 'native-answer:' + cli + ':' + mode;
  if (cli === 'pi') {
    emit({ type: 'session', version: 3, id: '11111111-1111-4111-8111-111111111111' });
    const message = { role: 'assistant', content: [{ type: 'text', text }],
      stopReason: mode === 'failed' ? 'error' : 'stop',
      errorMessage: mode === 'failed' ? 'mock provider failed' : undefined,
      usage: { input: 1, output: 1, cacheRead: 0, cacheWrite: 0, cost: { total: 0 } } };
    emit({ type: 'message_update', assistantMessageEvent: { type: 'text_delta', delta: text } });
    emit({ type: 'message_end', message });
    if (mode !== 'unknown') emit({ type: 'agent_end', messages: [message], willRetry: false });
  } else if (cli === 'codex') {
    emit({ type: 'thread.started', thread_id: 'thread-' + mode });
    const recoveredErrors = {
      'recovered-http': 'upstream HTTP 502',
      'recovered-transport': 'stream disconnected before completion: error sending request',
      'recovered-disconnect': 'stream disconnected before completion: missing response.completed',
    };
    if (recoveredErrors[mode]) emit({ type: 'error', message: recoveredErrors[mode] });
    emit({ type: 'item.completed', item: { type: 'agent_message', text } });
    if (mode !== 'unknown') emit({ type: mode === 'failed' ? 'turn.failed' : 'turn.completed', usage: {}, error: mode === 'failed' ? { message: 'failure' } : undefined });
  } else if (cli === 'claude') {
    emit({ type: 'assistant', message: { content: [{ type: 'text', text }] } });
    emit({ type: 'result', subtype: 'success', is_error: mode === 'failed', terminal_reason: mode === 'failed' ? 'api_error' : 'completed', usage: {} });
  }
  if (cli !== 'claude') process.exitCode = mode === 'late-exit-error' ? 1 : 0;
}
if (cli === 'opencode') {
  readline.createInterface({ input: process.stdin }).on('line', line => {
    const message = JSON.parse(line);
    const respond = result => rpc({ id: message.id, result });
    if (message.method === 'initialize') {
      respond({
        protocolVersion: 1,
        agentCapabilities: { loadSession: true },
        agentInfo: { name: 'fake-opencode' },
      });
    } else if (message.method === 'session/new') {
      respond({ sessionId: 'session-' + mode, configOptions: [] });
    } else if (message.method === 'session/load') {
      respond({ configOptions: [] });
    } else if (message.method === 'session/set_config_option') {
      respond({ configOptions: [] });
    } else if (message.method === 'session/prompt') {
      const sessionId = message.params.sessionId;
      rpc({ method: 'session/update', params: {
        sessionId,
        update: {
          sessionUpdate: 'agent_message_chunk',
          messageId: 'answer-1',
          content: { type: 'text', text: 'native-answer:opencode:' + mode },
        },
      } });
      if (mode === 'tool-stop') {
        rpc({ method: 'session/update', params: {
          sessionId,
          update: {
            sessionUpdate: 'tool_call', toolCallId: 'tool-1', title: 'read',
            kind: 'read', status: 'completed', rawInput: { path: 'README.md' },
            content: [{ type: 'content', content: { type: 'text', text: 'ok' } }],
          },
        } });
      }
      respond({
        stopReason: mode === 'tool-stop' ? 'max_turn_requests' : 'end_turn',
        usage: { inputTokens: 1, outputTokens: 1, totalTokens: 2 },
      });
    }
  });
} else if (cli === 'claude' && process.argv.includes('--input-format')) {
  let pending = '';
  process.stdin.on('data', data => {
    pending += data;
    while (pending.includes('\\n')) {
      const i = pending.indexOf('\\n'), message = JSON.parse(pending.slice(0, i)); pending = pending.slice(i + 1);
      if (message.type === 'control_request') emit({ type: 'control_response', response: { subtype: 'success', request_id: message.request_id, response: {} } });
      else if (message.type === 'user') reply();
    }
  });
} else reply();
`, { mode: 0o755 });
}
fs.writeFileSync(scenarioFile, 'completed');
const delay = ms => new Promise(resolve => setTimeout(resolve, ms));
let server, output = '', ws;
async function stop() {
  ws?.terminate();
  if (!server || server.exitCode !== null || server.signalCode !== null) return;
  const done = new Promise(resolve => server.once('exit', resolve));
  server.kill('SIGTERM');
  const timer = setTimeout(() => server.kill('SIGKILL'), 5000);
  await done;
  clearTimeout(timer);
}

(async () => {
  try {
    const probe = net.createServer(); probe.listen(0, '127.0.0.1');
    await new Promise(resolve => probe.once('listening', resolve));
    const port = probe.address().port; await new Promise(resolve => probe.close(resolve));
    const base = `http://127.0.0.1:${port}`;
    server = spawn(gatewayBinary(), ['serve', '--cwd', ROOT, '--node', process.execPath, 'server.js'], {
      cwd: ROOT, env: { ...isolatedHostEnv(), ...commands,
        // Claude chat uses the bundled SDK engine now, not CLAUDE_CMD. Keep
        // that engine on this fixture too, so no real model request can run.
        MULTICC_CLAUDE_BIN: commands.CLAUDE_CMD,
        HOME: root, USERPROFILE: root, CLAUDE_CONFIG_DIR: path.join(root, 'claude'),
        PORT: String(port), HOST: '127.0.0.1', NODE_ENV: 'test', ACCESS_TOKEN: 'completion-test',
        MULTICC_DATA_DIR: dataDir, MULTICC_MEMORY_ROOT: path.join(dataDir, 'memories'),
        PI_CODING_AGENT_DIR: path.join(root, 'pi-agent'),
        MULTICC_ENV_FILE: path.join(root, 'test.env'), MULTICC_TASK_SHELLS: '0', ASR_LOCAL: 'off',
        // Fake turns must not launch the runner's real Chrome for quota checks.
        // An explicit unavailable binary prevents fallback to installed browsers
        // and profile writes racing temporary-directory cleanup after host exit.
        MULTICC_CHROME_BIN: path.join(root, 'no-chrome'),
        CODEX_OAUTH_AUTO_REFRESH: '0', CLAUDE_OAUTH_AUTO_REFRESH: '0',
        MULTICC_ORCHESTRATION_WORKER_INTERVAL_MS: '60000' }, stdio: ['ignore', 'pipe', 'pipe'],
    });
    for (const s of [server.stdout, server.stderr]) s.on('data', chunk => { output = (output + chunk).slice(-60000); });
    await waitServerReady(base, { attempts: 150, child: server, output: () => output, message: 'isolated host ready' });
    const repoDir = path.join(root, 'repo'); fs.mkdirSync(repoDir);
    const git = args => execFileSync('git', ['-C', repoDir, ...args], { stdio: 'pipe' });
    git(['init', '-q']); git(['config', 'user.email', 'test@example.invalid']); git(['config', 'user.name', 'Test']);
    fs.writeFileSync(path.join(repoDir, 'README.md'), 'Test workspace\n');
    git(['add', '.']); git(['commit', '-qm', 'initial']);
    const post = async (url, body) => {
      const response = await fetch(base + url, { method: 'POST',
        headers: { Authorization: 'Bearer completion-test', 'Content-Type': 'application/json' }, body: JSON.stringify(body) });
      const data = await response.json(); assert.ok(response.ok, JSON.stringify(data)); return data;
    };
    const directory = await post('/api/directories', { name: 'completion-test', path: repoDir });
    const dirId = directory.id || directory.directory.id;
    for (const [cli, mode, partial] of scenarios) {
      const session = await post(`/api/directories/${dirId}/sessions`, { cli, kind: 'chat', label: `${cli}-${mode}` });
      const sid = session.id || session.session.id;
      fs.writeFileSync(scenarioFile, mode);
      ws = new WebSocket(`${base}/ws/chat?session=${sid}`, { headers: { Authorization: 'Bearer completion-test' } });
      const frames = [];
      await new Promise((resolve, reject) => {
        const timer = setTimeout(() => reject(new Error(`${sid} init missing: ${JSON.stringify(frames)}`)), 5000);
        ws.once('error', error => { clearTimeout(timer); reject(error); });
        ws.on('message', raw => {
          const event = JSON.parse(String(raw)); frames.push(event);
          if (event.type === 'system' && event.subtype === 'init') { clearTimeout(timer); resolve(); }
        });
      });
      const ended = new Promise((resolve, reject) => {
        const timer = setTimeout(() => reject(new Error(`${sid} did not finalize: ${JSON.stringify(frames).slice(-3000)}`)), 15000);
        ws.once('close', () => { clearTimeout(timer); reject(new Error(`${sid} socket closed`)); });
        ws.on('message', raw => {
          const event = JSON.parse(String(raw));
          if (event.type === 'stream_end') { clearTimeout(timer); resolve(); }
        });
      });
      ws.send(JSON.stringify({ type: 'user_message', taskShell: true, clientMsgId: `completion-${cli}-${mode}`, text: `check ${sid}` }));
      await ended;
      const history = await (await fetch(`${base}/api/sessions/${sid}/history`, {
        headers: { Authorization: 'Bearer completion-test' },
      })).json();
      const messages = Array.isArray(history) ? history : history.messages;
      const answer = messages?.find(m => m.role === 'assistant' && m.content?.includes(`native-answer:${cli}:${mode}`));
      assert.ok(answer, `${sid} retains output`);
      assert.equal(answer.partial === true, partial, `${sid} finality`);
      assert.equal(frames.some(e => e.type === 'result'), !partial || cli === 'claude', `${sid} final result frame`);
      if (mode.startsWith('recovered-')) {
        assert.equal(frames.some(e => e.type === 'api_error_policy'), false, `${sid} no stale error adjudication`);
        assert.ok(output.split('\n').some(line => line.includes('chat_provider_error_observed')
          && line.includes(sid)), `${sid} retains diagnostic log`);
      }
      console.log(`PASS ${sid}: ${partial ? 'partial' : 'durable final'}`);
      ws.terminate(); ws = null;
    }
  } catch (error) { console.error(output); throw error; }
  finally { await stop(); await fs.promises.rm(root, { recursive: true, force: true, maxRetries: 5 }); }
})().catch(error => { console.error(error); process.exitCode = 1; });

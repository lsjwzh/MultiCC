'use strict';

// Test upstream for native/gateway. It parses the PROXY v1 line itself (the
// real Node child is src/gateway-child.js, and these tests must not depend on
// it) and then hands the socket to an ordinary http.Server, exactly like the
// real child does.
//
// Modes (FIXTURE_MODE), all served over HTTP:
//   echo               full HTTP fixture (routes below); the default
//   no-listen          write `ready` and stay alive without listening (503 test)
//   exit-1-once        exit 1 on the first run, serve afterwards
//   exit-75-once       exit 75 on the first run (the 75 relaunch test)
//   exit-0-on-connect  exit 0 as soon as an internal connection arrives
//
// Routes:
//   GET  /proxy       JSON { id, line } — the PROXY line this connection sent
//   GET  /one /two    plain text
//   POST /echo        echo the request body back byte for byte
//   GET  /bulk-down   8 MiB of a deterministic pattern (i * 31 + 7, mod 256)
//   GET  /sse         chunked text/event-stream: first chunk, pause, second
//   GET  /headers     JSON of method/url/version/rawHeaders + X-Response-Case
//   GET  /close       `Connection: close` response
//   GET  /hangup      answer normally, then close the internal connection
//   GET  /upgrade     upgrade event: 101, then echo raw bytes
//
// FIXTURE_STATE_DIR receives runs/pids.log/ports.log/ready, one JSON line per
// accepted internal connection in connections.log, one per HTTP request in
// requests.log, and closed connection ids in closed.log.
// FIXTURE_SIGNAL_MARKER, when set, makes SIGINT write that file and exit 0.

const net = require('node:net');
const http = require('node:http');
const fs = require('node:fs');
const path = require('node:path');

// Same contract as the real Node child (docs/gateway.md §3): EOF on stdin means
// the front door is gone, so never outlive it as an orphan.
process.stdin.on('end', () => process.exit(0));
process.stdin.on('error', () => process.exit(0));
process.stdin.resume();

const mode = process.env.FIXTURE_MODE || 'echo';
const stateDir = process.env.FIXTURE_STATE_DIR || process.cwd();
fs.mkdirSync(stateDir, { recursive: true });

const runsFile = path.join(stateDir, 'runs');
let run = 1;
try { run = Number(fs.readFileSync(runsFile, 'utf8')) + 1; } catch (_) { /* first run */ }
fs.writeFileSync(runsFile, String(run));

const internalPort = Number(process.env.MULTICC_GATEWAY_INTERNAL_PORT);
fs.appendFileSync(path.join(stateDir, 'ports.log'), `${internalPort}\n`);
fs.appendFileSync(path.join(stateDir, 'pids.log'), `${process.pid}\n`);

const signalMarker = process.env.FIXTURE_SIGNAL_MARKER;
if (signalMarker) {
  process.on('SIGINT', () => {
    fs.writeFileSync(signalMarker, 'SIGINT');
    process.exit(0);
  });
}

if (mode === 'no-listen') {
  fs.writeFileSync(path.join(stateDir, 'ready'), String(run));
  setInterval(() => {}, 1 << 30);
  return;
}
if (mode === 'exit-1-once' && run === 1) process.exit(1);
if (mode === 'exit-75-once' && run === 1) process.exit(75);

// Protocol-only fixture: production uses the Rust addon actor. No authority
// decisions here; native gateway tests can explicitly rotate this live value.
const crypto = require('node:crypto');
let fixtureToken = process.env.ACCESS_TOKEN || '';
if (!fixtureToken) {
  try { fixtureToken = /^ACCESS_TOKEN=(.*)$/m.exec(fs.readFileSync('.env', 'utf8'))?.[1] || ''; } catch {}
}
let revision = 0;
let fixtureTicketSpent = false;
let fixtureShutdown = false;
// Set once the scripted Node child has been asked to refresh the Codex catalog;
// the next codex-state answer can then report the post-refresh snapshot.
let refreshed = false;
const controlPort = Number(process.env.MULTICC_GATEWAY_AUTH_PORT);
const capability = process.env.MULTICC_GATEWAY_AUTH_CAPABILITY;
delete process.env.MULTICC_GATEWAY_AUTH_PORT;
delete process.env.MULTICC_GATEWAY_AUTH_CAPABILITY;
const sign = text => crypto.createHmac('sha256', capability).update(text).digest('base64url');
function controlConnect() {
  const socket = net.connect(controlPort, '127.0.0.1');
  let phase = 0, nonce, buffered = Buffer.alloc(0);
  const send = value => {
    const body = Buffer.from(JSON.stringify(value));
    const size = Buffer.alloc(4); size.writeUInt32BE(body.length);
    socket.write(Buffer.concat([size, body]));
  };
  socket.on('error', () => {});
  socket.on('close', () => setTimeout(controlConnect, 50).unref());
  socket.on('data', chunk => {
    buffered = Buffer.concat([buffered, chunk]);
    while (buffered.length >= 4) {
      const size = buffered.readUInt32BE();
      if (!size || size > 65536) return socket.destroy();
      if (buffered.length < size + 4) return;
      const value = JSON.parse(buffered.subarray(4, size + 4));
      buffered = buffered.subarray(size + 4);
      if (phase === 0) { nonce = value; send(sign(`child:${nonce}`)); phase = 1; }
      else if (phase === 1) { if (value !== sign(`parent:${nonce}`)) return socket.destroy(); phase = 2; }
      else if (value.op === 'snapshot') send({ kind: 'snapshot', secret: fixtureToken, shutting_down: fixtureShutdown, revision });
      // The one ticket this fixture will redeem: for `/ws/remote-screen` only,
      // and only once, like the real runtime's path-bound one-use tickets. It
      // lets a `--node` test prove the front door redeems over the control
      // channel instead of skipping redemption when it owns no local runtime.
      else if (value.op === 'consume_ticket' && value.ticket === 'fixture-ticket'
        && value.path === '/ws/remote-screen' && !fixtureTicketSpent) {
        fixtureTicketSpent = true;
        send({ kind: 'redeemed', path: value.path, expires_at: Date.now() + 60000, metadata: {} });
      }
      else send({ kind: 'invalid' });
    }
  });
}
controlConnect();

// Workspace source control (docs/gateway.md §21, §51): the front door asks the
// share store for scoped fleet decisions. The real child is the Rust addon's
// `Store`; this fixture answers `Authorize` from FIXTURE_HOST_SCRIPT.fleet and
// appends every input to source-authorize.jsonl. Framing differs from the auth
// channel: requests and replies are chunk lists terminated by a zero length.
const sourcePort = Number(process.env.MULTICC_GATEWAY_SOURCE_PORT);
const sourceCapability = process.env.MULTICC_GATEWAY_SOURCE_CAPABILITY;
delete process.env.MULTICC_GATEWAY_SOURCE_PORT;
delete process.env.MULTICC_GATEWAY_SOURCE_CAPABILITY;
const sourceLog = path.join(stateDir, 'source-authorize.jsonl');
function workspaceControl() {
  const socket = net.connect(sourcePort, '127.0.0.1');
  const sourceSign = text => crypto.createHmac('sha256', sourceCapability).update(text).digest('base64url');
  let phase = 0, nonce, buffered = Buffer.alloc(0), message = Buffer.alloc(0);
  const chunk = value => {
    const body = Buffer.from(JSON.stringify(value));
    const head = Buffer.alloc(4); head.writeUInt32BE(body.length);
    socket.write(Buffer.concat([head, body]));
  };
  // The addon answers with `reply(...)`: a JSON *string* holding the reply
  // object, written with `write_chunks`. Stringify twice to match it.
  const send = value => {
    chunk(JSON.stringify(value));
    socket.write(Buffer.alloc(4)); // zero-length terminator
  };
  const internal = { ok: false, error: { code: 'WORKSPACE_SHARING_INTERNAL', message: '工作区分享操作失败', status: 500, metadata: {} } };
  const answer = request => {
    const authorize = request == null ? null : request.Authorize;
    if (!authorize) return send(internal);
    let input;
    try { input = JSON.parse(authorize.input); } catch (_) { return send(internal); }
    fs.appendFileSync(sourceLog, `${JSON.stringify(input)}\n`);
    let script = {};
    try { script = JSON.parse(fs.readFileSync(process.env.FIXTURE_HOST_SCRIPT, 'utf8')); } catch (_) {}
    const fleet = script.fleet || {};
    if (fleet.mode === 'destroy') return socket.destroy();
    if (fleet.mode === 'error') return send(internal);
    const answers = fleet.authorize || {};
    const allowed = Object.prototype.hasOwnProperty.call(answers, input.pathname)
      ? answers[input.pathname] === true
      : fleet.default === true;
    send({ ok: true, value: allowed });
  };
  socket.on('error', () => {});
  socket.on('close', () => setTimeout(workspaceControl, 50).unref());
  socket.on('data', raw => {
    buffered = Buffer.concat([buffered, raw]);
    for (;;) {
      if (buffered.length < 4) return;
      const size = buffered.readUInt32BE();
      if (size > 65536) return socket.destroy();
      if (buffered.length < size + 4) return;
      const body = buffered.subarray(4, size + 4);
      buffered = buffered.subarray(size + 4);
      if (phase === 0) { nonce = JSON.parse(body); chunk(sourceSign(`child:${nonce}`)); phase = 1; continue; }
      if (phase === 1) {
        if (JSON.parse(body) !== sourceSign(`parent:${nonce}`)) return socket.destroy();
        phase = 2;
        // Scoped-auth tests start requesting at once; the marker makes the
        // handshake completion observable without a sleep.
        fs.writeFileSync(path.join(stateDir, 'source-ready'), '1');
        continue;
      }
      if (!size) { let request = null; try { request = JSON.parse(message); } catch (_) {} message = Buffer.alloc(0); answer(request); continue; }
      message = Buffer.concat([message, body]);
    }
  });
}
if (sourcePort && sourceCapability) workspaceControl();

const connectionsLog = path.join(stateDir, 'connections.log');
const requestsLog = path.join(stateDir, 'requests.log');
const closedLog = path.join(stateDir, 'closed.log');

function bulkBlock() {
  const block = Buffer.alloc(65536);
  for (let i = 0; i < block.length; i++) block[i] = (i * 31 + 7) & 0xff;
  return block;
}

const server = http.createServer((req, res) => {
  const id = req.socket.__gatewayConnectionId;
  fs.appendFileSync(requestsLog, `${JSON.stringify({
    id,
    method: req.method,
    url: req.url,
    version: req.httpVersion,
    rawHeaders: req.rawHeaders,
  })}\n`);

  const route = req.url.split('?')[0];
  if (route === '/fixture/rotate') {
    const chunks = []; req.on('data', chunk => chunks.push(chunk));
    req.on('end', () => { fixtureToken = Buffer.concat(chunks).toString(); revision++; res.end('ok'); });
    return;
  }
  if (route === '/fixture/shutdown') { fixtureShutdown = true; res.end('ok'); return; }
  if (route === '/proxy') {
    const line = req.socket.__proxyLine || '';
    const body = JSON.stringify({ id, line });
    res.writeHead(200, { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(body) });
    res.end(body);
    return;
  }
  if (route === '/env') {
    // What the child inherited: a .env-only key must be absent here (Node
    // reads .env itself), PORT is the front door's public port.
    const body = JSON.stringify({
      FIXTURE_DOTENV_ONLY: process.env.FIXTURE_DOTENV_ONLY ?? null,
      PORT: process.env.PORT ?? null,
    });
    res.writeHead(200, { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(body) });
    res.end(body);
    return;
  }
  if (route === '/headers') {
    const body = JSON.stringify({
      method: req.method,
      url: req.url,
      version: req.httpVersion,
      rawHeaders: req.rawHeaders,
    });
    res.writeHead(200, {
      'Content-Type': 'application/json',
      'Content-Length': Buffer.byteLength(body),
      'X-Response-Case': 'kept',
    });
    res.end(body);
    return;
  }
  // Host port for the file browser: the test script maps `fileTransfer` keys
  // (`<op>:<session>`, then `<op>`) to the answer the shim would have built.
  if (route === '/api/__host/file-transfer' && req.method === 'POST') {
    const chunks = [];
    req.on('data', chunk => chunks.push(chunk));
    req.on('end', () => {
      const input = JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}');
      fs.appendFileSync(path.join(stateDir, 'file-transfer-calls.jsonl'), `${JSON.stringify(input)}\n`);
      let script = {};
      try { script = JSON.parse(fs.readFileSync(process.env.FIXTURE_HOST_SCRIPT, 'utf8')); } catch (_) {}
      if (script.hostDown === true) { req.socket.destroy(); return; }
      const answers = script.fileTransfer || {};
      const key = `${input.op}:${input.session || ''}`;
      const out = Object.prototype.hasOwnProperty.call(answers, key)
        ? answers[key]
        : (answers[input.op] || { ok: false });
      const text = JSON.stringify(out);
      res.writeHead(200, { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(text) });
      res.end(text);
    });
    return;
  }
  // Host port for the plugin cluster (`src/routes/plugins.js`): the test
  // script's `plugins` object supplies the Node-side facts.
  //   entries           id -> { found: false } | { found: true, dir, ui }
  //   entries[id].raw   that whole answer verbatim (malformed-shape tests)
  //   active            one boolean per channelStillActive item
  //   activeDown        answer { ok: false } for channelStillActive
  //   channels          the channelsStatus answer fields ({ available, plugins,
  //                     usage }) and `down` for { ok: false }
  //   channelsRaw       the whole channelsStatus reply text, verbatim (so a
  //                     test can put number spellings JSON.stringify avoids,
  //                     such as -0, on the wire)
  //   answer            one verbatim answer for every op
  if (route === '/api/__host/plugins' && req.method === 'POST') {
    const chunks = [];
    req.on('data', chunk => chunks.push(chunk));
    req.on('end', () => {
      const input = JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}');
      fs.appendFileSync(path.join(stateDir, 'plugins-calls.jsonl'), `${JSON.stringify(input)}\n`);
      let script = {};
      try { script = JSON.parse(fs.readFileSync(process.env.FIXTURE_HOST_SCRIPT, 'utf8')); } catch (_) {}
      const plugins = script.plugins || {};
      if (script.hostDown === true || plugins.hostDown === true) { req.socket.destroy(); return; }
      if (input.op === 'channelsStatus' && typeof plugins.channelsRaw === 'string') {
        const text = plugins.channelsRaw;
        res.writeHead(200, { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(text) });
        res.end(text);
        return;
      }
      let out;
      if (plugins.answer !== undefined) {
        out = plugins.answer;
      } else if (input.op === 'findPlugin') {
        const entries = plugins.entries || {};
        const entry = Object.prototype.hasOwnProperty.call(entries, input.id)
          ? entries[input.id]
          : { found: false };
        out = entry && entry.raw !== undefined ? entry.raw : { ok: true, ...entry };
      } else if (input.op === 'channelStillActive') {
        const items = Array.isArray(input.items) ? input.items : [];
        if (plugins.activeDown === true) out = { ok: false, error: { message: 'registry unavailable' } };
        else {
          const active = Array.isArray(plugins.active) ? plugins.active : [];
          out = { ok: true, active: items.map((_, index) => Boolean(active[index])) };
        }
      } else if (input.op === 'channelsStatus') {
        const channels = plugins.channels || {};
        if (channels.down === true) out = { ok: false };
        else out = {
          ok: true,
          available: channels.available === undefined ? false : channels.available,
          plugins: channels.plugins === undefined ? [] : channels.plugins,
          usage: channels.usage === undefined ? [] : channels.usage,
        };
      } else {
        const text = JSON.stringify({ error: 'unknown host operation' });
        res.writeHead(400, { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(text) });
        res.end(text);
        return;
      }
      const text = JSON.stringify(out);
      res.writeHead(200, { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(text) });
      res.end(text);
    });
    return;
  }
  // Host port for routes that need in-process Node state (docs/gateway.md §10).
  // FIXTURE_HOST_SCRIPT names a JSON file the test writes: subagent defaults,
  // the session projection, provider facts and per-session patch outcomes.
  if (route === '/api/__host/subagent-defaults' && req.method === 'POST') {
    const chunks = [];
    req.on('data', chunk => chunks.push(chunk));
    req.on('end', () => {
      const input = JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}');
      fs.appendFileSync(path.join(stateDir, 'host-calls.jsonl'), `${JSON.stringify(input)}\n`);
      let script = {};
      try { script = JSON.parse(fs.readFileSync(process.env.FIXTURE_HOST_SCRIPT, 'utf8')); } catch (_) {}
      if (script.hostDown === true) { req.socket.destroy(); return; }
      let out;
      if (input.op === 'state') {
        out = { subagent: script.subagent === undefined ? null : script.subagent, sessions: script.sessions || [] };
      } else if (input.op === 'facts') {
        out = (script.facts && script.facts[input.providerId]) || { valid: false, proxyable: false, official: false };
      } else if (input.op === 'persist') {
        if (script.persistFail === true) out = { ok: false };
        else {
          fs.writeFileSync(path.join(stateDir, 'persisted.json'), JSON.stringify(input.defaults));
          out = { ok: true };
        }
      } else if (input.op === 'patch') {
        const p = (script.patches && script.patches[input.sessionId]) || {};
        if (p.compat === true) out = { ok: true, compat: true };
        else if (p.threw === true) out = { ok: true, status: 500, detail: 'session patch rejected' };
        else if (typeof p.status === 'number' && p.status !== 200) out = { ok: true, status: p.status, detail: p.detail || 'session patch rejected' };
        else out = { ok: true, status: 200, deferred: p.deferred === true };
        fs.appendFileSync(path.join(stateDir, 'patches.jsonl'), `${JSON.stringify({ sessionId: input.sessionId, subagent: input.subagent, dryRun: input.dryRun })}\n`);
      } else {
        out = { ok: false };
      }
      const text = JSON.stringify(out);
      res.writeHead(200, { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(text) });
      res.end(text);
    });
    return;
  }
  // Host port for the cross-CLI switch (docs/gateway.md §10). The scripted
  // answers are keyed `<op>:<sessionId>`, then `<op>`; every input is appended
  // to cli-switch-calls.jsonl so a test can prove a refusal never reached Node.
  if (route === '/api/__host/cli-switch' && req.method === 'POST') {
    const chunks = [];
    req.on('data', chunk => chunks.push(chunk));
    req.on('end', () => {
      const input = JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}');
      fs.appendFileSync(path.join(stateDir, 'cli-switch-calls.jsonl'), `${JSON.stringify(input)}\n`);
      let script = {};
      try { script = JSON.parse(fs.readFileSync(process.env.FIXTURE_HOST_SCRIPT, 'utf8')); } catch (_) {}
      const config = script.cliSwitch || {};
      if (script.hostDown === true || config.hostDown === true) { req.socket.destroy(); return; }
      const answers = config.answers || {};
      const key = `${input.op}:${input.sessionId || ''}`;
      let out;
      if (Object.prototype.hasOwnProperty.call(answers, key)) out = answers[key];
      else if (Object.prototype.hasOwnProperty.call(config, input.op)) out = config[input.op];
      else if (input.op === 'facts') out = { ok: true, exists: false, internalSlot: false, session: null, supported: [] };
      else if (input.op === 'noop') out = { ok: false, error: { message: 'unexpected noop' } };
      else out = { ok: false, error: { message: 'unexpected switch' } };
      const text = JSON.stringify(out);
      res.writeHead(200, { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(text) });
      res.end(text);
    });
    return;
  }
  // Rust balance/relay routes: script the host facts, never a public Node route.
  if ((route === '/api/__host/provider-balance' || route === '/api/__host/provider-relay') && req.method === 'POST') {
    const chunks = [];
    req.on('data', chunk => chunks.push(chunk));
    req.on('end', () => {
      const input = JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}');
      const balance = route.endsWith('provider-balance');
      fs.appendFileSync(path.join(stateDir, balance ? 'balance-calls.jsonl' : 'relay-calls.jsonl'), `${JSON.stringify(input)}\n`);
      let script = {};
      try { script = JSON.parse(fs.readFileSync(process.env.FIXTURE_HOST_SCRIPT, 'utf8')); } catch (_) {}
      const config = (balance ? script.providerBalance : script.providerRelay) || {};
      if (script.hostDown || config.hostDown) { req.socket.destroy(); return; }
      const answers = config.answers || {};
      const key = `${input.op}:${input.id || ''}`;
      const value = Object.prototype.hasOwnProperty.call(answers, key) ? answers[key]
        : Object.prototype.hasOwnProperty.call(answers, input.op) ? answers[input.op]
          : input.op === 'admission' ? { allowed: true, headers: {} } : { ok: true };
      const text = JSON.stringify(value);
      const send = () => {
        res.writeHead(200, { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(text) });
        res.end(text);
      };
      if (config.delayMs) setTimeout(send, config.delayMs); else send();
    });
    return;
  }
  // Host port for the model catalog routes (docs/gateway.md §32). The script
  // file describes each Node-side answer: CLI catalogs, the live provider
  // fetch and the official Codex catalog runtime.
  if (route === '/api/__host/model-catalogs' && req.method === 'POST') {
    const chunks = [];
    req.on('data', chunk => chunks.push(chunk));
    req.on('end', () => {
      const input = JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}');
      fs.appendFileSync(path.join(stateDir, 'model-calls.jsonl'), `${JSON.stringify(input)}\n`);
      let script = {};
      try { script = JSON.parse(fs.readFileSync(process.env.FIXTURE_HOST_SCRIPT, 'utf8')); } catch (_) {}
      if (script.hostDown === true) { req.socket.destroy(); return; }
      const catalogs = script.catalogs || {};
      const codex = script.codex || {};
      const send = value => {
        const text = JSON.stringify(value);
        res.writeHead(200, { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(text) });
        res.end(text);
      };
      if (Object.prototype.hasOwnProperty.call(catalogs, input.op)) {
        return send(catalogs[input.op]);
      }
      if (input.op === 'provider') {
        const entry = (script.providers && script.providers[input.providerId]) || script.provider;
        return send(entry || { status: 200, body: { models: [], source: 'fallback' } });
      }
      if (input.op === 'codex-state') {
        if (codex.stateError === true) return send({ error: true });
        const states = codex.states || {};
        const state = states[input.providerId];
        if (!state) return send({ found: false });
        if (refreshed && codex.peekAfterRefresh) return send({ ...state, peek: codex.peekAfterRefresh });
        return send(state);
      }
      if (input.op === 'codex-refresh') {
        if (codex.refreshError === true) return send({ error: true });
        const finish = () => {
          refreshed = true;
          fs.appendFileSync(path.join(stateDir, 'model-refresh.jsonl'), `${JSON.stringify(input)}\n`);
          send({ ok: true });
        };
        if (input.wait === true && codex.refreshDelayMs) return setTimeout(finish, codex.refreshDelayMs);
        return finish();
      }
      send({ error: true });
    });
    return;
  }
  // Host port for the agent resource routes (docs/gateway.md §33). The script
  // file carries the installed skills, the preset payloads and the Claude
  // history rows the Rust side turns into responses.
  if (route === '/api/__host/agent-resources' && req.method === 'POST') {
    const chunks = [];
    req.on('data', chunk => chunks.push(chunk));
    req.on('end', () => {
      const input = JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}');
      fs.appendFileSync(path.join(stateDir, 'agent-calls.jsonl'), `${JSON.stringify(input)}\n`);
      let script = {};
      try { script = JSON.parse(fs.readFileSync(process.env.FIXTURE_HOST_SCRIPT, 'utf8')); } catch (_) {}
      if (script.hostDown === true) { req.socket.destroy(); return; }
      const agent = script.agent || {};
      const send = value => {
        const text = JSON.stringify(value);
        res.writeHead(200, { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(text) });
        res.end(text);
      };
      if (input.op === 'skills') {
        if (agent.skillsDown === true) return send({ ok: false });
        return send({ ok: true, skills: agent.skills || [] });
      }
      if (input.op === 'presets') {
        if (agent.presetsDown === true) return send({ ok: false });
        // Verbatim: the script object carries `ok` itself, like `catalogs`.
        return send(agent.data || {});
      }
      if (input.op === 'preset') {
        if (agent.presetsDown === true) return send({ ok: false });
        const presets = agent.presets || {};
        if (Object.prototype.hasOwnProperty.call(presets, input.id)) {
          return send({ ok: true, found: true, preset: presets[input.id] });
        }
        return send({ ok: true, found: false });
      }
      if (input.op === 'claude-sessions') {
        if (agent.sessionsDown === true) return send({ ok: false });
        return send({ ok: true, sessions: agent.sessions || [] });
      }
      if (input.op === 'claude-session-delete') {
        const remove = agent.remove || {};
        const key = `${input.project}/${input.id}`;
        return send(Object.prototype.hasOwnProperty.call(remove, key)
          ? remove[key]
          : { ok: false, error: 'not found' });
      }
      send({ ok: false });
    });
    return;
  }
  // Host port for the secrets vault routes. The script file carries the
  // metadata rows the list route re-emits and the scripted outcome of each
  // write, so the Rust side can be driven through 201/200/404/409/503.
  if (route === '/api/__host/secrets-vault' && req.method === 'POST') {
    const chunks = [];
    req.on('data', chunk => chunks.push(chunk));
    req.on('end', () => {
      const input = JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}');
      fs.appendFileSync(path.join(stateDir, 'secret-calls.jsonl'), `${JSON.stringify(input)}\n`);
      let script = {};
      try { script = JSON.parse(fs.readFileSync(process.env.FIXTURE_HOST_SCRIPT, 'utf8')); } catch (_) {}
      if (script.hostDown === true) { req.socket.destroy(); return; }
      const secret = script.secret || {};
      const send = value => {
        const text = JSON.stringify(value);
        res.writeHead(200, { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(text) });
        res.end(text);
      };
      if (secret.down === true) return send({ ok: false });
      if (input.op === 'list') {
        return send({ ok: true, entries: secret.entries || [] });
      }
      if (input.op === 'upsert') {
        if (secret.upsert && typeof secret.upsert === 'object') return send(secret.upsert);
        return send({
          ok: true,
          entry: { name: input.name, description: '', source: 'user', createdAt: null, updatedAt: null },
          created: true,
        });
      }
      if (input.op === 'rename') {
        if (secret.rename && typeof secret.rename === 'object') return send(secret.rename);
        return send({
          ok: true,
          entry: { name: input.to, description: '', source: 'user', createdAt: null, updatedAt: null },
        });
      }
      if (input.op === 'remove') {
        return send(secret.remove || { ok: true });
      }
      if (input.op === 'reveal') {
        return send(secret.reveal || { ok: false, reason: 'missing' });
      }
      send({ ok: false });
    });
    return;
  }
  // Host port for the token-usage role snapshot and the persisted ledger
  // (src/routes/host-read-host.js). The script file carries the per-session
  // snapshots and the ledger object; every call is appended so the tests can
  // assert the exact op and session the front door sent.
  if (route === '/api/__host/token-usage' && req.method === 'POST') {
    const chunks = [];
    req.on('data', chunk => chunks.push(chunk));
    req.on('end', () => {
      const input = JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}');
      fs.appendFileSync(path.join(stateDir, 'token-usage-calls.jsonl'), `${JSON.stringify(input)}\n`);
      let script = {};
      try { script = JSON.parse(fs.readFileSync(process.env.FIXTURE_HOST_SCRIPT, 'utf8')); } catch (_) {}
      if (script.hostDown === true) { req.socket.destroy(); return; }
      const usage = script.tokenUsage || {};
      const send = value => {
        const text = JSON.stringify(value);
        res.writeHead(200, { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(text) });
        res.end(text);
      };
      if (usage.down === true) return send({ ok: false });
      if (input.op === 'snapshot') {
        return send({ ok: true, payload: (usage.snapshots && usage.snapshots[input.session]) || { main: null, sub: null, subByProvider: [] } });
      }
      if (input.op === 'ledger') {
        return send({ ok: true, payload: usage.ledger || {} });
      }
      send({ ok: false });
    });
    return;
  }
  // Host port for the quota & pricing routes retired from nine modules
  // (src/routes/quota-host.js, native/gateway/src/app/quota_routes.rs). The
  // script file carries one answer per op under `quota.ops` (wrapped as
  // { ok: true, value }) and per-op refusals under `quota.fail` (also a
  // value; the front door maps both a refusal and a dropped connection onto
  // its own failure surface). Every call is appended so the tests can assert
  // the exact op, selector and force flag the front door sent.
  if (route === '/api/__host/quota' && req.method === 'POST') {
    const chunks = [];
    req.on('data', chunk => chunks.push(chunk));
    req.on('end', () => {
      const input = JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}');
      fs.appendFileSync(path.join(stateDir, 'quota-calls.jsonl'), `${JSON.stringify(input)}\n`);
      let script = {};
      try { script = JSON.parse(fs.readFileSync(process.env.FIXTURE_HOST_SCRIPT, 'utf8')); } catch (_) {}
      const quota = script.quota || {};
      if (script.hostDown === true || quota.hostDown === true) { req.socket.destroy(); return; }
      const send = value => {
        const text = JSON.stringify(value);
        res.writeHead(200, { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(text) });
        res.end(text);
      };
      if (quota.fail && Object.prototype.hasOwnProperty.call(quota.fail, input.op)) {
        return send({ ok: false, error: quota.fail[input.op] });
      }
      if (quota.ops && Object.prototype.hasOwnProperty.call(quota.ops, input.op)) {
        return send({ ok: true, value: quota.ops[input.op] });
      }
      send({ ok: false, error: { code: 'unknown_op', message: `no script for ${input.op}` } });
    });
    return;
  }
  // Host port for the read-only host routes retired from
  // src/routes/host-read.js (native/gateway/src/app/host_read.rs). The script
  // file carries one answer per op under `hostRead.answers`, so the Rust side
  // can be driven through every response shape, including the failure answer
  // `{ ok: false, status, code, safeMessage, detail }`. Every call is appended
  // so the tests can assert the exact payload (and `canEdit`) the front door
  // sent.
  if (route === '/api/__host/host-read' && req.method === 'POST') {
    const chunks = [];
    req.on('data', chunk => chunks.push(chunk));
    req.on('end', () => {
      const input = JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}');
      fs.appendFileSync(path.join(stateDir, 'host-read-calls.jsonl'), `${JSON.stringify(input)}\n`);
      let script = {};
      try { script = JSON.parse(fs.readFileSync(process.env.FIXTURE_HOST_SCRIPT, 'utf8')); } catch (_) {}
      if (script.hostDown === true) { req.socket.destroy(); return; }
      const hostRead = script.hostRead || {};
      const answers = hostRead.answers || {};
      const send = value => {
        const text = JSON.stringify(value);
        res.writeHead(200, { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(text) });
        res.end(text);
      };
      if (Object.prototype.hasOwnProperty.call(answers, input.op)) {
        return send(answers[input.op]);
      }
      send({ ok: false });
    });
    return;
  }
  // Host port for the terminal turn-ledger diagnostics
  // (src/routes/host-read-host.js, native/gateway/src/app/turn_ledger.rs).
  // The script carries the launch table, the raw ledger records and the two
  // trust answers; every call is appended so the tests can assert the exact
  // op and session the front door sent, and that a refusal never reached the
  // trust op.
  if (route === '/api/__host/turn-ledger' && req.method === 'POST') {
    const chunks = [];
    req.on('data', chunk => chunks.push(chunk));
    req.on('end', () => {
      const input = JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}');
      fs.appendFileSync(path.join(stateDir, 'turn-ledger-calls.jsonl'), `${JSON.stringify(input)}\n`);
      let script = {};
      try { script = JSON.parse(fs.readFileSync(process.env.FIXTURE_HOST_SCRIPT, 'utf8')); } catch (_) {}
      if (script.hostDown === true) { req.socket.destroy(); return; }
      const tl = script.turnLedger || {};
      const launches = tl.launches || {};
      const records = tl.records || {};
      const send = value => {
        const text = JSON.stringify(value);
        res.writeHead(200, { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(text) });
        res.end(text);
      };
      if (input.op === 'ledger') {
        return send({
          ok: true,
          launch: launches[input.sessionId] || null,
          record: Object.prototype.hasOwnProperty.call(records, input.sessionId) ? records[input.sessionId] : null,
        });
      }
      if (input.op === 'launch') {
        return send({ ok: true, launch: launches[input.sessionId] || null });
      }
      if (input.op === 'trust') {
        const answer = input.write === true ? (tl.grant || { ok: false }) : (tl.trust || { ok: false });
        return send(answer);
      }
      send({ ok: false });
    });
    return;
  }
  // Host port for the system routes retired from src/routes/system.js
  // (src/routes/host-read-host.js, native/gateway/src/app/system.rs). The script
  // carries the process facts under `system.serverInfo`, the ls-remote answer
  // under `system.lsRemote` and the raw trace ring (oldest first) under
  // `system.traceEntries`. The trace branch repeats the host route's own
  // defensive cap and the proxy-trace snapshot semantics (slice(-n), reverse,
  // startedAt stripped) so the front door sees exactly what the real host
  // would have sent.
  if (route === '/api/__host/system' && req.method === 'POST') {
    const chunks = [];
    req.on('data', chunk => chunks.push(chunk));
    req.on('end', () => {
      const input = JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}');
      fs.appendFileSync(path.join(stateDir, 'system-calls.jsonl'), `${JSON.stringify(input)}\n`);
      let script = {};
      try { script = JSON.parse(fs.readFileSync(process.env.FIXTURE_HOST_SCRIPT, 'utf8')); } catch (_) {}
      if (script.hostDown === true) { req.socket.destroy(); return; }
      const sys = script.system || {};
      const send = value => {
        const text = JSON.stringify(value);
        res.writeHead(200, { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(text) });
        res.end(text);
      };
      if (input.op === 'server-info') {
        return send(sys.serverInfo || {});
      }
      if (input.op === 'ls-remote') {
        return send(sys.lsRemote || { ok: false });
      }
      if (input.op === 'trace') {
        const limit = Number.isSafeInteger(input.limit) && input.limit > 0 ? Math.min(input.limit, 200) : 100;
        const ring = Array.isArray(sys.traceEntries) ? sys.traceEntries : [];
        return send({ entries: ring.slice(-limit).reverse().map(({ startedAt, ...rest }) => rest) });
      }
      const text = JSON.stringify({ error: 'unknown host operation' });
      res.writeHead(400, { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(text) });
      res.end(text);
    });
    return;
  }
  // Host port for the scan history route retired from src/routes/scan.js
  // (src/routes/host-read-host.js, native/gateway/src/app/scan.rs). The
  // script carries `scan.seq`, `scan.passes` and `scan.maxPasses`; the
  // Math.min cap and the slice — including its negative-argument semantics —
  // stay in JS verbatim, exactly like the real host route.
  if (route === '/api/__host/scan-history' && req.method === 'POST') {
    const chunks = [];
    req.on('data', chunk => chunks.push(chunk));
    req.on('end', () => {
      const input = JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}');
      fs.appendFileSync(path.join(stateDir, 'scan-calls.jsonl'), `${JSON.stringify(input)}\n`);
      let script = {};
      try { script = JSON.parse(fs.readFileSync(process.env.FIXTURE_HOST_SCRIPT, 'utf8')); } catch (_) {}
      if (script.hostDown === true) { req.socket.destroy(); return; }
      const scan = script.scan || {};
      const passes = Array.isArray(scan.passes) ? scan.passes : [];
      const maxPasses = Number.isInteger(scan.maxPasses) && scan.maxPasses > 0 ? scan.maxPasses : 100;
      const requested = typeof input.limit === 'number' && Number.isFinite(input.limit) ? input.limit : 20;
      const limit = Math.min(requested, maxPasses);
      const text = JSON.stringify({ seq: scan.seq || 0, kept: passes.length, passes: passes.slice(0, limit) });
      res.writeHead(200, { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(text) });
      res.end(text);
    });
    return;
  }
  // Host port for the voice-gateway routes retired from
  // src/routes/voice-gateway.js (src/routes/voice-gateway-host.js,
  // native/gateway/src/app/voice_gateway.rs). `voiceGateway.answers` maps
  // `<op>` (or `<op>:<id>`) to the value the real host would have answered, so
  // a test can script every success, failure and thrown shape; the defaults
  // below are one healthy hop. `voiceGateway.launch`, `gateways`, `gateway`,
  // `created`, `id` and `directoryId` fill the unscripted answers.
  if (route === '/api/__host/voice-gateway' && req.method === 'POST') {
    const chunks = [];
    req.on('data', chunk => chunks.push(chunk));
    req.on('end', () => {
      const input = JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}');
      fs.appendFileSync(path.join(stateDir, 'voice-gateway-calls.jsonl'), `${JSON.stringify(input)}\n`);
      let script = {};
      try { script = JSON.parse(fs.readFileSync(process.env.FIXTURE_HOST_SCRIPT, 'utf8')); } catch (_) {}
      const vg = script.voiceGateway || {};
      if (script.hostDown === true || vg.hostDown === true) { req.socket.destroy(); return; }
      const send = value => {
        const text = JSON.stringify(value);
        res.writeHead(200, { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(text) });
        res.end(text);
      };
      const launch = vg.launch === undefined ? null : vg.launch;
      const answers = vg.answers || {};
      const key = `${input.op}:${input.id || ''}`;
      if (Object.prototype.hasOwnProperty.call(answers, key)) return send(answers[key]);
      if (Object.prototype.hasOwnProperty.call(answers, input.op)) return send(answers[input.op]);
      if (input.op === 'list') return send({ gateways: vg.gateways || [], launch });
      if (input.op === 'inspect') return send({ ok: true, gateway: vg.gateway || null, launch });
      if (input.op === 'ensure') {
        return send({ ok: true, created: vg.created !== false, gateway: vg.gateway || null, launch });
      }
      if (input.op === 'remove') {
        return send({
          ok: true,
          id: vg.id === undefined ? input.id : vg.id,
          directoryId: vg.directoryId === undefined ? input.id : vg.directoryId,
        });
      }
      send({ ok: false, code: 'unknown_op' });
    });
    return;
  }
  // Host port for the global voice runtime routes retired from
  // src/routes/voice-gateway-global.js and src/routes/qwen-audio-runtime.js
  // (src/routes/voice-runtime-host.js, native/gateway/src/app/voice_runtime.rs).
  // `voiceRuntime.answers` maps `<op>` (or `<op>:<id|launchId>`) to the value
  // the real host would have answered, so a test can script every success,
  // failure and thrown shape. The fields below fill the unscripted answers;
  // every call is appended so the tests can assert the exact host payload and
  // the launch call sequence.
  if (route === '/api/__host/voice-runtime' && req.method === 'POST') {
    const chunks = [];
    req.on('data', chunk => chunks.push(chunk));
    req.on('end', () => {
      const input = JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}');
      fs.appendFileSync(path.join(stateDir, 'voice-runtime-calls.jsonl'), `${JSON.stringify(input)}\n`);
      let script = {};
      try { script = JSON.parse(fs.readFileSync(process.env.FIXTURE_HOST_SCRIPT, 'utf8')); } catch (_) {}
      const vr = script.voiceRuntime || {};
      if (script.hostDown === true || vr.hostDown === true) { req.socket.destroy(); return; }
      const send = value => {
        const text = JSON.stringify(value);
        res.writeHead(200, { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(text) });
        res.end(text);
      };
      const answers = vr.answers || {};
      const key = `${input.op}:${input.id || input.launchId || ''}`;
      if (Object.prototype.hasOwnProperty.call(answers, key)) return send(answers[key]);
      if (Object.prototype.hasOwnProperty.call(answers, input.op)) return send(answers[input.op]);
      const status = vr.status === undefined
        ? { scope: 'global', state: 'stopped', desired: false, url: null }
        : vr.status;
      const gateway = vr.gateway === undefined
        ? { configured: true, enabled: true, provider: 'qwen-audio-agent' }
        : vr.gateway;
      const runtime = vr.runtime === undefined ? { installed: true, state: 'ready' } : vr.runtime;
      switch (input.op) {
        case 'globalGet':
          return send({
            gateway,
            legacy: vr.legacy === undefined ? [{ id: 'legacy-1' }] : vr.legacy,
            baseUrl: vr.baseUrl === undefined ? 'http://127.0.0.1:3000' : vr.baseUrl,
          });
        case 'globalPut':
          return send({ ok: true, created: vr.created !== false, gateway });
        case 'globalRemove':
          return send({ ok: true });
        case 'globalRuntime':
        case 'globalRestart':
          return send({ status });
        case 'launchBegin':
          return send(vr.launchBegin || {
            ok: true,
            launch: {
              id: 'launch-1',
              scope: 'global',
              expiresAt: '2026-01-01T00:01:00.000Z',
              display: { label: 'main' },
            },
            targetSessionId: 'sess-target',
            status,
          });
        case 'launchEnd':
          return send({ ok: true });
        case 'launchResolve':
          return send({ ok: true, context: vr.context === undefined ? { targetSessionId: 'sess-target' } : vr.context });
        case 'runtimeGet':
          return send({ runtime });
        case 'runtimeInstall':
          return send({ installed: vr.installed !== false, runtime });
        case 'fleetRuntime':
        case 'fleetRestart':
          return send({ projectsGlobal: vr.projectsGlobal === true, status });
        default:
          return send({ ok: false, code: 'unknown_op' });
      }
    });
    return;
  }
  // Host port for the voice REST routes retired from src/routes/voice.js
  // (src/routes/voice-host.js, native/gateway/src/app/voice_routes.rs).
  // `voice.answers` maps `<op>` (or `<op>:<aux type|target|term>`) to the value
  // the real host would have answered, so a test can script every success,
  // failure and thrown shape; the defaults below are one healthy hop. Every
  // call is appended so the tests can assert the exact host payload.
  if (route === '/api/__host/voice' && req.method === 'POST') {
    const chunks = [];
    req.on('data', chunk => chunks.push(chunk));
    req.on('end', () => {
      const input = JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}');
      fs.appendFileSync(path.join(stateDir, 'voice-calls.jsonl'), `${JSON.stringify(input)}\n`);
      let script = {};
      try { script = JSON.parse(fs.readFileSync(process.env.FIXTURE_HOST_SCRIPT, 'utf8')); } catch (_) {}
      const voice = script.voice || {};
      if (script.hostDown === true || voice.hostDown === true) { req.socket.destroy(); return; }
      const send = value => {
        const text = JSON.stringify(value);
        res.writeHead(200, { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(text) });
        res.end(text);
      };
      const answers = voice.answers || {};
      const key = `${input.op}:${input.type || input.target || input.term || ''}`;
      if (Object.prototype.hasOwnProperty.call(answers, key)) return send(answers[key]);
      if (Object.prototype.hasOwnProperty.call(answers, input.op)) return send(answers[input.op]);
      switch (input.op) {
        case 'examples':
          return send({ ok: true, examples: voice.examples || [] });
        case 'auxEnqueue':
          return send({ ok: true, text: voice.text === undefined ? '' : voice.text });
        case 'feedbackApply':
          return send({ ok: true });
        case 'vocabGet':
          return send({ ok: true, vocab: voice.vocab || [] });
        case 'vocabDelete':
          return send({ ok: true, remaining: voice.remaining === undefined ? 0 : voice.remaining });
        case 'hotwords':
          return send({
            ok: true,
            present: voice.present === true,
            enabled: voice.enabled === true,
            snapshot: voice.present === true
              ? (voice.snapshot === undefined ? {} : voice.snapshot)
              : null,
          });
        case 'hotwordsReject':
          return send({
            ok: true,
            present: voice.present !== false,
            accepted: voice.accepted !== false,
          });
        case 'readinessFacts':
          return send({
            ok: true,
            localAvailable: voice.localAvailable === true,
            download: voice.download === undefined ? null : voice.download,
            cloudKeys: voice.cloudKeys || { whisper: false, openrouter: false },
            streaming: voice.streaming === undefined ? null : voice.streaming,
          });
        case 'settingsFacts':
          return send({
            ok: true,
            env: voice.env || {},
            runtime: voice.runtime || {},
            asrStatus: voice.asrStatus === undefined ? { local: { available: false } } : voice.asrStatus,
            ttsStatus: voice.ttsStatus === undefined ? { provider: 'edge' } : voice.ttsStatus,
            qwenRuntime: voice.qwenRuntime === undefined ? null : voice.qwenRuntime,
          });
        case 'settingsApply':
          return send({ ok: true });
        case 'asrModelCancel':
          return send({
            ok: true,
            cancelled: voice.cancelled === true,
            status: voice.status === undefined ? { state: 'idle' } : voice.status,
          });
        case 'asrModelStart':
          return send({
            ok: true,
            status: voice.status === undefined ? { state: 'downloading' } : voice.status,
          });
        default:
          return send({ ok: false, error: { message: 'unknown host operation' } });
      }
    });
    return;
  }
  // Host port for the provider routes retired from src/routes/providers.js
  // (native/addon/src/providers_host_routes.rs, native/gateway/src/app/providers.rs). The
  // script's `providers.answers` maps `<op>` (or `<op>:<id>`) to the value the
  // real host would have answered; the fixture does not implement any of the
  // rules, only the wire.
  if (route === '/api/__host/providers' && req.method === 'POST') {
    const chunks = [];
    req.on('data', chunk => chunks.push(chunk));
    req.on('end', () => {
      const input = JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}');
      fs.appendFileSync(path.join(stateDir, 'provider-calls.jsonl'), `${JSON.stringify(input)}\n`);
      let script = {};
      try { script = JSON.parse(fs.readFileSync(process.env.FIXTURE_HOST_SCRIPT, 'utf8')); } catch (_) {}
      const providers = script.providers || {};
      if (script.hostDown === true || providers.hostDown === true) { req.socket.destroy(); return; }
      const send = (status, value) => {
        const text = JSON.stringify(value);
        res.writeHead(status, { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(text) });
        res.end(text);
      };
      const answers = providers.answers || {};
      const keys = [
        `${input.op}:${input.appType || ''}:${input.id || ''}`,
        `${input.op}:${input.id || ''}`,
        `${input.op}:${input.cli || ''}`,
        `${input.op}:${input.targetProviderId || ''}`,
        input.op,
      ];
      for (const key of keys) {
        if (Object.prototype.hasOwnProperty.call(answers, key)) return send(200, answers[key]);
      }
      // The two facts the Rust provider-id validator asks for. The fixture
      // implements no rules: `normalizeId` echoes the js `String(id)` form and
      // an unscripted lookup simply finds no provider.
      if (input.op === 'normalizeId') {
        return send(200, { ok: true, id: input.id == null ? null : String(input.id) });
      }
      if (input.op === 'providerSummary') return send(200, { ok: true, summary: null });
      if (input.op === 'defaultsPersist') return send(200, { ok: true, defaults: input.next });
      return send(400, { error: 'unknown host operation' });
    });
    return;
  }
  // Host port for the session/git routes retired from src/routes/session-git.js
  // (src/routes/session-git-host.js, native/gateway/src/app/session_git.rs).
  // The fixture only speaks the wire: the script's `sessionGit` object maps the
  // facts and flow answers ({ sessions, lookups, mergeState, mergeStateFresh,
  // baseBranch, git, facts, texts, tasks, syncGate, flows }) and every payload
  // is appended to session-git-calls.jsonl. `git` entries are keyed by the
  // joined argv (tab or space) so one route can chain several subprocess calls.
  // Host port for the events & triggers cluster retired from
  // src/events/routes.js, the five trigger routes of src/triggers/index.js and
  // the two /api/annotation-live routes of src/annotation-live.js
  // (src/routes/events-host.js, native/gateway/src/app/event_routes.rs).
  // `events.ops` maps an op to the value the real host would have answered;
  // every payload is appended to events-calls.jsonl (round-trip order).
  // The trigger routes also ride the session-admin guard port above.
  if (route === '/api/__host/events' && req.method === 'POST') {
    const chunks = [];
    req.on('data', chunk => chunks.push(chunk));
    req.on('end', () => {
      const input = JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}');
      fs.appendFileSync(path.join(stateDir, 'events-calls.jsonl'), `${JSON.stringify(input)}\n`);
      let script = {};
      try { script = JSON.parse(fs.readFileSync(process.env.FIXTURE_HOST_SCRIPT, 'utf8')); } catch (_) {}
      const events = script.events || {};
      if (script.hostDown === true || events.hostDown === true) { req.socket.destroy(); return; }
      const send = (value) => {
        const text = JSON.stringify(value);
        res.writeHead(200, { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(text) });
        res.end(text);
      };
      const ops = events.ops || {};
      if (Object.prototype.hasOwnProperty.call(ops, input.op)) {
        return send({ ok: true, value: ops[input.op] });
      }
      send({ ok: false, error: { code: 'unknown_op', message: `no script for ${input.op}` } });
    });
    return;
  }
  // Host port for the directory / onboarding / UI-layout cluster retired from
  // src/directory/controller.js and src/directory/ui-layout.js
  // (native/addon/src/directory_host.rs, native/gateway/src/app/directory_routes.rs).
  // `directory.ops` maps `<op>:<id>` (then `<op>`) to the value the real host
  // would have answered; the fallbacks below are one empty, harmless world.
  // Every payload is appended to directory-calls.jsonl (side-effect order).
  if (route === '/api/__host/directory' && req.method === 'POST') {
    const chunks = [];
    req.on('data', chunk => chunks.push(chunk));
    req.on('end', () => {
      const input = JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}');
      fs.appendFileSync(path.join(stateDir, 'directory-calls.jsonl'), `${JSON.stringify(input)}\n`);
      let script = {};
      try { script = JSON.parse(fs.readFileSync(process.env.FIXTURE_HOST_SCRIPT, 'utf8')); } catch (_) {}
      const dir = script.directory || {};
      if (script.hostDown === true || dir.hostDown === true) { req.socket.destroy(); return; }
      const send = (value) => {
        const text = JSON.stringify(value);
        res.writeHead(200, { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(text) });
        res.end(text);
      };
      const paths = Array.isArray(input.paths) ? input.paths.map(String) : [];
      const defaults = {
        'browse-facts': () => ({
          base: '/base', prefix: '', baseIsDir: true, parentIsDir: false, parent: '/',
          realBase: '/base', realHome: '/home',
        }),
        'browse-read': () => ({ entries: [], order: [] }),
        'dirs-annotated': () => ({ dirs: [], sessions: [], pushStates: [] }),
        'dir-ids': () => ({ ids: [] }),
        'dir-get': () => ({ dir: null }),
        'resolve-path': () => ({ resolved: String(input.path == null ? '' : input.path) }),
        'real-paths': () => ({ real: paths.slice(), home: '/home' }),
        'path-facts': () => ({ exists: paths.map(() => true), isDirectory: paths.map(() => true) }),
        'find-by-path': () => ({ found: null }),
        mkdirp: () => ({}),
        'new-id': () => ({ id: 'dir-fixed-1' }),
        'register-add': () => ({}),
        'register-rollback': () => ({}),
        'register-commit': () => ({ dir: null }),
        'ensure-ready': () => ({ ok: true }),
        'dir-set-name': () => ({}),
        'realpath-equal': () => ({ equal: true }),
        'dir-set-path': () => ({}),
        'dir-set-role': () => ({}),
        'dir-save': () => ({}),
        'dir-remove': () => ({}),
        'sessions-by-dir': () => ({ sessions: [] }),
        'destroy-cascade': () => ({ result: { ok: true } }),
        'tx-commit': () => ({}),
        'git-push': () => ({
          result: {
            pushed: true,
            before: { available: true, hasRemote: true, ahead: 1, behind: 0, branch: 'main', remote: 'origin', remoteBranch: 'main' },
            after: { available: true, hasRemote: true, ahead: 0, behind: 0, branch: 'main', remote: 'origin', remoteBranch: 'main' },
          },
        }),
        'events-append': () => ({}),
        'status-porcelain': () => ({ out: '' }),
        'commit-facts': () => ({
          pushState: { available: true, hasRemote: true, ahead: 1, behind: 0, dirty: 2, branch: 'main', remote: 'origin', remoteBranch: 'main' },
        }),
        'commit-default-message': () => ({ message: 'chore: quick commit' }),
        'commit-validate': () => ({ ok: true }),
        'commit-run': () => ({
          pushState: { available: true, hasRemote: true, ahead: 2, behind: 0, dirty: 0, branch: 'main', remote: 'origin', remoteBranch: 'main' },
        }),
        'dirs-reorder': () => ({ ids: ['dir-b', 'dir-a'] }),
        'sample-ensure': () => ({ name: 'MultiCC 入门示例', path: '/base/getting-started', createdFiles: ['README.md'] }),
        'sample-mark': () => ({ dir: null }),
        'dir-reason': () => ({ detail: '目录初始化失败', fix: null }),
        'layout-load': () => ({ present: false, corrupt: false, data: null }),
        'layout-save': () => ({}),
        'layout-known': () => ({ dirIds: [], sessionIds: {} }),
      };
      const ops = dir.ops || {};
      const own = (table, key) => Object.prototype.hasOwnProperty.call(table, key);
      const scoped = `${input.op}:${input.id == null ? '' : String(input.id)}`;
      let answer;
      if (own(ops, scoped)) answer = ops[scoped];
      else if (own(ops, input.op)) answer = ops[input.op];
      else answer = own(defaults, input.op) ? defaults[input.op]() : { ok: true };
      send({ ok: true, value: answer });
    });
    return;
  }
  // Host port for the docs / memory / memo / directory-events cluster retired
  // from src/docs-registry.js, src/routes/memory-browser.js, src/memo/router.js
  // and src/notes-store.js (src/routes/docs-memory-host.js,
  // native/gateway/src/app/docs_memory_routes.rs). `docsMemory.ops` maps an op
  // to the value the real host would have answered; the fallbacks below are one
  // empty world (empty registry, a nonexistent memory file, no directories).
  // Every payload is appended to docs-memory-calls.jsonl (side-effect order).
  if (route === '/api/__host/docs-memory' && req.method === 'POST') {
    const chunks = [];
    req.on('data', chunk => chunks.push(chunk));
    req.on('end', () => {
      const input = JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}');
      fs.appendFileSync(path.join(stateDir, 'docs-memory-calls.jsonl'), `${JSON.stringify(input)}\n`);
      let script = {};
      try { script = JSON.parse(fs.readFileSync(process.env.FIXTURE_HOST_SCRIPT, 'utf8')); } catch (_) {}
      const dm = script.docsMemory || {};
      if (script.hostDown === true || dm.hostDown === true) { req.socket.destroy(); return; }
      const send = (value) => {
        const text = JSON.stringify(value);
        res.writeHead(200, { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(text) });
        res.end(text);
      };
      const items = Array.isArray(input.items) ? input.items : [];
      const rel = typeof input.rel === 'string' ? input.rel : '';
      const defaults = {
        'docs-list': () => ({ entries: [], order: [], retained: [] }),
        'docs-facts': () => ({
          sessionDir: items.map(() => null),
          exists: items.map(() => null),
          taskTitle: items.map(() => null),
        }),
        'docs-get': () => ({ found: false, entry: null }),
        'docs-replace': () => ({ found: false }),
        'docs-delete': () => ({ found: false, removed: null }),
        'docs-register': () => ({ error: 'entry not found' }),
        'docs-start': () => ({ error: 'entry not found', status: 404 }),
        'docs-stop': () => ({ error: 'entry not found', status: 404 }),
        'docs-log': () => ({ found: false, text: '' }),
        'docs-probe-kick': () => ({}),
        'docs-task-id': () => ({ taskId: null }),
        'docs-dir': () => ({ dir: null }),
        'docs-clean-url': () => ({ href: null }),
        'memory-graph': () => ({ data: { nodes: [], edges: [], projects: [], truncated: false }, durationMs: 0 }),
        'memory-tree': () => ({ data: { files: [], meta: {} }, durationMs: 0 }),
        'memory-resolve': () => ({
          root: '/store',
          resolved: `/store/${rel}`,
          rootReal: '/store',
          ancestorReal: '/store',
          exists: false,
          parentExists: true,
          name: rel.split('/').filter(Boolean).pop() || '',
        }),
        'memory-read': () => ({ valid: false }),
        'memory-write': () => ({ valid: false }),
        'memory-delete': () => ({ valid: false }),
        'memo-read': () => ({ data: null }),
        'memo-write': () => ({ data: null }),
        'memo-send': () => ({ data: null }),
        'notes-events': () => ({ found: false, events: [] }),
      };
      const ops = dm.ops || {};
      if (Object.prototype.hasOwnProperty.call(ops, input.op)) {
        return send({ ok: true, value: ops[input.op] });
      }
      if (Object.prototype.hasOwnProperty.call(defaults, input.op)) {
        return send({ ok: true, value: defaults[input.op]() });
      }
      send({ ok: false, error: { code: 'unknown_op', message: `no script for ${input.op}` } });
    });
    return;
  }
  // Host port for the sharing / machines cluster retired from
  // src/machines.js, src/routes/share.js and src/routes/workspaces.js
  // (src/routes/share-machines-host.js,
  // native/gateway/src/app/share_machine_routes.rs).
  // `shareMachines.ops` maps an op string (the kernel's `Route::op()`) to the
  // `{ status, body }` — plus optional `headers` (a list of `[name, value]`
  // pairs), `contentType`, `bare` or `threw` — that the retired Express
  // handler produced; the fallback is an empty 200. Every payload is appended
  // to share-machines-calls.jsonl (side-effect order). `shareMachines.fail`
  // answers HTTP 500 (the front door's host-failure surface) and
  // `shareMachines.hostDown` / `hostDown` drops the socket (the 503).
  if (route === '/api/__host/share-machines' && req.method === 'POST') {
    const chunks = [];
    req.on('data', chunk => chunks.push(chunk));
    req.on('end', () => {
      const input = JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}');
      fs.appendFileSync(path.join(stateDir, 'share-machines-calls.jsonl'), `${JSON.stringify(input)}\n`);
      let script = {};
      try { script = JSON.parse(fs.readFileSync(process.env.FIXTURE_HOST_SCRIPT, 'utf8')); } catch (_) {}
      const sm = script.shareMachines || {};
      if (script.hostDown === true || sm.hostDown === true) { req.socket.destroy(); return; }
      if (Array.isArray(sm.fail) && sm.fail.includes(input.op)) {
        res.writeHead(500, { 'Content-Type': 'application/json' });
        res.end('{"error":"internal_error"}');
        return;
      }
      const ops = sm.ops || {};
      const own = (table, key) => Object.prototype.hasOwnProperty.call(table, key);
      const value = own(ops, input.op) ? ops[input.op] : { status: 200, body: {} };
      const text = JSON.stringify({ ok: true, value });
      res.writeHead(200, { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(text) });
      res.end(text);
    });
    return;
  }
  // Host port for the host-and-system-operations cluster retired from
  // src/routes/{server-restart-route,update-route,developer-tools,macos-privacy,
  // ops-terminal,host-write,host-power,skill-sync,doctor,env-doctor}.js
  // (native/addon/src/host_ops_host.rs, native/gateway/src/app/host_ops_routes.rs).
  // `hostOps.ops` maps an op string (the kernel's `Route::op()`) to the
  // `{ status, body }` — plus optional `headers` (a list of `[name, value]`
  // pairs), `contentType`, `bare`, `threw`, `code` or `message` — that the
  // retired Express handler produced. Unscripted ops answer a 200 echoing the
  // op, which is enough to prove the relay but not to assert a real DTO.
  // Every payload is appended to host-ops-calls.jsonl (side-effect order).
  // `hostOps.fail` lists ops whose handler threw out of its own try (the front
  // door renders 500 `host operation failed`); `hostDown` drops the socket
  // (the 503 `rust_backend_unavailable`).
  if (route === '/api/__host/host-ops' && req.method === 'POST') {
    const chunks = [];
    req.on('data', chunk => chunks.push(chunk));
    req.on('end', () => {
      const input = JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}');
      fs.appendFileSync(path.join(stateDir, 'host-ops-calls.jsonl'), `${JSON.stringify(input)}\n`);
      let script = {};
      try { script = JSON.parse(fs.readFileSync(process.env.FIXTURE_HOST_SCRIPT, 'utf8')); } catch (_) {}
      const ho = script.hostOps || {};
      if (script.hostDown === true || ho.hostDown === true) { req.socket.destroy(); return; }
      if (Array.isArray(ho.fail) && ho.fail.includes(input.op)) {
        res.writeHead(500, { 'Content-Type': 'application/json' });
        res.end('{"error":"internal_error"}');
        return;
      }
      const ops = ho.ops || {};
      const own = (table, key) => Object.prototype.hasOwnProperty.call(table, key);
      const value = own(ops, input.op)
        ? ops[input.op]
        : { status: 200, body: { ok: true, op: input.op } };
      const text = JSON.stringify({ ok: true, value });
      res.writeHead(200, { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(text) });
      res.end(text);
    });
    return;
  }
  // Host port for the release-asset / iOS OTA / chat-history cluster
  // (src/routes/release-history-host.js,
  // native/gateway/src/app/release_history_routes.rs). `releaseHistory.ops`
  // maps `<op>:<token|id>` (then `<op>`) to the `{ status, body | contentType +
  // body | bare, headers }` (or `{ threw, ... }`) the retired handler produced;
  // the fallback is `{ status: 200, body: { ok: true, op } }` (`apk-download`:
  // `{ fellThrough: true }`). `delayMs` holds
  // every answer back so a test can observe interleaving; `rawAnswer` replaces
  // the whole reply text (a malformed host); `hostDown` drops the socket. Every
  // payload is appended to release-history-calls.jsonl, and each request logs a
  // `start` and an `end` line to release-history-events.jsonl.
  if (route === '/api/__host/release-history' && req.method === 'POST') {
    const chunks = [];
    req.on('data', chunk => chunks.push(chunk));
    req.on('end', () => {
      const input = JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}');
      fs.appendFileSync(path.join(stateDir, 'release-history-calls.jsonl'), `${JSON.stringify(input)}\n`);
      const events = path.join(stateDir, 'release-history-events.jsonl');
      fs.appendFileSync(events, `${JSON.stringify({ phase: 'start', op: input.op, at: Date.now() })}\n`);
      let script = {};
      try { script = JSON.parse(fs.readFileSync(process.env.FIXTURE_HOST_SCRIPT, 'utf8')); } catch (_) {}
      const rh = script.releaseHistory || {};
      if (script.hostDown === true || rh.hostDown === true) { req.socket.destroy(); return; }
      const answer = () => {
        const ops = rh.ops || {};
        const own = (table, key) => Object.prototype.hasOwnProperty.call(table, key);
        const scoped = `${input.op}:${input.token != null ? input.token : (input.id != null ? input.id : '')}`;
        let text;
        if (typeof rh.rawAnswer === 'string') {
          text = rh.rawAnswer;
        } else {
          const value = own(ops, scoped) ? ops[scoped]
            : own(ops, input.op) ? ops[input.op]
              // `/multicc.apk` is claimed by the front door since 2026-11-19 and asks
              // this op first; an unscripted host answers the common local case,
              // `next()`, which the front door continues down the retired chain.
              : input.op === 'apk-download' ? { fellThrough: true }
                : { status: 200, body: { ok: true, op: input.op } };
          text = JSON.stringify({ ok: true, value });
        }
        fs.appendFileSync(events, `${JSON.stringify({ phase: 'end', op: input.op, at: Date.now() })}\n`);
        res.writeHead(200, { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(text) });
        res.end(text);
      };
      if (Number(rh.delayMs) > 0) setTimeout(answer, Number(rh.delayMs)); else answer();
    });
    return;
  }
  // Host port for the orchestration and unattended cluster retired from
  // src/routes/{aux-goal,aux-runs,orchestration}.js and src/unattended/routes.js
  // (src/routes/orchestration-host.js, native/gateway/src/app/
  // orchestration_routes.rs). `orchestration.ops` maps an op string (the
  // kernel's `Route::op()`) to the `{ status, body }` (optionally `headers`,
  // `threw`, `code`, `message`) the retired Express handler produced; unscripted
  // ops answer a 200 echoing the op. `orchestration.delayMs` holds every answer
  // (the Aux long-poll budget), `fail` lists ops that answer HTTP 500, and
  // `hostDown` drops the socket (the 503). Every payload is appended to
  // orchestration-calls.jsonl (side-effect order).
  if (route === '/api/__host/orchestration' && req.method === 'POST') {
    const chunks = [];
    req.on('data', chunk => chunks.push(chunk));
    req.on('end', () => {
      const input = JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}');
      fs.appendFileSync(path.join(stateDir, 'orchestration-calls.jsonl'), `${JSON.stringify(input)}\n`);
      let script = {};
      try { script = JSON.parse(fs.readFileSync(process.env.FIXTURE_HOST_SCRIPT, 'utf8')); } catch (_) {}
      const oc = script.orchestration || {};
      if (script.hostDown === true || oc.hostDown === true) { req.socket.destroy(); return; }
      const answer = () => {
        if (Array.isArray(oc.fail) && oc.fail.includes(input.op)) {
          res.writeHead(500, { 'Content-Type': 'application/json' });
          res.end('{"error":"internal_error"}');
          return;
        }
        const ops = oc.ops || {};
        const own = (table, key) => Object.prototype.hasOwnProperty.call(table, key);
        const value = own(ops, input.op)
          ? ops[input.op]
          : { status: 200, body: { ok: true, op: input.op } };
        const text = JSON.stringify({ ok: true, value });
        res.writeHead(200, { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(text) });
        res.end(text);
      };
      if (Number(oc.delayMs) > 0) setTimeout(answer, Number(oc.delayMs)); else answer();
    });
    return;
  }
  // Host port for the session-admin cluster retired from
  // src/routes/session-admin.js (src/routes/session-admin-host.js,
  // native/gateway/src/app/session_admin.rs). `sessionAdmin.ops` maps
  // `<op>:<id>` (then `<op>`) to the value the real host would have answered, so
  // a test can script every fact batch, guard denial and mutation; the
  // fallbacks below are one empty world. Every payload is appended to
  // session-admin-calls.jsonl (side-effect order).
  if (route === '/api/__host/session-admin' && req.method === 'POST') {
    const chunks = [];
    req.on('data', chunk => chunks.push(chunk));
    req.on('end', () => {
      const input = JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}');
      fs.appendFileSync(path.join(stateDir, 'session-admin-calls.jsonl'), `${JSON.stringify(input)}\n`);
      let script = {};
      try { script = JSON.parse(fs.readFileSync(process.env.FIXTURE_HOST_SCRIPT, 'utf8')); } catch (_) {}
      const sa = script.sessionAdmin || {};
      if (script.hostDown === true || sa.hostDown === true) { req.socket.destroy(); return; }
      const items = Array.isArray(input.items) ? input.items : [];
      const defaults = {
        records: () => sa.records || [],
        'list-dto': () => items.map(() => ({
          runtime: {}, providerSelection: null, cliStates: [], pendingCliHandoff: null,
        })),
        'dir-dto': () => items.map(() => ({
          runtime: {}, providerSelection: null, cliStates: [], pendingCliHandoff: null,
          invalid: null,
        })),
        'v1-dto': () => items.map(() => ({ runtime: {} })),
        'workspace-dto': () => items.map(() => ({ runtime: {}, facts: {}, invalid: null })),
        'detail-dto': () => ({
          runtime: {}, providerSelection: null, providerBaseUrl: null,
          cliStates: [], cliAvailability: [], pendingCliHandoff: null,
        }),
        directory: () => null,
        record: () => null,
        'guard-record': () => ({ record: null, internal: false, taskStateWritable: true }),
        'task-state': () => ({ classifyState: null, goal: null, phase: null, goalState: null }),
        'aux-entry': () => ({ available: true, present: false }),
        history: () => ({ failed: false, history: [] }),
        'chat-flag': () => ({ exists: false, streaming: false }),
        reply: () => '',
      };
      const ops = sa.ops || {};
      const own = (table, key) => Object.prototype.hasOwnProperty.call(table, key);
      const scoped = `${input.op}:${input.id == null ? '' : String(input.id)}`;
      let answer;
      if (own(ops, scoped)) answer = ops[scoped];
      else if (own(ops, input.op)) answer = ops[input.op];
      else answer = own(defaults, input.op) ? defaults[input.op]() : { ok: true };
      const text = JSON.stringify(answer);
      res.writeHead(200, { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(text) });
      res.end(text);
    });
    return;
  }
  // Host port for the account / credential cluster retired from
  // src/routes/{claude-accounts,codex-accounts,zcode-auth,cli-key-accounts,
  // kimi-auth,claude-oauth,codex-oauth,commandcode-auth}.js
  // (src/routes/account-routes-host.js, native/gateway/src/app/account_routes.rs).
  // `accountRoutes.ops` maps `<op>:<id>:<cli>` (then `<op>:<id>`, then `<op>`) to
  // the `{ status, body }` (or `{ threw, … }`) the retired handler produced; the
  // fallback is an empty 200. Every payload is appended to
  // account-routes-calls.jsonl (side-effect order). `accountRoutes.fail` answers
  // HTTP 500 (the front door's host-failure surface).
  if (route === '/api/__host/account-routes' && req.method === 'POST') {
    const chunks = [];
    req.on('data', chunk => chunks.push(chunk));
    req.on('end', () => {
      const input = JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}');
      fs.appendFileSync(path.join(stateDir, 'account-routes-calls.jsonl'), `${JSON.stringify(input)}\n`);
      let script = {};
      try { script = JSON.parse(fs.readFileSync(process.env.FIXTURE_HOST_SCRIPT, 'utf8')); } catch (_) {}
      const ar = script.accountRoutes || {};
      if (script.hostDown === true || ar.hostDown === true) { req.socket.destroy(); return; }
      if (Array.isArray(ar.fail) && ar.fail.includes(input.op)) {
        res.writeHead(500, { 'Content-Type': 'application/json' });
        res.end('{"error":"internal_error"}');
        return;
      }
      const ops = ar.ops || {};
      const own = (table, key) => Object.prototype.hasOwnProperty.call(table, key);
      const keys = [
        `${input.op}:${input.id == null ? '' : String(input.id)}:${input.cli == null ? '' : String(input.cli)}`,
        `${input.op}:${input.id == null ? '' : String(input.id)}`,
        input.op,
      ];
      let value = { status: 200, body: {} };
      for (const key of keys) {
        if (own(ops, key)) { value = ops[key]; break; }
      }
      const text = JSON.stringify({ ok: true, value });
      res.writeHead(200, { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(text) });
      res.end(text);
    });
    return;
  }
  // Host port for the session-management cluster retired from
  // src/routes/session-{memory,bundle,lifecycle,create,meta,profile}.js
  // (src/routes/session-routes-host.js, native/gateway/src/app/session_routes.rs).
  // `sessionRoutes.ops` maps `<op>:<id>` (then `<op>`) to the `{ status, body }`
  // (or `{ threw, … }`) the retired handler produced; the fallback is an empty
  // 200. Every payload is appended to session-routes-calls.jsonl (side-effect
  // order).
  if (route === '/api/__host/session-routes' && req.method === 'POST') {
    const chunks = [];
    req.on('data', chunk => chunks.push(chunk));
    req.on('end', () => {
      const input = JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}');
      fs.appendFileSync(path.join(stateDir, 'session-routes-calls.jsonl'), `${JSON.stringify(input)}\n`);
      let script = {};
      try { script = JSON.parse(fs.readFileSync(process.env.FIXTURE_HOST_SCRIPT, 'utf8')); } catch (_) {}
      const sr = script.sessionRoutes || {};
      if (script.hostDown === true || sr.hostDown === true) { req.socket.destroy(); return; }
      const ops = sr.ops || {};
      const own = (table, key) => Object.prototype.hasOwnProperty.call(table, key);
      const scoped = `${input.op}:${input.id == null ? '' : String(input.id)}`;
      let value;
      if (own(ops, scoped)) value = ops[scoped];
      else if (own(ops, input.op)) value = ops[input.op];
      else value = { status: 200, body: {} };
      const text = JSON.stringify({ ok: true, value });
      res.writeHead(200, { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(text) });
      res.end(text);
    });
    return;
  }
  if (route === '/api/__host/session-git' && req.method === 'POST') {
    const chunks = [];
    req.on('data', chunk => chunks.push(chunk));
    req.on('end', () => {
      const input = JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}');
      fs.appendFileSync(path.join(stateDir, 'session-git-calls.jsonl'), `${JSON.stringify(input)}\n`);
      let script = {};
      try { script = JSON.parse(fs.readFileSync(process.env.FIXTURE_HOST_SCRIPT, 'utf8')); } catch (_) {}
      const sg = script.sessionGit || {};
      if (script.hostDown === true || sg.hostDown === true) { req.socket.destroy(); return; }
      const send = (status, value) => {
        const deliver = () => {
          if (res.writableEnded || res.destroyed) return;
          const text = JSON.stringify(value);
          res.writeHead(status, { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(text) });
          res.end(text);
        };
        const delayMs = sg.delays && Number(sg.delays[input.op]);
        if (Number.isFinite(delayMs) && delayMs > 0) {
          setTimeout(deliver, delayMs).unref();
          return;
        }
        deliver();
      };
      const own = (table, key) => Object.prototype.hasOwnProperty.call(table, key);
      switch (input.op) {
        case 'session': {
          const answers = sg.sessions || {};
          return send(200, own(answers, input.sessionId)
            ? answers[input.sessionId] : { error: 'session not found' });
        }
        case 'lookup': {
          const answers = sg.lookups || {};
          const key = `${input.sessionId || ''}|${input.dirId || ''}`;
          return send(200, own(answers, key) ? answers[key]
            : { session: null, dir: null, sessionWorktreeExists: false, dirPathExists: false });
        }
        case 'merge-state': {
          const key = input.taskId != null ? `task:${input.taskId}` : `session:${input.sessionId}`;
          const table = (input.refresh === true ? sg.mergeStateFresh : sg.mergeState)
            || sg.mergeState || {};
          return send(200, table[key] || { error: input.taskId != null ? 'task_not_found' : 'session not found' });
        }
        case 'base-branch':
          return send(200, sg.baseBranch || { ok: true, baseBranch: 'main' });
        case 'git': {
          const table = sg.git || {};
          const args = Array.isArray(input.args) ? input.args : [];
          for (const key of [args.join('\t'), args.join(' ')]) {
            if (own(table, key)) return send(200, table[key]);
          }
          if (args.length && own(table, args[0])) return send(200, table[args[0]]);
          return send(200, { ok: true, stdout: '' });
        }
        case 'read-facts': {
          const table = sg.facts || {};
          const paths = Array.isArray(input.paths) ? input.paths : [];
          return send(200, {
            facts: paths.map(filePath => ({
              path: filePath,
              ...(own(table, filePath) ? table[filePath] : { additions: 0, binary: false }),
            })),
          });
        }
        case 'read-text': {
          const table = sg.texts || {};
          return send(200, own(table, input.path) ? table[input.path]
            : { exists: false, binary: false, text: '' });
        }
        case 'task-worktree': {
          const table = sg.tasks || {};
          if (!own(table, input.taskId)) return send(200, { info: null });
          const info = table[input.taskId];
          return send(200, { info, worktreeExists: info.worktreeExists !== false });
        }
        case 'sync-gate-facts':
          return send(200, sg.syncGate || { active: false, classifyState: null });
        case 'session-merge':
        case 'session-sync':
        case 'session-rebase':
        case 'task-merge':
        case 'task-cleanup': {
          const flows = sg.flows || {};
          const scoped = `${input.op}:${input.taskId || input.sessionId || ''}`;
          if (own(flows, scoped)) return send(200, flows[scoped]);
          return send(200, flows[input.op] || { result: { ok: true } });
        }
        default:
          return send(400, { error: 'unknown host operation' });
      }
    });
    return;
  }
  // Host port for the task-shell routes retired from src/task-shell/routes.js
  // (src/routes/task-shell-host.js, native/gateway/src/app/task_shell.rs).
  // The script's `taskShell.ops` object maps an op (or `op:scopeId`) to the
  // { ok, value } / { ok, error } envelope the Node port would return; every
  // payload is appended to task-shell-calls.jsonl (side-effect order).
  if (route === '/api/__host/task-shell' && req.method === 'POST') {
    const chunks = [];
    req.on('data', chunk => chunks.push(chunk));
    req.on('end', () => {
      const input = JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}');
      fs.appendFileSync(path.join(stateDir, 'task-shell-calls.jsonl'), `${JSON.stringify(input)}\n`);
      let script = {};
      try { script = JSON.parse(fs.readFileSync(process.env.FIXTURE_HOST_SCRIPT, 'utf8')); } catch (_) {}
      const ts = script.taskShell || {};
      if (script.hostDown === true || ts.hostDown === true) { req.socket.destroy(); return; }
      const ops = ts.ops || {};
      const scopeId = input.taskId || input.shellId || input.operationId || input.decisionId
        || input.continuationId || input.receiptId || input.suggestionId || input.relationId
        || input.sessionId || '';
      const answer = Object.prototype.hasOwnProperty.call(ops, `${input.op}:${scopeId}`)
        ? ops[`${input.op}:${scopeId}`]
        : (Object.prototype.hasOwnProperty.call(ops, input.op) ? ops[input.op] : null);
      const text = JSON.stringify(answer || {
        ok: false, error: { code: 'task_shell_failed', message: `unscripted op ${input.op}`, status: 500 },
      });
      res.writeHead(200, { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(text) });
      res.end(text);
    });
    return;
  }
  // Host port for the Air task-board cluster retired from
  // src/workspace/air-routes.js (src/workspace/air-routes-host.js,
  // native/gateway/src/app/air_routes.rs). The script's `air.ops` object maps
  // an op (or `op:scopeId`) to the { ok, value } / { ok, error } envelope the
  // Node port would return; the snapshot and task-detail ops answer with the
  // already serialized { body, etag } pair. Every payload is appended to
  // air-calls.jsonl (side-effect order).
  if (route === '/api/__host/air' && req.method === 'POST') {
    const chunks = [];
    req.on('data', chunk => chunks.push(chunk));
    req.on('end', () => {
      const input = JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}');
      fs.appendFileSync(path.join(stateDir, 'air-calls.jsonl'), `${JSON.stringify(input)}\n`);
      let script = {};
      try { script = JSON.parse(fs.readFileSync(process.env.FIXTURE_HOST_SCRIPT, 'utf8')); } catch (_) {}
      const air = script.air || {};
      if (script.hostDown === true || air.hostDown === true) { req.socket.destroy(); return; }
      const ops = air.ops || {};
      const scopeId = input.taskId || input.dirId || '';
      const answer = Object.prototype.hasOwnProperty.call(ops, `${input.op}:${scopeId}`)
        ? ops[`${input.op}:${scopeId}`]
        : (Object.prototype.hasOwnProperty.call(ops, input.op) ? ops[input.op] : null);
      const text = JSON.stringify(answer || {
        ok: false, error: { code: 'air_failed', message: `unscripted op ${input.op}`, status: 500 },
      });
      res.writeHead(200, { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(text) });
      res.end(text);
    });
    return;
  }
  // Host port for the task-surface cluster retired from
  // src/routes/task-planning.js / task-board.js / task-search.js /
  // task-goal.js / task-graph.js and src/task-shell/attribution-settings.js
  // (src/routes/task-routes-host.js, native/gateway/src/app/task_routes.rs).
  // The script's `taskRoutes.ops` object maps an op (or `op:scopeId`) to the
  // `{ ok, value }` / `{ ok, error }` envelope the Node port returns; the
  // retired handlers' rendered bodies travel inside `value.reply`. Every
  // payload is appended to task-routes-calls.jsonl (side-effect order).
  if (route === '/api/__host/task-routes' && req.method === 'POST') {
    const chunks = [];
    req.on('data', chunk => chunks.push(chunk));
    req.on('end', () => {
      const input = JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}');
      fs.appendFileSync(path.join(stateDir, 'task-routes-calls.jsonl'), `${JSON.stringify(input)}\n`);
      let script = {};
      try { script = JSON.parse(fs.readFileSync(process.env.FIXTURE_HOST_SCRIPT, 'utf8')); } catch (_) {}
      const routes = script.taskRoutes || {};
      if (script.hostDown === true || routes.hostDown === true) { req.socket.destroy(); return; }
      const ops = routes.ops || {};
      const scopeId = input.query || input.taskId || input.dirId || '';
      const answer = Object.prototype.hasOwnProperty.call(ops, `${input.op}:${scopeId}`)
        ? ops[`${input.op}:${scopeId}`]
        : (Object.prototype.hasOwnProperty.call(ops, input.op) ? ops[input.op] : null);
      const text = JSON.stringify(answer || {
        ok: false, error: { code: 'task_routes_failed', message: `unscripted op ${input.op}`, status: 500 },
      });
      res.writeHead(200, { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(text) });
      res.end(text);
    });
    return;
  }
  // Host port for the push cluster retired from src/push/runtime.js,
  // channel-subscriptions.js, fcm-devices.js and bark-devices.js
  // (src/routes/push-host.js, native/gateway/src/app/push_routes.rs). The
  // script's `push.ops` object maps an op to the `{ ok, value }` envelope the
  // Node port returns; the retired handlers' rendered bodies travel inside
  // `value`. Every payload is appended to push-calls.jsonl (side-effect
  // order). No real FCM/Bark/webhook endpoint is ever contacted here.
  if (route === '/api/__host/push' && req.method === 'POST') {
    const chunks = [];
    req.on('data', chunk => chunks.push(chunk));
    req.on('end', () => {
      const input = JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}');
      fs.appendFileSync(path.join(stateDir, 'push-calls.jsonl'), `${JSON.stringify(input)}\n`);
      let script = {};
      try { script = JSON.parse(fs.readFileSync(process.env.FIXTURE_HOST_SCRIPT, 'utf8')); } catch (_) {}
      const push = script.push || {};
      if (script.hostDown === true || push.hostDown === true) { req.socket.destroy(); return; }
      const ops = push.ops || {};
      const answer = Object.prototype.hasOwnProperty.call(ops, input.op) ? ops[input.op] : null;
      const text = JSON.stringify(answer || { ok: false, error: { message: 'unscripted push op' } });
      res.writeHead(200, { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(text) });
      res.end(text);
    });
    return;
  }
  // Host port for the server-core cluster retired from server.js and
  // src/health.js (src/routes/server-core-host.js,
  // native/gateway/src/app/server_core.rs). The script's `serverCore` object
  // supplies the three answers the retired handlers built in-process:
  // `health` ({ uptimeSeconds, ready, checks }), `metrics` (already a
  // name -> number table) and `operations` (operationId -> object). Every call
  // is appended to server-core-calls.jsonl so a test can assert the exact op
  // and operationId the front door sent.
  if (route === '/api/__host/server-core' && req.method === 'POST') {
    const chunks = [];
    req.on('data', chunk => chunks.push(chunk));
    req.on('end', () => {
      const input = JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}');
      fs.appendFileSync(path.join(stateDir, 'server-core-calls.jsonl'), `${JSON.stringify(input)}\n`);
      let script = {};
      try { script = JSON.parse(fs.readFileSync(process.env.FIXTURE_HOST_SCRIPT, 'utf8')); } catch (_) {}
      const core = script.serverCore || {};
      if (script.hostDown === true || core.hostDown === true) { req.socket.destroy(); return; }
      const send = value => {
        const text = JSON.stringify(value);
        res.writeHead(200, { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(text) });
        res.end(text);
      };
      if (input.op === 'health') {
        const health = core.health || { uptimeSeconds: 0, ready: false, checks: null };
        // Pass the shapes through untouched: the front door's stale-child
        // guard is what rejects a non-boolean `ready` (and names the 503), so
        // coercing here would hide the very case a test wants to provoke.
        return send({
          ok: true,
          uptimeSeconds: health.uptimeSeconds === undefined ? 0 : health.uptimeSeconds,
          ready: health.ready,
          checks: health.checks === undefined ? null : health.checks,
        });
      }
      if (input.op === 'metrics') {
        if (core.metricsDown === true) return send({ ok: false });
        return send({ ok: true, metrics: core.metrics || {} });
      }
      if (input.op === 'repoOperation') {
        const operations = core.operations || {};
        const found = Object.prototype.hasOwnProperty.call(operations, input.operationId);
        return send({ ok: true, operation: found ? operations[input.operationId] : null });
      }
      const text = JSON.stringify({ error: 'unknown host operation' });
      res.writeHead(400, { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(text) });
      res.end(text);
    });
    return;
  }
  // The retired speed test measured a loopback proxy hop. The front door now
  // writes the same request to this internal listener; the script's
  // `speedtest` object picks the answer and every call is logged.
  const speedRoute = /^\/(?:claude|codex)-proxy\/[^/]+\/(?:responses|speedtest\/v1\/messages)$/.test(route);
  if (speedRoute && req.method === 'POST') {
    const chunks = [];
    req.on('data', chunk => chunks.push(chunk));
    req.on('end', () => {
      fs.appendFileSync(path.join(stateDir, 'speedtest-calls.jsonl'), `${JSON.stringify({
        method: req.method, url: req.url, headers: req.headers,
        body: Buffer.concat(chunks).toString('utf8'),
      })}\n`);
      let script = {};
      try { script = JSON.parse(fs.readFileSync(process.env.FIXTURE_HOST_SCRIPT, 'utf8')); } catch (_) {}
      const answer = script.speedtest || {};
      const body = typeof answer.body === 'string' ? answer.body : JSON.stringify(answer.body || {});
      const send = () => {
        res.writeHead(answer.status || 200, {
          'Content-Type': answer.contentType || 'application/json',
          'Content-Length': Buffer.byteLength(body),
        });
        res.end(body);
      };
      if (answer.delayMs) setTimeout(send, answer.delayMs);
      else send();
    });
    return;
  }

  // Fake Jev gateway for the routing test (MULTICC_ROUTING_TEST_URL). The
  // script's `jev` object is the whole answer.
  if (route === '/jev' && req.method === 'POST') {
    const chunks = [];
    req.on('data', chunk => chunks.push(chunk));
    req.on('end', () => {
      fs.appendFileSync(path.join(stateDir, 'jev-calls.jsonl'), `${JSON.stringify({
        method: req.method, url: req.url, headers: req.headers,
        body: Buffer.concat(chunks).toString('utf8'),
      })}\n`);
      let script = {};
      try { script = JSON.parse(fs.readFileSync(process.env.FIXTURE_HOST_SCRIPT, 'utf8')); } catch (_) {}
      const answer = script.jev || {};
      const body = typeof answer.body === 'string' ? answer.body : JSON.stringify(answer.body || {});
      res.writeHead(answer.status || 200, {
        'Content-Type': 'application/json',
        'Content-Length': Buffer.byteLength(body),
      });
      res.end(body);
    });
    return;
  }

  if (route === '/echo' && req.method === 'POST') {
    const chunks = [];
    req.on('data', chunk => chunks.push(chunk));
    req.on('end', () => {
      const body = Buffer.concat(chunks);
      res.writeHead(200, {
        'Content-Type': 'application/octet-stream',
        'Content-Length': String(body.length),
      });
      res.end(body);
    });
    return;
  }
  if (route === '/bulk-down') {
    const size = 8 * 1024 * 1024;
    const block = bulkBlock();
    res.writeHead(200, {
      'Content-Type': 'application/octet-stream',
      'Content-Length': String(size),
    });
    let sent = 0;
    const pump = () => {
      while (sent < size) {
        const n = Math.min(block.length, size - sent);
        sent += n;
        const chunk = n === block.length ? block : block.subarray(0, n);
        if (!res.write(chunk)) {
          res.once('drain', pump);
          return;
        }
      }
      res.end();
    };
    pump();
    return;
  }
  if (route === '/sse') {
    res.writeHead(200, { 'Content-Type': 'text/event-stream', 'Cache-Control': 'no-cache' });
    res.write('data: first\n\n');
    setTimeout(() => {
      res.write('data: second\n\n');
      res.end();
    }, 500);
    return;
  }
  if (route === '/close') {
    res.writeHead(200, { 'Content-Type': 'text/plain', 'Content-Length': '2', Connection: 'close' });
    res.end('ok');
    return;
  }
  if (route === '/hangup') {
    // Answer normally, then close the *internal* connection. To the front
    // door this is exactly a keep-alive timeout: the client connection is
    // still open, the upstream one is gone.
    res.writeHead(200, { 'Content-Type': 'text/plain', 'Content-Length': '2' });
    res.end('ok');
    setTimeout(() => req.socket.destroy(), 20);
    return;
  }
  const body = route === '/two' ? 'two' : route === '/one' ? 'one' : 'ok';
  res.writeHead(200, { 'Content-Type': 'text/plain', 'Content-Length': String(Buffer.byteLength(body)) });
  res.end(body);
});

server.on('upgrade', (req, socket) => {
  if (req.url.split('?')[0] !== '/upgrade') {
    socket.destroy();
    return;
  }
  socket.setNoDelay(true);
  socket.write('HTTP/1.1 101 Switching Protocols\r\nUpgrade: test\r\nConnection: Upgrade\r\n\r\n');
  socket.on('data', chunk => socket.write(chunk));
  socket.on('error', () => {});
});

let connectionSeq = 0;

const proxyListener = net.createServer({ pauseOnConnect: true }, socket => {
  if (mode === 'exit-0-on-connect') process.exit(0);
  socket.setNoDelay(true);
  socket.on('error', () => {});
  const id = ++connectionSeq;
  socket.__gatewayConnectionId = id;
  let buffered = Buffer.alloc(0);
  let settled = false;

  const onData = chunk => {
    buffered = buffered.length ? Buffer.concat([buffered, chunk]) : chunk;
    const end = buffered.indexOf('\r\n');
    if (end < 0) {
      if (buffered.length > 4096) socket.destroy();
      return;
    }
    const line = buffered.subarray(0, end).toString('latin1');
    settled = true;
    socket.removeListener('data', onData);
    socket.pause();
    socket.__proxyLine = line;
    fs.appendFileSync(connectionsLog, `${JSON.stringify({ id, line })}\n`);
    const rest = buffered.subarray(end + 2);
    if (rest.length) socket.unshift(rest);
    server.emit('connection', socket);
    socket.resume();
  };

  socket.on('data', onData);
  socket.on('close', () => {
    if (settled) fs.appendFileSync(closedLog, `${id}\n`);
  });
  socket.resume();
});

proxyListener.on('error', err => {
  process.exit(err.code === 'EADDRINUSE' ? 75 : 1);
});

proxyListener.listen(internalPort, '127.0.0.1', () => {
  fs.writeFileSync(path.join(stateDir, 'ready'), String(run));
});

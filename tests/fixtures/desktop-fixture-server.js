'use strict';

// Fixture backend for desktop-shell supervisor tests. A miniature stand-in for
// the real MultiCC server, driven entirely by environment variables so the
// supervisor can be exercised end-to-end (readiness gating, respawns, crash
// classification, graceful drain, tree cleanup) without booting the real thing:
//
//   PORT                    port to bind on 127.0.0.1 (required)
//   READY_DELAY_MS          serve 503 on /readyz until this long after listen
//   EXIT_AFTER_READY_MS     exit with EXIT_CODE once ready and delayed (a crash:
//                           it does not consume the graceful-drain path)
//   EXIT_CODE               exit code for the exits above (default 1)
//   EXIT_ONCE_MARKER        with EXIT_AFTER_READY_MS: only the run that creates
//                           this file exits; later runs keep serving
//   PRINT_ADDRINUSE         print a fake EADDRINUSE stack to stderr, exit 3
//   SPAWN_CHILD_PIDFILE     spawn a sleep grandchild (simulates CLI children)
//                           and write its pid to this path
//
// Started by the real Rust front door (MULTICC_GATEWAY_CHILD), it listens on
// the internal port behind PROXY headers and watches its stdin lifeline, the
// same calls server.js makes.
//
// Behavior parity with the real server (what the supervisor depends on):
//   GET  /readyz            503 until ready, then 200
//   POST /api/desktop-shutdown  reply 202, kill grandchild, exit 0
//   SIGINT/SIGTERM          kill grandchild, exit 0

const http = require('http');
const fs = require('fs');
const { spawn } = require('child_process');

const PORT = Number.parseInt(process.env.PORT || '0', 10);
const READY_DELAY_MS = Number.parseInt(process.env.READY_DELAY_MS || '0', 10);
const EXIT_AFTER_READY_MS = Number.parseInt(process.env.EXIT_AFTER_READY_MS || '0', 10);
const EXIT_CODE = Number.parseInt(process.env.EXIT_CODE || '1', 10);
const PRINT_ADDRINUSE = /^(1|true|yes)$/i.test(process.env.PRINT_ADDRINUSE || '');
const PIDFILE = process.env.SPAWN_CHILD_PIDFILE || '';
const EXIT_ONCE_MARKER = process.env.EXIT_ONCE_MARKER || '';

if (!PORT) { console.error('fixture: PORT required'); process.exit(2); }

let child = null;
let readyAt = 0;
let shuttingDown = false;

function killChild() {
  if (child && child.exitCode === null) child.kill('SIGKILL');
}

function exitSoon(code, delayMs = 0) {
  if (shuttingDown) return;
  shuttingDown = true;
  setTimeout(() => { killChild(); process.exit(code); }, delayMs).unref();
}

if (PIDFILE) {
  child = spawn(process.execPath, ['-e', 'setInterval(() => {}, 60000);'], {
    stdio: 'ignore',
  });
  child.unref();
  fs.writeFileSync(PIDFILE, String(child.pid));
}

if (PRINT_ADDRINUSE) {
  process.stderr.write('Error: listen EADDRINUSE: address already in use 127.0.0.1:' + PORT + '\n', () => process.exit(3));
  return;
}

const server = http.createServer((req, res) => {
  if (req.url === '/api/__host/server-core' && req.method === 'POST') {
    req.resume();
    const ready = !!readyAt && Date.now() - readyAt >= READY_DELAY_MS;
    const body = JSON.stringify({ ok: true, ready, uptimeSeconds: Math.floor(process.uptime()), checks: null });
    res.writeHead(200, { 'content-type': 'application/json', 'content-length': Buffer.byteLength(body) });
    res.end(body);
    return;
  }
  if (req.url === '/api/__host/host-ops' && req.method === 'POST') {
    let raw = '';
    req.on('data', chunk => { raw += chunk; });
    req.on('end', () => {
      let payload;
      try { payload = JSON.parse(raw); } catch (_) { payload = {}; }
      if (payload.op !== 'desktop-shutdown') return res.writeHead(404).end('{}');
      const body = JSON.stringify({ ok: true, value: { status: 202, body: { ok: true, status: 'shutting-down' } } });
      res.writeHead(200, { 'content-type': 'application/json', 'content-length': Buffer.byteLength(body) });
      res.end(body);
      exitSoon(0, 50);
    });
    return;
  }
  if (req.url === '/readyz') {
    if (!readyAt || Date.now() - readyAt < READY_DELAY_MS) {
      res.writeHead(503).end(JSON.stringify({ status: 'not_ready' }));
    } else {
      res.writeHead(200).end(JSON.stringify({ status: 'ready' }));
    }
    return;
  }
  if (req.url === '/api/desktop-shutdown' && req.method === 'POST') {
    res.writeHead(202).end(JSON.stringify({ ok: true, status: 'shutting-down' }));
    exitSoon(0, 50);
    return;
  }
  res.writeHead(404).end('{}');
});

server.on('error', error => {
  process.stderr.write(`fixture: ${error.code}: ${error.message}\n`);
  process.exit(3);
});

function onListening() {
  readyAt = Date.now();
  process.stdout.write(`fixture: listening on ${PORT}\n`);
  // A delayed self-exit models a server that dies on its own (a crash), which is
  // NOT a shutdown request: it must not make the fixture deaf to
  // /api/desktop-shutdown. It used to go through exitSoon() and set the
  // shutting-down flag, so a test that combined the two had its graceful drain
  // silently refused and the supervisor burned the entire drain grace waiting
  // for an exit that had been asked for and ignored. Whoever gets there first
  // still wins; the graceful path just exits 0.
  let exitThisRun = Boolean(EXIT_AFTER_READY_MS);
  if (exitThisRun && EXIT_ONCE_MARKER) {
    try { fs.writeFileSync(EXIT_ONCE_MARKER, String(process.pid), { flag: 'wx' }); } catch (_) { exitThisRun = false; }
  }
  if (exitThisRun) {
    setTimeout(() => { killChild(); process.exit(EXIT_CODE); }, EXIT_AFTER_READY_MS).unref();
  }
}

process.on('SIGINT', () => exitSoon(0));
process.on('SIGTERM', () => exitSoon(0));

// Direct supervisor fixtures need only the loopback HTTP server.
const gatewayChild = process.env.MULTICC_GATEWAY_CHILD?.trim() === '1'
  ? require('../../src/native/binding').gatewayChild
  : null;
if (gatewayChild?.isGatewayChild(process.env)) {
  // The real gateway now requires a live auth snapshot even for /readyz.
  // Keep the native owner reachable until this isolated fixture exits.
  globalThis.__fixtureAuth = require('../../src/native/binding').authSecurity.createAuthSecurity({ secret: 'fixture-token' });
  gatewayChild.connectAuthControl(globalThis.__fixtureAuth);
  gatewayChild.watchGatewayLifeline();
  gatewayChild.listenBehindGateway(server, { port: gatewayChild.internalPort(process.env), onListening });
} else {
  server.listen(PORT, '127.0.0.1', onListening);
}

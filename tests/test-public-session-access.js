'use strict';

const assert = require('node:assert/strict');
const http = require('node:http');
const { EventEmitter } = require('node:events');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');
const express = require('express');
const { createErrorDto, requestContext } = require('../src/native/binding').getApiContract();
const { getNative } = require('../src/native/binding');
const legacyPublicAccess = require('./helpers/legacy-public-session-access');
const publicAccessApi = () => getNative().sessionPublicAccessApi();
const isInternalExecutionSlot = record => publicAccessApi().isInternalExecutionSlot(record);
const mountPublicSessionAccessGuard = (app, options) => publicAccessApi().mountPublicSessionAccessGuard(app, options);
const { mountWsConnectionRouter } = require('../src/native/binding').wsConnectionRouter;

function requestJson(server, pathname) {
  const address = server.address();
  return new Promise((resolve, reject) => {
    const request = http.get({
      hostname: '127.0.0.1',
      port: address.port,
      path: pathname,
    }, response => {
      let body = '';
      response.setEncoding('utf8');
      response.on('data', chunk => { body += chunk; });
      response.on('end', () => {
        let json = null;
        try { json = JSON.parse(body); } catch (_) {}
        resolve({ status: response.statusCode, json });
      });
    });
    request.on('error', reject);
  });
}

test('public REST session guard hides internal execution slots on base and nested paths', async t => {
  const records = new Map([
    ['public-chat', { id: 'public-chat', kind: 'chat' }],
    ['slot-secret', { id: 'slot-secret', kind: 'chat', taskExecutionSlot: true }],
  ]);
  const app = express();
  mountPublicSessionAccessGuard(app, {
    records,
    v1NotFound: (req, res) => res.status(404).json(createErrorDto({
      ...requestContext(req, res),
      message: 'session not found',
      code: 'session_not_found',
    })),
  });
  app.get('/api/sessions/:id', (req, res) => res.json({ reached: req.params.id }));
  app.get('/api/sessions/:id/restart', (req, res) => res.json({ reached: req.params.id }));
  app.get('/api/v1/sessions/:id/waits', (req, res) => res.json({ reached: req.params.id }));
  const server = app.listen(0, '127.0.0.1');
  await new Promise((resolve, reject) => {
    server.once('listening', resolve);
    server.once('error', reject);
  });
  t.after(() => new Promise(resolve => server.close(resolve)));

  assert.deepEqual(await requestJson(server, '/api/sessions/public-chat'), {
    status: 200,
    json: { reached: 'public-chat' },
  });
  assert.deepEqual(await requestJson(server, '/api/sessions/missing/restart'), {
    status: 200,
    json: { reached: 'missing' },
  });
  assert.deepEqual(await requestJson(server, '/api/sessions/slot-secret'), {
    status: 404,
    json: { error: 'session not found' },
  });
  assert.deepEqual(await requestJson(server, '/api/sessions/slot-secret/restart'), {
    status: 404,
    json: { error: 'session not found' },
  });
  assert.deepEqual(await requestJson(server, '/api/v1/sessions/slot-secret/waits'), {
    status: 404,
    json: {
      ok: false,
      error: 'session not found',
      code: 'session_not_found',
      apiVersion: 'v1',
      requestId: 'unknown',
      correlationId: 'unknown',
    },
  });
});

test('internal execution slot discriminator is narrow and reusable by WS admission', () => {
  assert.equal(isInternalExecutionSlot(null), false);
  assert.equal(isInternalExecutionSlot({ taskExecutionSlot: false }), false);
  assert.equal(isInternalExecutionSlot({ taskExecutionSlot: true }), true);

  const frames = [], ws = { close() { frames.push('close'); } };
  const ports = { persistedSessions: new Map(), invalidSessions: new Map(), sendWs: (_, frame) => frames.push(frame) };
  const open = () => require('../src/native/binding').getNative().chatOpenSocket(
    ports, ws, {}, new URL('http://localhost/ws/chat?session=s'));
  assert.equal(open().closed, true);
  const missing = frames.splice(0);
  ports.persistedSessions.set('s', { kind: 'chat', taskExecutionSlot: true });
  assert.equal(open().closed, true);
  assert.deepEqual(frames, missing);
  assert.equal(frames[0].code, 'session_not_found');
  assert.equal(frames[1], 'close');
});

function wsRouterHarness(url, { peerAllowed = true, ticket = null } = {}) {
  const records = new Map([
    ['public-chat', { id: 'public-chat', kind: 'chat' }],
    ['slot-secret', { id: 'slot-secret', kind: 'chat', taskExecutionSlot: true }],
  ]);
  const wss = new EventEmitter();
  wss.clients = new Set();
  const ws = new EventEmitter();
  ws.bufferedAmount = 0;
  ws.send = (_data, _options, callback) => callback?.();
  const closes = [];
  ws.close = (...args) => { closes.push(args); };
  ws.terminate = () => {};
  const sent = [];
  let chatAdmissions = 0;
  let terminalSpawns = 0;

  mountWsConnectionRouter(wss, {
    metrics: { inc() {}, set() {} },
    logger: { warn() {} },
    share: { access: () => null },
    parseCookies: () => ({}),
    isLocalRequest: () => true,
    isRequestPeerAllowed: () => peerAllowed,
    authSecurity: { consumeWsTicket: () => ticket, verifyCookie: () => false, verifyAccessToken: () => false },
    voiceAsr: { handleVoiceWs() { throw new Error('voice route reached'); } },
    ttsService: { handleTtsWs() { throw new Error('tts route reached'); } },
    workspaceRuntime: {
      attachWorkspace() { throw new Error('workspace route reached'); },
      attachMeta() { throw new Error('meta route reached'); },
    },
    auxQueue: { attachClient() { throw new Error('aux route reached'); } },
    auxSessionId: '__aux__',
    loadChatHistory: () => [],
    sessions: new Map(),
    persistedSessions: records,
    createSession: async () => { terminalSpawns += 1; return null; },
    sendWs: (_socket, payload) => { sent.push(payload); },
    resolveCwd: () => '/',
    tmuxWriteInput() {},
    tmuxResize() {},
    applyMaxClientSize() {},
    pushOnInput() {},
    handleChatWs: () => { chatAdmissions += 1; },
    getShuttingDown: () => false,
    getAccessToken: () => ticket ? 'configured' : '',
    allowLegacyWsCookie: false,
    allowLegacyWsToken: false,
    fs,
    path,
    os: require('node:os'),
  });
  wss.emit('connection', ws, {
    url,
    headers: {},
    socket: { remoteAddress: '127.0.0.1' },
  });
  wss.emit('close');
  return { sent, closes, chatAdmissions, terminalSpawns };
}

test('central WS router rejects internal slots before chat or terminal admission', () => {
  const chat = wsRouterHarness('/ws/chat?session=slot-secret');
  assert.equal(chat.chatAdmissions, 0);
  assert.equal(chat.terminalSpawns, 0);
  assert.equal(chat.closes.length, 1);
  assert.equal(chat.sent[0]?.type, 'error');
  assert.doesNotMatch(JSON.stringify(chat.sent), /slot-secret|taskExecutionSlot/);

  const terminal = wsRouterHarness('/?id=slot-secret');
  assert.equal(terminal.chatAdmissions, 0);
  assert.equal(terminal.terminalSpawns, 0);
  assert.equal(terminal.closes.length, 1);
  assert.equal(terminal.sent[0]?.type, 'error');
  assert.doesNotMatch(JSON.stringify(terminal.sent), /slot-secret|taskExecutionSlot/);

  const normal = wsRouterHarness('/ws/chat?session=public-chat');
  assert.equal(normal.chatAdmissions, 1);
  assert.equal(normal.closes.length, 0);
});

test('automatic LAN policy rejects a direct public WebSocket peer before admission', () => {
  const denied = wsRouterHarness('/ws/chat?session=public-chat', { peerAllowed: false });
  assert.equal(denied.chatAdmissions, 0);
  assert.equal(denied.terminalSpawns, 0);
  assert.deepEqual(denied.closes[0], [4003, 'Direct public access disabled']);
});

test('Fleet-scoped WebSocket ticket is bound to the exact remote session', () => {
  const denied = wsRouterHarness('/ws/chat?session=public-chat&ticket=once', {
    ticket: { fleetSessionId: 'different-session', path: '/ws/chat' },
  });
  assert.equal(denied.chatAdmissions, 0);
  assert.deepEqual(denied.closes[0], [4003, 'Forbidden']);

  const admitted = wsRouterHarness('/ws/chat?session=public-chat&ticket=once', {
    ticket: { fleetSessionId: 'public-chat', path: '/ws/chat' },
  });
  assert.equal(admitted.chatAdmissions, 1);
  assert.equal(admitted.closes.length, 0);
});

test('server mounts the public-session guard before any session route surface', () => {
  const source = fs.readFileSync(path.join(__dirname, '..', 'server.js'), 'utf8');
  const guardIndex = source.indexOf('mountPublicSessionAccessGuard(app, { records: persistedSessions');
  assert.notEqual(guardIndex, -1, 'central public-session guard must be mounted');

  const firstSessionSurface = [
    "sessionAdmin.mountRoutes(app, { unattendedApp: orchestrationHost.app })",
    "mountSessionCreateRoutes(sessionRoutesHost.app, {",
    "cliSwitchRuntime.mountRoutes(app",
    "sessionGitRuntime.mountRoutes(app)",
  ].map(marker => source.indexOf(marker)).filter(index => index >= 0).sort((a, b) => a - b)[0];
  assert.ok(Number.isInteger(firstSessionSurface));
  assert.ok(guardIndex < firstSessionSurface,
    'central guard must run before lifecycle/profile/admin session routes');
});

test('Rust public-session access guard matches frozen legacy oracle across inputs, errors and logger payloads', () => {
  assert.equal(
    fs.existsSync(path.join(__dirname, '..', 'src', 'session', 'public-session-access.js')),
    false,
    'retired src/session/public-session-access.js must not exist',
  );
  const rustApi = publicAccessApi();
  for (const val of [null, undefined, 0, '', false, {}, { taskExecutionSlot: false }, { taskExecutionSlot: 1 }, { taskExecutionSlot: true }]) {
    assert.equal(rustApi.isInternalExecutionSlot(val), legacyPublicAccess.isInternalExecutionSlot(val));
    assert.equal(getNative().sessionIsInternalExecutionSlot(val), legacyPublicAccess.isInternalExecutionSlot(val));
  }

  assert.throws(() => rustApi.createPublicSessionAccessGuard({}), TypeError);
  assert.throws(() => legacyPublicAccess.createPublicSessionAccessGuard({}), TypeError);
  assert.throws(() => rustApi.mountPublicSessionAccessGuard(null, { records: new Map() }), TypeError);
  assert.throws(() => legacyPublicAccess.mountPublicSessionAccessGuard(null, { records: new Map() }), TypeError);

  const records = new Map([
    ['pub', { id: 'pub' }],
    ['slot', { id: 'slot', taskExecutionSlot: true }],
  ]);

  function runPair(req, withV1) {
    const out = {};
    for (const [label, api] of [['rust', rustApi], ['legacy', legacyPublicAccess]]) {
      const logs = [];
      let nextCalls = 0;
      let v1Calls = 0;
      let statusCode = null;
      let jsonBody = null;
      const guard = api.createPublicSessionAccessGuard({
        records,
        logger: { warn: (ev, meta) => logs.push([ev, meta]) },
        v1NotFound: withV1 ? () => { v1Calls += 1; return 'v1-not-found'; } : null,
      });
      assert.equal(guard.length, 3, `${label} middleware must keep arity 3 for Express`);
      const res = {
        status(code) { statusCode = code; return this; },
        json(body) { jsonBody = body; return 'json-sent'; },
      };
      const ret = guard(req, res, () => { nextCalls += 1; return 'next-called'; });
      out[label] = { ret, nextCalls, v1Calls, statusCode, jsonBody, logs };
    }
    assert.deepEqual(out.rust, out.legacy);
  }

  runPair({ params: { id: 'pub' }, originalUrl: '/api/sessions/pub', method: 'GET' }, true);
  runPair({ params: { id: 'missing' }, originalUrl: '/api/v1/sessions/missing', method: 'POST' }, true);
  runPair({ params: { id: 'slot' }, originalUrl: '/api/sessions/slot', method: 'DELETE' }, true);
  runPair({ params: { id: 'slot' }, originalUrl: '/api/v1/sessions/slot/waits', method: 'GET' }, true);
  runPair({ params: { id: 'slot' }, originalUrl: '/api/v1/sessions/slot/waits', method: '' }, false);
  runPair({ params: { id: 'slot' }, url: '/api/v1/sessions/slot' }, true);
});

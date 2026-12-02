'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const { spawn } = require('node:child_process');
const { once } = require('node:events');
const { waitForGatewayFixture } = require('./helpers/gateway-fixture-ready');
const fs = require('node:fs');
const path = require('node:path');
const os = require('node:os');
const net = require('node:net');
const http = require('node:http');
const zlib = require('node:zlib');
const WebSocket = require('ws');
const addonPath = process.env.MULTICC_RUST_ADDON || path.join(process.env.MULTICC_RUST_PREBUILT_DIR || path.resolve(__dirname, '../native/prebuilt'), `${process.platform}-${process.arch}`, 'multicc_core.node');
const binary = process.env.MULTICC_GATEWAY_BIN || path.join(path.dirname(addonPath), process.platform === 'win32' ? 'multicc-gateway.exe' : 'multicc-gateway');
const fixture = path.resolve(__dirname, 'helpers/gateway-auth-child.js');
const delay = ms => new Promise(resolve => setTimeout(resolve, ms));
const remote = { host: 'fixture.example', 'x-request-id': 'auth-test', 'x-correlation-id': 'correlation-test' };
function request(port, method, url, headers = {}, body = '') {
  return new Promise((resolve, reject) => {
    const bytes = Buffer.isBuffer(body) ? body : Buffer.from(body);
    const req = http.request({ host: '127.0.0.1', port, method, path: url,
      headers: { ...remote, ...headers, 'content-length': bytes.length }, timeout: 8000 }, res => {
      const chunks = []; res.on('data', c => chunks.push(c));
      res.on('end', () => resolve({ status: res.statusCode, headers: res.headers, body: Buffer.concat(chunks).toString() }));
    });
    req.on('timeout', () => req.destroy(new Error(`fixture request timeout: ${port} ${method} ${url}`)));
    req.on('error', reject); req.end(bytes);
  });
}
async function start(t, native, { testRoutes = false, employeeMemory = false } = {}) {
  const probe = net.createServer(); probe.listen(0, '127.0.0.1'); await once(probe, 'listening');
  const port = probe.address().port; await new Promise(r => probe.close(r));
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-auth-gateway-'));
  const env = { ...process.env, PORT: String(port), HOST: '127.0.0.1', MULTICC_ENV_FILE: path.join(dir, '.env'),
    MULTICC_DATA_DIR: dir, MULTICC_MEMORY_ROOT: path.join(dir, 'memories'),
    MULTICC_GATEWAY_BACKOFF_SCALE: '0.01', MULTICC_RUST_ADDON: addonPath };
  for (const key of Object.keys(env)) if (key.startsWith('MULTICC_GATEWAY_') && key !== 'MULTICC_GATEWAY_BACKOFF_SCALE') delete env[key];
  if (testRoutes) env.MULTICC_GATEWAY_TEST_ROUTES = '1';
  if (employeeMemory) env.MULTICC_TEST_EMPLOYEE_MEMORY = '1';
  const child = spawn(native ? binary : process.execPath, native ? ['serve', '--cwd', dir, '--node', process.execPath, '--stdin-lifeline', '--', fixture] : [fixture],
    { cwd: dir, env, stdio: ['pipe', 'pipe', 'pipe'] });
  let logs = ''; child.stdout.on('data', c => { logs += c; }); child.stderr.on('data', c => { logs += c; });
  t.after(async () => {
    if (child.exitCode === null && child.signalCode === null) { const exit = once(child, 'exit'); child.kill('SIGINT'); await exit; }
    fs.rmSync(dir, { recursive: true, force: true });
  });
  const ready = await waitForGatewayFixture(
    child, () => request(port, 'GET', '/fixture/state'), () => logs,
  );
  if (!ready) throw new Error(`fixture exited (${child.exitCode}): ${logs}`);
  return { port, dir, child };
}

test('Rust WS probe consumes a cyclic VM-held ticket from the child owner', { timeout: 30000 }, async t => {
  const { port } = await start(t, true, { testRoutes: true });
  const issue = await request(port, 'POST', '/fixture/issue-probe');
  assert.equal(issue.status, 200);
  const ticket = JSON.parse(issue.body).ticket;
  const url = `ws://127.0.0.1:${port}/__gateway_test/ws?ticket=${ticket}`;
  const socket = new WebSocket(url);
  const message = once(socket, 'message');
  await once(socket, 'open');
  socket.send('{"type":"ping"}');
  assert.equal((await message)[0].toString(), '{"type":"pong","apiVersion":"v1"}');
  socket.close();
  await once(socket, 'close');
  const replay = new WebSocket(url);
  const closed = once(replay, 'close');
  await once(replay, 'open');
  assert.equal((await closed)[0], 4003);
  const state = JSON.parse((await request(port, 'GET', '/fixture/state')).body);
  assert.equal(state.count, 0);
  assert.equal(state.hits.some(path => path === '/__gateway_test/ws'), false);
  const wrong = JSON.parse((await request(port, 'POST', '/fixture/issue')).body);
  const other = new WebSocket(`ws://127.0.0.1:${port}/__gateway_test/ws?ticket=${wrong.ticket}`);
  const wrongClose = once(other, 'close');
  await once(other, 'open');
  assert.equal((await wrongClose)[0], 4003);
  const consumed = await request(port, 'POST', '/fixture/consume', { 'content-type': 'application/json' },
    JSON.stringify({ ticket: wrong.ticket, path: '/ws/test' }));
  assert.equal(JSON.parse(consumed.body), null, 'a wrong-scope redemption still spends the child ticket');
});

test('Rust WS probe emits the same ping response frame bytes as Node ws', { timeout: 30000 }, async t => {
  const { port } = await start(t, true, { testRoutes: true });
  const oracle = http.createServer();
  const wss = new WebSocket.Server({ noServer: true });
  oracle.on('upgrade', (req, socket, head) => wss.handleUpgrade(req, socket, head, ws => {
    ws.on('message', raw => {
      try { if (JSON.parse(raw.toString()).type === 'ping') ws.send('{"type":"pong","apiVersion":"v1"}'); } catch {}
    });
  }));
  oracle.listen(0, '127.0.0.1'); await once(oracle, 'listening');
  t.after(() => new Promise(resolve => oracle.close(resolve)));
  const probe = (targetPort, targetPath, opcode, payloadText) => new Promise((resolve, reject) => {
    const socket = net.createConnection(targetPort, '127.0.0.1');
    const timer = setTimeout(() => { socket.destroy(); reject(new Error('raw WS frame timed out')); }, 5000);
    let data = Buffer.alloc(0), upgraded = false;
    socket.once('error', error => { clearTimeout(timer); reject(error); });
    socket.once('connect', () => socket.write(`GET ${targetPath} HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n`));
    socket.on('data', chunk => {
      data = Buffer.concat([data, chunk]);
      if (!upgraded) {
        const end = data.indexOf('\r\n\r\n');
        if (end < 0) return;
        if (!data.subarray(0, end).toString().startsWith('HTTP/1.1 101 ')) {
          clearTimeout(timer); socket.destroy(); reject(new Error('upgrade rejected')); return;
        }
        data = data.subarray(end + 4); upgraded = true;
        const payload = Buffer.from(payloadText), mask = Buffer.from([3, 5, 7, 11]);
        const masked = Buffer.from(payload.map((byte, index) => byte ^ mask[index % 4]));
        socket.write(Buffer.concat([Buffer.from([0x80 | opcode, 0x80 | payload.length]), mask, masked]));
      }
      if (data.length < 2) return;
      const length = data[1] & 0x7f;
      if (length >= 126 || data.length < length + 2) return;
      clearTimeout(timer); socket.destroy(); resolve(data.subarray(0, length + 2));
    });
  });
  for (const [opcode, payload] of [[1, '{"type":"ping"}'], [2, '{"type":"ping"}'],
    [1, '{"type":"ping","extra":"\\ud800"}'], [2, '{"type":"ping","extra":1e400}']]) {
    const issued = JSON.parse((await request(port, 'POST', '/fixture/issue-probe')).body);
    const rust = await probe(port, `/__gateway_test/ws?ticket=${issued.ticket}`, opcode, payload);
    const node = await probe(oracle.address().port, '/ws/chat', opcode, payload);
    assert.deepEqual(rust, node, `opcode ${opcode}`);
  }
});

test('Rust WS probe fans out within one session and isolates other sessions', { timeout: 30000 }, async t => {
  const { port } = await start(t, true, { testRoutes: true });
  const sockets = [];
  t.after(() => sockets.forEach(socket => socket.terminate()));
  async function connect(session) {
    const issued = JSON.parse((await request(port, 'POST', '/fixture/issue-probe')).body);
    const socket = new WebSocket(`ws://127.0.0.1:${port}/__gateway_test/ws?ticket=${issued.ticket}&session=${session}`);
    sockets.push(socket);
    const events = [];
    socket.on('message', data => events.push(data.toString()));
    await once(socket, 'open');
    const ready = once(socket, 'message');
    socket.send('{"type":"ping"}');
    assert.equal((await ready)[0].toString(), '{"type":"pong","apiVersion":"v1"}');
    return { socket, events };
  }
  const a = await connect('session-a'), sibling = await connect('session-a'), other = await connect('session-b');
  const aEvent = once(a.socket, 'message'), siblingEvent = once(sibling.socket, 'message');
  a.socket.send('{"type":"test_broadcast"}');
  const expected = '{"type":"test_broadcast","apiVersion":"v1"}';
  assert.equal((await aEvent)[0].toString(), expected);
  assert.equal((await siblingEvent)[0].toString(), expected);
  const otherPong = once(other.socket, 'message');
  other.socket.send('{"type":"ping"}');
  assert.equal((await otherPong)[0].toString(), '{"type":"pong","apiVersion":"v1"}', 'cross-session broadcast leaked or pong changed');
  assert.equal(other.events.includes(expected), false, 'cross-session broadcast leaked');
});

test('Rust chat hub probe replays before live delivery and isolates sessions', { timeout: 30000 }, async t => {
  const { port } = await start(t, true, { testRoutes: true });
  const sockets = [];
  t.after(() => sockets.forEach(socket => socket.terminate()));
  async function connect(session) {
    const issued = JSON.parse((await request(port, 'POST', '/fixture/issue-probe')).body);
    const socket = new WebSocket(`ws://127.0.0.1:${port}/__gateway_test/ws?hub=1&ticket=${issued.ticket}&session=${session}`);
    sockets.push(socket);
    const events = [];
    socket.on('message', data => events.push(data.toString()));
    await once(socket, 'open');
    return { socket, events };
  }
  async function waitFor(client, length) {
    for (let n = 0; n < 500 && client.events.length < length; n += 1) await delay(10);
    assert.ok(client.events.length >= length, `expected ${length} frames, got ${client.events.length}`);
  }
  const first = await connect('a');
  first.socket.send('{"type":"ping"}');
  await waitFor(first, 1);
  first.socket.send('{"type":"test_replay"}');
  first.socket.send('{"type":"test_replay"}');
  await waitFor(first, 3);
  const second = await connect('a');
  second.socket.send('{"type":"ping"}');
  await waitFor(second, 3);
  assert.deepEqual(second.events.slice(0, 3), [
    '{"type":"test_replay","apiVersion":"v1"}',
    '{"type":"test_replay","apiVersion":"v1"}',
    '{"type":"pong","apiVersion":"v1"}',
  ]);
  const other = await connect('b');
  other.socket.send('{"type":"ping"}');
  await waitFor(other, 1);
  assert.deepEqual(other.events, ['{"type":"pong","apiVersion":"v1"}']);
  first.socket.send('{"type":"test_replay"}');
  await waitFor(second, 4);
  assert.equal(second.events[3], '{"type":"test_replay","apiVersion":"v1"}');
  assert.equal(other.events.length, 1);
});

function normalize(response) {
  const headers = { ...response.headers };
  for (const key of ['date', 'connection', 'keep-alive']) delete headers[key];
  if (headers['set-cookie']?.[0].startsWith('multicc_auth=ey')) headers['set-cookie'] = headers['set-cookie'].map(c => c.replace(/^multicc_auth=[^;]+/, 'multicc_auth=<signed>'));
  let body = response.body;
  if (response.status === 200 && body.startsWith('{"ticket":')) {
    const value = JSON.parse(body); assert.equal(value.ticket.length, 32); assert.ok(value.expiresAt > Date.now());
    value.ticket = '<ticket>'; value.expiresAt = '<expiry>'; body = JSON.stringify(value);
    delete headers.etag; delete headers['content-length'];
  }
  return { status: response.status, headers, body };
}

test('native front door auth matches Express HTTP responses and owns the endpoints', { timeout: 60000 }, async t => {
  const legacy = await start(t, false), native = await start(t, true);
  const form = { 'content-type': 'application/x-www-form-urlencoded' };
  const authenticated = { 'x-access-token': 'fixture-token' };
  const cases = [
    ['GET', '/login'],
    ...['error[=x', 'error[__proto__]=x', 'error[constructor]=x', 'error&error=', 'redirect[=x&redirect=/chat'].map(q => ['GET', '/login?' + q]),
    ['OPTIONS', '/login', { 'content-type': 'application/json' }, '{bad'], ['HEAD', '/LOGIN/'], ['GET', '/login?error=1&redirect=%2Ffoo%3Fa%3D1%26b%3D2'],
    ['GET', '/login?redirect[]=x&error[]='], ['GET', '/logout'], ['OPTIONS', '/login'], ['OPTIONS', '/LOGIN'],
    ['POST', '/login', form, 'password=wrong&redirect=//evil.example'],
    ['POST', '/login', form, 'password=fixture-token&redirect=/chat?a=1'],
    ['POST', '/LOGIN/', { ...form, 'x-forwarded-proto': 'https, http' }, 'password=fixture-token'],
    ['POST', '/login', form, 'password=fixture-token&password=wrong'],
    ['POST', '/login', form, 'password[]=fixture-token'],
    ['POST', '/login', form, 'password=%ZZ&redirect=%C3%28'],
    ['POST', '/login', { ...form, 'content-encoding': 'gzip' }, zlib.gzipSync('password=fixture-token')],
    ['POST', '/login', { ...form, 'content-encoding': 'deflate' }, zlib.deflateSync('password=fixture-token')],
    ['POST', '/login', { 'content-type': 'application/x-www-form-urlencoded; charset=latin1' }, 'password=fixture-token'],
    ['POST', '/login', form, 'x='.repeat(60000)],
    ['POST', '/login', form, 'x=1&'.repeat(1000)],
    ['POST', '/api/auth/exchange'], ['POST', '/api/auth/exchange', authenticated],
    ['POST', '/api/auth/exchange', { host: 'localhost' }], ['OPTIONS', '/api/auth/exchange', authenticated],
    ['POST', '/api/auth/ws-ticket', authenticated],
    ...['/ws/test', '//evil.example/ws', '', false, 0, [], {}, '/ws/中文'].map(p => ['POST', '/api/auth/ws-ticket', { ...authenticated, 'content-type': 'application/json' }, JSON.stringify({ path: p })]),
    ...['{bad', '{"path":1e400}', '{"path":-1e400}', '{"path":-0}', '{"path":"/a","path":"/b"}'].map(body => ['POST', '/api/auth/ws-ticket', { ...authenticated, 'content-type': 'application/json' }, body]),
    ['POST', '/api/auth/ws-ticket', { ...authenticated, 'content-type': 'application/json' }, JSON.stringify({ path: '/ws/' + 'x'.repeat(4096) })],
  ];
  for (const args of cases) {
    const a = await request(legacy.port, ...args), b = await request(native.port, ...args);
    assert.deepEqual(normalize(b), normalize(a), JSON.stringify(args.slice(0, 2)));
  }
  const state = JSON.parse((await request(native.port, 'GET', '/fixture/state')).body);
  assert.deepEqual(state.hits.filter(p => !p.startsWith('/fixture/')), []);
  assert.equal(state.capabilityLeaked, false);
  console.log(`auth HTTP differential: ${cases.length} cases; native endpoints never reached Express`);
});

test('one Rust ticket table handles gateway issuance, host metadata, WS replay and live state', { timeout: 60000 }, async t => {
  const { port, dir } = await start(t, true);
  const authorized = { 'x-access-token': 'fixture-token', 'content-type': 'application/json' };
  const issue = async () => JSON.parse((await request(port, 'POST', '/api/auth/ws-ticket', authorized, '{"path":"/ws/test"}')).body);
  const consume = async (ticket, pathname) => JSON.parse((await request(port, 'POST', '/fixture/consume', { 'content-type': 'application/json' }, JSON.stringify({ ticket, path: pathname }))).body);
  const addon = require(addonPath);
  const paired = JSON.parse(await addon.machineOperation(dir, 'pair', JSON.stringify({ ownerId: 'machine_fixture', name: 'fixture' }))).data;
  const machine = await request(port, 'POST', '/api/auth/ws-ticket', { 'x-multicc-machine-grant': paired.grant, 'content-type': 'application/json' }, '{"path":"/ws/test"}');
  assert.equal(machine.status, 200);
  assert.equal((await consume(JSON.parse(machine.body).ticket, '/ws/test')).machineGrantId, paired.grantId);
  assert.equal((await request(port, 'POST', '/api/auth/ws-ticket', { ...authorized, 'x-multicc-machine-grant': 'mcg_invalid' })).status, 403);
  await addon.machineOperation(dir, 'revoke', JSON.stringify({ id: paired.grantId }));
  assert.equal((await request(port, 'POST', '/api/auth/ws-ticket', { 'x-multicc-machine-grant': paired.grant })).status, 403);
  let ticket = await issue();
  assert.equal(await consume(ticket.ticket, '/wrong'), null);
  assert.equal(await consume(ticket.ticket, '/ws/test'), null);
  ticket = await issue();
  const results = await Promise.all(Array.from({ length: 12 }, () => consume(ticket.ticket, '/ws/test')));
  assert.equal(results.filter(Boolean).length, 1);
  assert.equal(results.find(Boolean).correlationId, 'correlation-test');
  const host = JSON.parse((await request(port, 'POST', '/fixture/issue')).body);
  assert.equal((await consume(host.ticket, '/ws/test')).source, 'host');
  ticket = await issue();
  const ws = new WebSocket(`ws://127.0.0.1:${port}/ws/test?ws_ticket=${ticket.ticket}`);
  const closed = once(ws, 'close'); const message = once(ws, 'message');
  assert.equal(JSON.parse((await message)[0]).requestId, 'auth-test'); await closed;
  assert.equal(await consume(ticket.ticket, '/ws/test'), null);
  const exchange = await request(port, 'POST', '/api/auth/exchange', authorized);
  const cookie = exchange.headers['set-cookie'][0].split(';')[0];
  assert.equal((await request(port, 'POST', '/api/auth/ws-ticket', { cookie })).status, 200);
  fs.writeFileSync(path.join(dir, '.env'), 'ACCESS_TOKEN=unapplied-token\n');
  assert.equal((await request(port, 'POST', '/api/auth/exchange', authorized)).status, 204);
  await request(port, 'POST', '/fixture/rotate', { 'content-type': 'text/plain' }, 'rotated-token');
  assert.equal((await request(port, 'POST', '/api/auth/exchange', authorized)).status, 403);
  assert.equal((await request(port, 'POST', '/api/auth/ws-ticket', { cookie })).status, 403);
  assert.equal((await request(port, 'POST', '/api/auth/exchange', { 'x-access-token': 'rotated-token' })).status, 204);
  await request(port, 'POST', '/fixture/shutdown');
  for (const endpoint of ['/api/auth/exchange', '/api/auth/ws-ticket', '/api/run-config/presets']) {
    const response = await request(port, endpoint.endsWith('presets') ? 'GET' : 'POST', endpoint, { 'x-access-token': 'rotated-token' });
    // Native presets GET and auth POST all observe the same shutdown owner.
    assert.equal(response.status, 503); assert.equal(response.headers['retry-after'], '1'); assert.equal(JSON.parse(response.body).code, 'SERVER_SHUTTING_DOWN');
  }
});


test('child restart invalidates its tickets and control state without accepting stale authority', { timeout: 30000 }, async t => {
  const { port } = await start(t, true);
  const before = JSON.parse((await request(port, 'GET', '/fixture/state')).body);
  const headers = { 'x-access-token': 'fixture-token' };
  const ticket = JSON.parse((await request(port, 'POST', '/api/auth/ws-ticket', headers)).body);
  await request(port, 'POST', '/fixture/crash');
  let next;
  for (let i = 0; i < 100; i++) {
    await delay(30);
    try { next = JSON.parse((await request(port, 'GET', '/fixture/state')).body); } catch { continue; }
    if (next.pid !== before.pid) break;
  }
  assert.notEqual(next?.pid, before.pid);
  assert.equal(next.capabilityLeaked, false);
  const consumed = await request(port, 'POST', '/fixture/consume', { 'content-type': 'application/json' }, JSON.stringify({ ticket: ticket.ticket, path: '/' }));
  assert.equal(JSON.parse(consumed.body), null);
  assert.equal((await request(port, 'POST', '/api/auth/exchange', headers)).status, 204);
});

test('employee APIs authenticate before storage, own CRUD and persist accepted suggestions in the isolated memory root', { timeout: 30000 }, async t => {
  const { port, dir } = await start(t, true, { employeeMemory: true });
  const jsonHeaders = { 'content-type': 'application/json' };
  const authorized = { ...jsonHeaders, 'x-access-token': 'fixture-token' };
  const api = async (method, endpoint, value = {}) => request(port, method, endpoint, authorized, JSON.stringify(value));
  const db = path.join(dir, 'employees.sqlite');

  for (const method of ['GET', 'POST', 'PATCH']) {
    const endpoint = method === 'PATCH' ? '/api/employees/emp_missing' : '/api/employees';
    const denied = await request(port, method, endpoint, jsonHeaders, '{bad');
    assert.equal(denied.status, 403, `${method} must authenticate before parsing the body`);
    assert.equal(JSON.parse(denied.body).code, 'AUTH_REQUIRED');
  }
  assert.equal(fs.existsSync(db), false, 'unauthorized requests must not create the employee store');

  const created = await api('POST', '/api/employees', { name: '隔离员工', title: '测试岗位', rolePrompt: '按岗位 SOP 执行' });
  assert.equal(created.status, 201, created.body);
  const employee = JSON.parse(created.body).employee;
  assert.ok(employee.id.startsWith('emp_'));
  assert.ok(fs.existsSync(db));

  const updated = await api('PATCH', `/api/employees/${employee.id}`, { name: '已改名员工', expectedVersion: employee.version });
  assert.equal(updated.status, 200, updated.body);
  const conflict = await api('PATCH', `/api/employees/${employee.id}`, { name: '旧版本覆盖', expectedVersion: employee.version });
  assert.equal(conflict.status, 409, conflict.body);
  const detail = await api('GET', `/api/employees/${employee.id}`);
  assert.equal(JSON.parse(detail.body).employee.name, '已改名员工');

  const proposal = { taskId: 'tsk_fixture', segmentKey: 'segment_fixture', content: '[规则] 发布后检查商品详情并保存结果。' };
  const suggested = await api('POST', `/api/employees/${employee.id}/suggestions`, proposal);
  assert.equal(suggested.status, 201, suggested.body);
  const suggestion = JSON.parse(suggested.body).suggestion;
  assert.equal(suggestion.status, 'pending');
  const memoryFile = path.join(dir, 'memories', '_employees', employee.id, 'MEMORY.md');
  assert.equal(fs.existsSync(memoryFile), false, 'a pending proposal must not enter employee memory');
  const repeated = await api('POST', `/api/employees/${employee.id}/suggestions`, proposal);
  assert.equal(JSON.parse(repeated.body).suggestion.id, suggestion.id, 'the same completion segment must be idempotent');
  const accepted = await api('POST', `/api/employees/${employee.id}/suggestions/${suggestion.id}/accept`);
  assert.equal(accepted.status, 200, accepted.body);
  assert.equal(JSON.parse(accepted.body).suggestion.status, 'accepted');
  assert.ok(fs.readFileSync(memoryFile, 'utf8').includes(proposal.content));

  assert.equal((await api('POST', `/api/employees/${employee.id}/archive`)).status, 200);
  const active = await api('GET', '/api/employees');
  assert.equal(JSON.parse(active.body).employees.length, 0);
  const all = await api('GET', '/api/employees?includeArchived=1');
  assert.equal(JSON.parse(all.body).employees.length, 1, 'archival preserves historical employee records');
  assert.equal((await api('POST', `/api/employees/${employee.id}/restore`)).status, 200);

  const state = JSON.parse((await request(port, 'GET', '/fixture/state')).body);
  assert.deepEqual(state.hits.filter(p => p.startsWith('/api/employees')), [], 'the Node fixture must never handle native employee APIs');
  assert.ok(state.hits.includes('/api/__host/secrets-vault'), 'employee memory must use the vault redaction port');
});

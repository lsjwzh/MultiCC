'use strict';
const { test } = require('node:test');
const assert = require('node:assert/strict');
const { EventEmitter } = require('node:events');
const fs = require('node:fs');
const path = require('node:path');
const { fixture, manifest, root } = require('./helpers/frozen-batch36/load.cjs');
const addon = require('../src/native/binding').getNative();
const modes = ['oracle', 'current'];
async function compare(scenario) { assert.deepEqual(await scenario('current'), await scenario('oracle')); }
function fakeClock() {
  const trace = [], jobs = new Map(); let id = 0;
  return { trace, jobs, set(fn, delay) { const timer = { id: ++id, fn, delay, unref() { trace.push(['unref', this.id]); }, refresh() { trace.push(['refresh', this.id]); } }; jobs.set(timer.id, timer); trace.push(['timer', timer.id, delay]); return timer; },
    clear(timer) { trace.push(['clear', timer?.id]); jobs.delete(timer?.id); } };
}
async function withClock(scenario) {
  const old = { setTimeout, clearTimeout }; const clock = fakeClock();
  global.setTimeout = clock.set.bind(clock); global.clearTimeout = clock.clear.bind(clock);
  try { return await scenario(clock); } finally { Object.assign(global, old); }
}
test('batch36 freezes ten independent original files and retires every production path', () => {
  assert.equal(manifest.files.length, 10);
  const f = fixture();
  for (const item of manifest.files) {
    assert.equal(fs.existsSync(path.join(root, item.source)), false, item.source);
    // Every file is hash checked independently, including the lazy CPR file.
    const bytes = fs.readFileSync(path.join(__dirname, 'helpers/frozen-batch36', item.file));
    assert.equal(require('node:crypto').createHash('sha256').update(bytes).digest('hex'), item.sha256);
  }
  assert.throws(() => f.lookup('../binding'), /not allowed/);
  assert.throws(() => f.lookup('../other-production'), /not allowed/);
  assert.equal(typeof addon.runtimeBridgePortsApi, 'function');
});
test('port construction stays lazy and public facade keys/arity remain compatible', () => {
  const unused = () => { throw new Error('eager dependency'); };
  const factory = addon.runtimeBridgePortsApi({ native: {}, binding: {}, process, require: unused, resolve: unused, moduleDir: path.join(root, 'src/native') });
  assert.equal(typeof factory.make, 'function');
  for (const key of ['apkDistribution', 'cdpdPorts', 'opsProcess', 'doctorPost', 'sessionHibernation', 'routerToolRuntime', 'secretTools', 'routerToolHost']) {
    const f = fixture({ addon }); const current = f.current(key), old = f.oracle(key);
    assert.deepEqual(Object.keys(current), Object.keys(old), key);
    for (const name of Object.keys(old)) if (typeof old[name] === 'function') assert.equal(current[name].length, old[name].length, key + '.' + name);
  }
});
test('shared error constructors retain subclass setters, defaults, and nonwritable failures', async () => {
  for (const [key, name, args] of [
    ['providerRouterPort', 'PortError', ['message', 'code']], ['providerProxyGuard', 'AdmissionError', [{ sessionId: 's', reason: 'reason' }]],
    ['secretTools', 'SecretToolError', ['code', 'message', null]], ['routerToolRuntime', 'RouterToolError', ['invalid_arguments', 'message', undefined]],
  ]) await compare(async mode => {
    const C = fixture({ addon })[mode](key)[name]; const trace = [];
    class Child extends C { set code(value) { trace.push(['code', value]); } }
    const error = new Child(...args);
    assert.ok(error instanceof Child && error instanceof C && error instanceof Error);
    assert.throws(() => C(...args), TypeError);
    const plain = new C(...args);
    const detail = [C.length, plain.name, plain.code, plain.statusCode, plain.retryable, Object.keys(plain), trace, Object.hasOwn(error, 'code')];
    class Readonly extends C {}
    Object.defineProperty(Readonly.prototype, 'name', { value: 'locked' });
    assert.throws(() => new Readonly(...args), TypeError);
    return detail;
  });
});
test('hibernation FIFO preserves synchronous locks, Promise identity, and microtask order', async () => {
  await compare(async mode => {
    const ports = fixture({ addon })[mode]('sessionHibernation'); const c = ports.coordination(); const trace = [];
    const first = c.acquire('x').then(release => { trace.push('first'); return release; });
    trace.push(c.isLocked('x')); queueMicrotask(() => trace.push('microtask'));
    const second = c.acquire('x').then(release => { trace.push('second'); return release; });
    const release = await first; trace.push(c.isLocked('x')); release(); release(); (await second)(); await c.join(); trace.push(c.isLocked('x'));
    const cause = new Error('run'); const job = c.serialized('z', () => { trace.push(['run', c.active()]); throw cause; });
    await assert.rejects(job, error => error === cause); trace.push(c.active());
    let finish; const once = c.once(() => new Promise(resolve => { finish = resolve; })); assert.equal(c.once(() => { throw Error('twice'); }), once);
    finish(7); trace.push(await once, c.sweeping()); return trace;
  });
});
test('hibernation startup visits a snapshot with live map reads and exact await boundaries', async () => {
  for (const pending of [null, undefined, false, Promise.resolve()]) await compare(async mode => {
    const ports = fixture({ addon })[mode]('sessionHibernation'); const records = new Map([['a', 1], ['b', 2], ['c', 3]]), trace = [];
    const job = ports.visitRecords(records, 'phase', p => trace.push(['progress', p.completed, p.total]), value => {
      trace.push(['visit', value]); if (value === 1) { records.delete('b'); records.set('c', 4); records.set('d', 5); } return pending;
    }).then(() => trace.push('complete'));
    queueMicrotask(() => trace.push('microtask')); await job; return trace;
  });
});
test('APK keeps allowHost throws synchronous and reads redirect headers twice', async () => {
  for (const mode of modes) {
    const api = fixture({ addon })[mode]('apkDistribution'); const cause = new Error('host');
    assert.throws(() => api.requestText({}, 'https://ok.test/', { allowHost() { throw cause; } }), error => error === cause);
    await assert.rejects(api.requestText({}, 'http://ok.test/', { allowHost() { throw Error('must not call'); } }), /untrusted_host/);
  }
  await compare(async mode => {
    let respond, reads = 0; const trace = [], request = new EventEmitter();
    const api = fixture({ addon })[mode]('apkDistribution');
    const job = api.requestText({ https: { get(url, options, cb) { respond = cb; trace.push([url, options.timeout]); return request; } } }, 'https://ok.test/', { allowHost: () => true, maxRedirects: '10', maxBytes: 10n }, '2');
    const response = new EventEmitter(); response.statusCode = 302; Object.defineProperty(response, 'headers', { get() { reads++; return { location: '/next' }; } });
    respond(response); const error = await job.catch(e => e); return [error.message, error.statusCode, reads, trace];
  });
});
test('APK byte caps and transport errors preserve original identities and once settlement', async () => {
  await compare(async mode => {
    let respond; const request = new EventEmitter(), response = new EventEmitter(), trace = [];
    Object.assign(response, { statusCode: 200, headers: {}, setEncoding: value => trace.push(value), destroy: () => trace.push('destroy') });
    const job = fixture({ addon })[mode]('apkDistribution').requestText({ https: { get(_url, _options, cb) { respond = cb; return request; } } }, 'https://ok.test/', { allowHost: () => true, maxBytes: 4n });
    respond(response); response.emit('data', '你'); response.emit('data', '好'); response.emit('data', 'ignored'); response.emit('end');
    return [(await job.catch(error => error)).message, trace];
  });
});
test('CDP socket completion clears its timer, destroys once, and resolves only one result', async () => {
  await compare(mode => withClock(async clock => {
    const trace = []; const socket = new EventEmitter(); socket.destroy = () => trace.push('destroy'); socket.write = body => trace.push(body);
    const api = fixture({ addon })[mode]('cdpdPorts'); const job = api.request({ x: 1 }, () => '/socket', { createConnection: opts => { trace.push(opts.path); return socket; } }, 100);
    socket.emit('connect'); socket.emit('data', Buffer.from('{"ok":')); socket.emit('data', Buffer.from('true}\nignored\n')); socket.emit('close');
    return [await job, trace, clock.trace];
  }));
});
test('ops captures SDK functions and clears delayed group kills when the child finishes', async () => {
  await compare(mode => withClock(async clock => {
    const trace = [], child = new EventEmitter(); child.pid = 43210;
    for (const key of ['stdout', 'stderr']) child[key] = Object.assign(new EventEmitter(), { setEncoding: value => trace.push([key, value]) });
    const sdk = { spawn(file, args, options) { trace.push([file, args, options]); return child; }, execFile(_file, _args, _opts, done) { done({ code: 'ENOENT' }, null); } };
    const api = fixture({ addon, dependencies: { 'node:child_process': sdk }, process: { platform: 'darwin', env: { HOME: '/user' }, kill: (pid, sig) => trace.push([pid, sig]) } })[mode]('opsProcess');
    sdk.spawn = () => { throw Error('replacement must not run'); };
    const handle = api.startShell('echo ok', { timeoutMs: 50, onOutput: (text, stream) => trace.push([text, stream]) });
    child.stdout.emit('data', 'ok'); handle.stop(); handle.stop(); child.emit('close', 0); child.emit('error', Error('late'));
    return [await handle.done, await api.execGitFile('git', []), trace, clock.trace, clock.jobs.size];
  }));
});
test('Doctor pre-abort installs the error handler before destroy and never ends the request', async () => {
  await compare(mode => withClock(async clock => {
    const trace = [], request = new EventEmitter(); request.destroy = error => { trace.push(['destroy', request.listenerCount('error'), error.cancelled]); request.emit('error', error); return request; }; request.end = () => trace.push('end');
    const sdk = { request: () => request }; const signal = { aborted: true, removeEventListener: event => trace.push(['remove', event]) };
    const api = fixture({ addon, dependencies: { 'node:http': sdk, 'node:https': sdk } })[mode]('doctorPost');
    const error = await api.createPost(() => { throw Error('decode'); })({ url: 'https://ok.test/' }, {}, {}, 100, signal).catch(e => e);
    return [error.message, error.cancelled, trace, clock.trace];
  }));
});
test('Doctor still decodes late end and counts UTF-16 code units', async () => {
  await compare(mode => withClock(async clock => {
    let respond; const trace = [], req = new EventEmitter(), res = new EventEmitter(); req.end = () => {}; req.destroy = () => {};
    Object.assign(res, { statusCode: 201, headers: { 'content-type': 'application/json' }, setEncoding: value => trace.push(value) });
    const api = fixture({ addon, dependencies: { 'node:http': { request: (_opts, cb) => { respond = cb; return req; } } } })[mode]('doctorPost');
    const cause = new Error('transport'), target = { url: 'http://ok.test/' };
    const job = api.createPost((actual, status, type, body) => { assert.equal(actual, target); trace.push([status, type, body]); return {}; })(target, {}, {}, 100);
    respond(res); res.emit('data', '😀'); req.emit('error', cause); res.emit('end'); await assert.rejects(job, error => error === cause); return [trace, clock.trace];
  }));
});
module.exports = { compare, withClock };

test('relational limits and deadline addition treat null and null-valued objects as primitives', async () => {
  await compare(async mode => {
    const effects = [], previousNow = Date.now;
    Date.now = () => 100;
    try {
      const api = fixture({ addon })[mode]('cdpdPorts');
      const value = { [Symbol.toPrimitive](hint) { effects.push(hint); return null; } };
      const valueOf = { valueOf() { effects.push("valueOf"); return null; } };
      const toString = { valueOf() { effects.push("nonprimitive"); return this; },
        toString() { effects.push("toString"); return null; } };
      const values = [null, value, valueOf, toString]
        .map(input => [api.deadline(input), api.beforeDeadline(input)]);
      return [values, effects];
    } finally { Date.now = previousNow; }
  });
  await compare(async mode => {
    const trace = [], req = new EventEmitter(); let respond;
    const api = fixture({ addon })[mode]('apkDistribution');
    const job = api.requestText({ https: { get(_url, _opts, callback) { respond = callback; return req; } } }, 'https://ok.test/', { allowHost: () => true, maxBytes: null });
    respond({ statusCode: 200, headers: { 'content-length': '1' }, destroy() { trace.push('destroy'); } });
    const error = await job.catch(error => error); return [error.name, error.message, trace];
  });
});

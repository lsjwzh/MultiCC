'use strict';
const { test } = require('node:test');
const assert = require('node:assert/strict');
const { EventEmitter } = require('node:events');
const { fixture } = require('./helpers/frozen-batch36/load.cjs');
const addon = require('../src/native/binding').getNative();
const compare = async fn => assert.deepEqual(await fn('current'), await fn('oracle'));
test('OAuth request streaming preserves capture, next arity, IteratorClose, and replay termination', async () => {
  for (const replay of [false, true]) await compare(async mode => {
    const trace = []; let n = 0;
    const source = { [Symbol.asyncIterator]() { trace.push('iterator'); return this; },
      next(...args) { trace.push(['next', args.length, args[0]]); return Promise.resolve(n++ ? { done: true, value: 'unused' } : { done: false, value: Buffer.from('x') }); },
      return(...args) { trace.push(['return', args.length]); return Promise.resolve({ done: true, value: args[0] }); },
      custom() { assert.equal(this, source); return 3; } };
    const api = fixture({ addon })[mode]('providerOAuthRecovery');
    const req = api.requestStream(source, replay ? source : null, chunk => trace.push(['capture', chunk.toString()]));
    assert.equal(req.custom(), 3); const iterator = req[Symbol.asyncIterator]();
    const first = await iterator.next(); const second = await iterator.next('discard');
    return [trace, first.value.toString(), second];
  });
  await compare(async mode => {
    const trace = [], cause = Error('capture');
    const source = { [Symbol.asyncIterator]() { return this; }, next() { return Promise.resolve({ value: 'x', done: false }); }, return() { trace.push('close'); return Promise.reject(Error('close')); } };
    const api = fixture({ addon })[mode]('providerOAuthRecovery');
    await assert.rejects(api.requestStream(source, null, () => { throw cause; })[Symbol.asyncIterator]().next(), e => e === cause);
    return trace;
  });
});
test('response observation keeps dynamic receivers, method return values, and event order', async () => {
  await compare(async mode => {
    const trace = [], res = new EventEmitter(), receiver = {};
    res.write = function (...args) { assert.equal(this, receiver); trace.push(['write', ...args]); return false; };
    res.end = function (...args) { assert.equal(this, receiver); trace.push(['end', ...args]); return 17; };
    fixture({ addon })[mode]('providerStallWatch').observeResponse(res, value => trace.push(['observe', value]), () => trace.push('finish'), () => trace.push('disconnect'));
    assert.equal(res.write.call(receiver, 'x', 'utf8'), false); assert.equal(res.end.call(receiver, 'y'), 17);
    res.emit('finish'); res.emit('close'); res.emit('error', Error('x')); return trace;
  });
});
test('session probe preserves env defaults, synchronous null, and native Promise identity', async () => {
  await compare(async mode => {
    const trace = [], promise = Promise.resolve('probe');
    const api = fixture({ addon, process: { env: { XDG_DATA_HOME: '/actual' } }, dependencies: { 'node:os': { homedir: () => '/home' } },
      native: { nativeSessionProbeAsync: input => { trace.push(JSON.parse(input)); return promise; }, nativeSessionProbeSync: (input, fs) => { trace.push([JSON.parse(input), fs]); return true; } } })[mode]('sessionProbe');
    assert.equal(api.nativeSessionExistsAsync('claude', {}, {}), null);
    assert.equal(api.nativeSessionExistsAsync('claude', { streamSessionId: 'id' }, { env: { XDG_DATA_HOME: '/ignored' } }), promise);
    api.nativeSessionExists('codex', { cliSessionId: 42 }, { dbPath: null, homeDir: '/chosen', fs: 'fake' });
    return trace;
  });
});
test('CLI tail read always closes an opened descriptor and retains the original error', async () => {
  await compare(async mode => {
    const trace = [], cause = Error('stat'); const api = fixture({ addon })[mode]('sessionPolicy');
    assert.throws(() => api.readTail({ openSync: () => 7, fstatSync() { throw cause; }, closeSync: fd => trace.push(fd) }, 'file', 20), e => e === cause);
    return trace;
  });
});
test('voice command options and failure output preserve original object identity', async () => {
  await compare(async mode => {
    const trace = [], cause = Error('process'), stdout = Buffer.from('out'), stderr = Buffer.from('err');
    const binding = { outbound: {}, runtimeSecurity: {} };
    const api = fixture({ addon, binding, dependencies: { 'node:child_process': { execFile(command, args, options, callback) { trace.push([command, args, options]); callback(cause, stdout, stderr); } } } })[mode]('qwenAudioInstaller');
    await assert.rejects(api.commandPromise('binary', ['a'], { timeout: 0, maxBuffer: undefined }), e => e === cause);
    assert.equal(cause.stdout, stdout); assert.equal(cause.stderr, stderr); return trace;
  });
});
test('voice download clears the idle guard synchronously when stream construction throws', async () => {
  await compare(async mode => {
    const trace = [], cause = Error('fromWeb'), old = { setTimeout, clearTimeout };
    global.setTimeout = () => ({ unref() { trace.push('unref'); } }); global.clearTimeout = () => trace.push('clear');
    try {
      const api = fixture({ addon, dependencies: { 'node:stream': { Readable: { fromWeb() { throw cause; } }, Transform: function () {} }, 'node:stream/promises': { pipeline() {} } } })[mode]('asrModelInstaller');
      const job = api.writeBody({}, '/part', false, () => {}, {}, 10); trace.push('returned'); await assert.rejects(job, error => error === cause); return trace;
    } finally { Object.assign(global, old); }
  });
});
test('tool body decoder retains split UTF-8 and ignores cancellation rejection at the cap', async () => {
  await compare(async mode => {
    const trace = [], chunks = [Uint8Array.of(0xe4), Uint8Array.of(0xbd, 0xa0)], reader = { async read() { return chunks.length ? { value: chunks.shift(), done: false } : { done: true }; }, cancel() { trace.push('cancel'); return Promise.reject(Error('cancel')); } };
    const api = fixture({ addon })[mode]('secretTools'); let count = 0;
    await api.readBody({ body: { getReader: () => reader } }, { push: value => trace.push(value), isCapped: () => ++count === 2 }); return trace;
  });
});
test('tool route synchronous execution failure runs catch and cleanup before returning', async () => {
  for (const streaming of [false, true]) await compare(async mode => {
    const trace = [], req = Object.assign(new EventEmitter(), { id: 'r', body: { arguments: {} }, get: () => 'cap' });
    const res = Object.assign(new EventEmitter(), { locals: {}, writableEnded: false, status(code) { trace.push(['status', code]); return this; }, json(body) { trace.push(['json', body]); return 'json'; }, setHeader(...args) { trace.push(args); }, write(text) { trace.push(['write', text]); return true; }, end() { trace.push('end'); return 'end'; } });
    let handler; const api = fixture({ addon })[mode]('routerToolHost');
    api.mountRoute({ post(_path, _parser, fn) { handler = fn; } }, null, {
      open: () => ({ runtime: { execute() { trace.push('execute'); throw Error('sync'); } }, tool: 'test', streaming }),
      failure() { trace.push('failure'); return { status: 500, body: { error: 'safe' } }; },
    });
    const job = handler(req, res); trace.push(['returned', req.listenerCount('aborted'), res.listenerCount('close')]); await job; return trace;
  });
});

test('voice router port preserves named callback and malformed transaction TypeErrors', async () => {
  for (const modeCase of ['clock', 'null-clock', 'get', 'null-draft', 'undefined-draft', 'set']) {
    await compare(async mode => {
      const project = fixture({ addon })[mode]('voiceRouter')[2];
      const now = modeCase === 'clock' ? 1 : modeCase === 'null-clock' ? null : () => 1;
      const draft = modeCase === 'null-draft' ? null : modeCase === 'undefined-draft' ? undefined : modeCase === 'set' ? { get() {} } : {};
      const ports = project(new Map(), () => {}, '/fixture', 'claude', now);
      try { ports.now(); ports.draftGet(draft, 'id'); ports.draftSet(draft, 'id', {}); }
      catch (error) { return [error.name, error.message]; }
      throw new Error('expected malformed callback to fail');
    });
  }
});

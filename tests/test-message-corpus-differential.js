'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const os = require('node:os');
const native = require('../src/native/binding').messageCorpus;
const legacy = require('./helpers/frozen-batch32/message-corpus');
// Both corpus implementations use the independent frozen store, so a store change
// cannot hide a corpus discrepancy. Existing integration tests use the native store.
const { createSearchIndex } = require('./helpers/frozen-batch32/index-store');

const say = (n, content = `检索正文编号 ${n}，每一条都需要保留自己的任务和时间。`) => ({
  id: `m${n}`, role: n % 2 ? 'user' : 'assistant', content, ts: 1000 + n, taskId: `t${n}`,
});

test('public API, UTF-16 slicing, coercion and message attribution match frozen corpus', () => {
  assert.deepEqual(Object.keys(native).sort(), Object.keys(legacy).sort());
  for (const key of Object.keys(legacy)) {
    if (typeof legacy[key] === 'function') assert.equal(native[key].length, legacy[key].length, key);
    else assert.deepEqual(native[key], legacy[key], key);
  }
  for (const value of [null, undefined, false, 0, 42, Symbol('正文'), {}, '好的', '分词器用哪个',
    ' '.repeat(400), 'x'.repeat(399) + '😀' + '\ud800'.repeat(500), '\uFEFF正文六个字符\u00a0',
    { toString: () => '自定义字符串转换的正文' }]) {
    assert.deepEqual(native.chunkText(value), legacy.chunkText(value));
    assert.equal(native.isSearchableSession(value), legacy.isSearchableSession(value));
  }
  for (const m of [null, false, [], {}, say(1), { ...say(2), taskId: 12.5 },
    { ...say(3), taskId: Infinity, ts: '2024-01-02T00:00:00Z' },
    { ...say(4), ts: -1 }, { ...say(5), ts: 'not a time' },
    { ...say(6), content: ['text'] }, { ...say(7), role: 'system' }]) {
    for (const key of ['messageText', 'messageTime', 'messageTaskId']) assert.equal(native[key](m), legacy[key](m));
  }
  const messages = [say(1, 'x'.repeat(1000)), say(2), say(3), say(4, 'x'.repeat(1000)), null];
  for (const opts of [{}, { updatedAt: 1234, dirId: 'dir-1' }]) {
    assert.deepEqual(native.sessionChunkRows('s', messages, opts), legacy.sessionChunkRows('s', messages, opts));
  }
});

function fixture(api, options = {}) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'message-corpus-diff-'));
  const index = createSearchIndex({ dbFile: ':memory:', logger: null });
  let clock = 100000;
  let stamp = 10000;
  let dirId = 'd1';
  let rootMissing = false;
  let failure = null;
  const trace = [];
  const history = {
    get root() { return root; },
    listSessionIds() { return rootMissing ? [] : fs.readdirSync(root).map(name => name.slice(0, -6)); },
    fileFor(id) { return path.join(root, `${id}.jsonl`); },
    read(id) {
      trace.push(['readWhole', id]);
      const text = fs.readFileSync(this.fileFor(id), 'utf8').replace(/^\uFEFF/, '');
      if (text.trimStart().startsWith('[')) return JSON.parse(text);
      return text.split('\n').flatMap(line => { try { return [JSON.parse(line)]; } catch { return []; } });
    },
  };
  const fsImpl = {
    ...fs,
    existsSync(p) { return p === root && rootMissing ? false : fs.existsSync(p); },
    openSync(...args) { trace.push(['open']); return fs.openSync(...args); },
    closeSync(...args) { trace.push(['close']); return fs.closeSync(...args); },
    readSync(fd, buffer, offset, length, position) {
      trace.push(['read', offset, length, position]);
      if (failure === 'read') throw new Error('injected read');
      return fs.readSync(fd, buffer, offset, length, position);
    },
  };
  const wrappedIndex = Object.fromEntries(Object.entries(index).map(([key, value]) => [key,
    typeof value === 'function' ? (...args) => {
      if (key === failure) throw new Error(`injected ${key}`);
      return value(...args);
    } : value]));
  const logger = { warn: s => trace.push(['warn', s]), log: s => trace.push(['log', s]) };
  const corpus = api.createMessageCorpus({ index: wrappedIndex, history, fsImpl, logger,
    now: () => clock, resolveDirId: () => dirId, blockBytes: 512, ...options });
  function write(id, messages, { raw, append = false } = {}) {
    const text = raw ?? messages.map(m => JSON.stringify(m)).join('\n') + '\n';
    if (append) fs.appendFileSync(history.fileFor(id), text); else fs.writeFileSync(history.fileFor(id), text);
    stamp += 10;
    fs.utimesSync(history.fileFor(id), stamp / 1000, stamp / 1000);
  }
  function snapshot() {
    const refs = index.listRefs('message');
    return { refs, hashes: refs.map(r => [r.refId, index.hashesBefore('message', r.refId, Number.MAX_SAFE_INTEGER)]),
      markers: ['message', 'message-tail'].map(scope => [scope, index.listMarkers(scope).sort().map(id => [id, index.readMarker(scope, id)])]),
      trace: trace.splice(0) };
  }
  return { corpus, index, history, trace, write, snapshot,
    move: dir => { dirId = dir; }, tick: delta => { clock += delta; },
    missing: () => { rootMissing = true; }, fail: value => { failure = value; },
    remove: id => fs.unlinkSync(history.fileFor(id)),
    cleanup: () => { index.close(); fs.rmSync(root, { recursive: true, force: true }); } };
}
function consume(generator) {
  let yields = 0;
  for (;;) { const step = generator.next(); if (step.done) return { yields, result: step.value }; yields++; }
}
function scenario(api) {
  const f = fixture(api);
  const results = [];
  const run = action => { results.push(action(), f.snapshot()); };
  try {
    const base = Array.from({ length: 30 }, (_, i) => say(i));
    f.write('s', base);
    run(() => consume(f.corpus.syncAllSteps()));
    run(() => f.corpus.syncSession('s'));
    f.move('d2'); run(() => f.corpus.syncSession('s'));
    f.move(''); run(() => f.corpus.syncSession('s', { force: true }));
    f.write('s', [say(31), base[0]], { append: true });
    run(() => consume(f.corpus.syncSessionSteps('s')));
    f.write('s', [...base, say(31), say(32, '最后一条替换成最终回答。')]);
    run(() => f.corpus.syncSession('s'));
    f.write('s', null, { raw: '{"id":"torn",', append: true });
    run(() => f.corpus.syncSession('s'));
    f.write('s', null, { raw: '"role":"user","content":"残缺的最后一行终于完整了。"}\n', append: true });
    run(() => f.corpus.syncSession('s'));
    f.tick(86400001); f.write('s', [say(1), say(2)]);
    run(() => f.corpus.syncSession('s'));
    f.write('array', null, { raw: '\uFEFF  ' + JSON.stringify([say(40)]) });
    run(() => f.corpus.syncSession('array'));
    f.write('empty', [{ role: 'system', content: '系统文本' }]);
    run(() => f.corpus.syncSession('empty'));
    run(() => f.corpus.syncSession('empty'));
    f.write('large', base);
    run(() => f.corpus.syncSession('large', { maxBytes: 20 }));
    run(() => f.corpus.syncSession('large', { quietMs: 1e12 }));
    run(() => f.corpus.syncSession('__gateway__'));
    f.remove('s'); f.remove('empty');
    run(() => f.corpus.prune());
    f.missing(); run(() => f.corpus.syncAll());
    run(() => f.corpus.syncAll({ force: true }));
    return results;
  } finally { f.cleanup(); }
}
test('stream blocks, resume digests, duplicates, rewrites, array fallback and pruning match frozen owner', () => {
  assert.deepEqual(scenario(native), scenario(legacy));
});

function errors(api) {
  const f = fixture(api);
  const results = [];
  try {
    f.write('a', Array.from({ length: 20 }, (_, i) => say(i)));
    f.write('b', [say(100)]);
    for (const failure of ['read', 'upsert', 'pruneRef', 'writeMarker']) {
      f.fail(failure);
      assert.throws(() => f.corpus.syncSession('a', { force: true }), new RegExp(`injected ${failure}`));
      results.push(f.snapshot());
      f.fail(null);
      results.push(f.corpus.syncSession('a', { force: true }), f.snapshot());
    }
    f.fail('read'); results.push(consume(f.corpus.syncAllSteps({ force: true })), f.snapshot());
    f.fail(null);
    const g = f.corpus.syncSessionSteps('a', { force: true });
    assert.equal(g[Symbol.iterator](), g);
    assert.equal(g.next().done, false);
    results.push(g.return('stopped'), g.next(), f.snapshot());
    const g2 = f.corpus.syncAllSteps({ force: true });
    g2.next();
    const sentinel = new Error('iterator throw');
    // yield* forwards throw into the session; the sweep catches that failure.
    results.push(g2.throw(sentinel), g2.next(), f.snapshot());
    const g3 = f.corpus.syncSessionSteps('a', { force: true });
    g3.next();
    assert.throws(() => g3.throw(sentinel), e => e === sentinel);
    results.push(g3.next(), f.snapshot());
    return results;
  } finally { f.cleanup(); }
}
test('partial writes, failure cleanup, sweep continuation and iterator cancellation match frozen owner', () => {
  assert.deepEqual(errors(native), errors(legacy));
});

test('whole-file injection, lazy execution and validation retain synchronous contracts', () => {
  for (const api of [legacy, native]) {
    assert.throws(() => api.createMessageCorpus(), TypeError);
    assert.throws(() => api.createMessageCorpus({ index: { upsert() {} } }), TypeError);
    const f = fixture(api, { fsImpl: { statSync: () => ({ mtimeMs: 20 }) } });
    try {
      f.write('s', [say(1)]);
      const g = f.corpus.syncSessionSteps('s');
      assert.deepEqual(f.trace, []);
      assert.equal(consume(g).result.sessionSkipped, false);
      assert.equal(f.trace.filter(x => x[0] === 'readWhole').length, 1);
      assert.equal(Object.isFrozen(f.corpus), true);
      assert.equal(f.corpus.syncSession('s').sessionSkipped, true);
      assert.throws(() => f.corpus.syncSessionSteps('s', null), TypeError);
    } finally { f.cleanup(); }
  }
});

test('production corpus is retired and the independent fixture does not import native business logic', () => {
  assert.equal(fs.existsSync(path.join(__dirname, '../src/search/message-corpus.js')), false);
  const binding = fs.readFileSync(path.join(__dirname, '../src/native/binding.js'), 'utf8');
  assert.match(binding, /messageCorpusApi/);
  assert.doesNotMatch(binding, /require\(['"]\.\.\/search\/message-corpus/);
  const rust = fs.readFileSync(path.join(__dirname, '../native/addon/src/message_corpus/stream.rs'), 'utf8');
  assert.match(rust, /fn digest/);
  assert.match(rust, /fn advance/);
  assert.match(rust, /hashesBefore/);
  const frozen = fs.readFileSync(path.join(__dirname, 'helpers/frozen-batch32/message-corpus.js'), 'utf8');
  assert.doesNotMatch(frozen, /native\/binding/);
  assert.match(frozen, /require\('\.\/index-store'\)/);
});

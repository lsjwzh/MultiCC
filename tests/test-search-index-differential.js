'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const native = require('../src/native/binding').searchIndex;
const legacy = require('./helpers/frozen-batch32/index-store');
const { databaseConstructor } = require('../src/native/binding').sqliteDriver;
const logger = { warn() {} };
const row = (refId, ord, text, extra = {}) => ({ scope: 'message', refId, ord, text, updatedAt: 100, ...extra });

test('index exports and UTF-16 presentation match the independent frozen owner', () => {
  assert.deepEqual(Object.keys(native).sort(), Object.keys(legacy).sort());
  for (const key of Object.keys(legacy)) {
    if (typeof legacy[key] === 'function') assert.equal(native[key].length, legacy[key].length, key);
    else assert.equal(native[key], legacy[key], key);
  }
  for (const value of ['', '缓存层 AIR.js', '索', '%_\\', 'İΣ😀\ud800', null, undefined, false, Symbol('词')]) {
    assert.deepEqual(native.highlightTerms(value), legacy.highlightTerms(value));
    assert.equal(native.escapeLike(value), legacy.escapeLike(value));
    for (const terms of [[], ['缓存', '缓存层'], ['i', 'σ', '😀', '\ud800'], ['', '%', '_']]) {
      assert.deepEqual(native.buildSnippet(value, terms), legacy.buildSnippet(value, terms));
    }
  }
  for (const value of ['cache 缓存\ud800', Buffer.from([0, 255, 123]), new Uint8Array([1, 2])]) {
    assert.equal(native.hashOf(value), legacy.hashOf(value));
  }
});

function exercise(api, dbFile) {
  const index = api.createSearchIndex({ dbFile, logger });
  assert.equal(index.available, true);
  assert.equal(Object.isFrozen(index), true);
  const result = [];
  const rows = [
    row('s1', 0, '缓存层 AIR.js 前缀😀与百分号 %_\\', { kind: 'user', dirId: 'd1', taskId: 't1', sourceMtime: 900 }),
    row('s1', 1, '缓存层缓存层，另一段正文', { kind: 'assistant', updatedAt: 200 }),
    row('s2', 0, '数据库全文检索与索引', { dirId: 'd2', taskId: 't2', updatedAt: 300 }),
    row('s3', 0, '，。！'), row('s4', 0, '   '),
  ];
  try {
    result.push(index.upsert(rows), index.upsert(rows));
    result.push(index.upsert([{ ...rows[0], taskId: 'moved', dirId: 'd3', updatedAt: 999 }]));
    result.push(index.listRefs('message'), index.hashesBefore('message', 's1', 2));
    for (const text of ['缓存层', '索', '%', '_', '\\', '，', 'AIR.JS', '', 'x'.repeat(201)]) {
      for (const filter of [{}, { kinds: ['user'] }, { refIds: ['s1'], excludeRefIds: ['s2'] },
        { dirId: 'd3', taskId: ' moved ' }, { limit: 0.5 }, { limit: Infinity }]) {
        result.push(index.search({ text, scope: 'message', ...filter }));
      }
    }
    index.writeMarker('message', 'empty_%', 100);
    index.writeMarker('message-tail', 'empty_%', '{"off":2}');
    result.push(index.readMarker('message', 'empty_%'), index.readMarker('message', 'absent'));
    result.push(index.listMarkers('message'), index.dropMarkers('message', ['empty_%', 'absent']));
    result.push(index.updateRefDirId('message', 's1', 'new-dir'));
    result.push(index.pruneRef('message', 's1', 0), index.removeRefs('message', ['s2', 's2']));
    result.push(index.upsert([row('s1', 0, '替换为完全不同的文本')]));
    result.push(index.search({ scope: 'message', text: '缓存' }), index.listRefs('message'));
    const stats = index.stats();
    result.push({ ...stats, dbFile: '<database>' });
    return result;
  } finally { index.close(); index.close(); }
}

test('mutations, markers, ranking, filters and persistent reopen match frozen behavior', () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'index-diff-'));
  try {
    assert.deepEqual(exercise(native, ':memory:'), exercise(legacy, ':memory:'));
    assert.deepEqual(exercise(native, path.join(dir, 'new.sqlite')), exercise(legacy, path.join(dir, 'old.sqlite')));
    const current = native.createSearchIndex({ dbFile: path.join(dir, 'new.sqlite'), logger });
    const previous = legacy.createSearchIndex({ dbFile: path.join(dir, 'old.sqlite'), logger });
    try {
      assert.deepEqual(current.search({ scope: 'message', text: '替换' }), previous.search({ scope: 'message', text: '替换' }));
      assert.deepEqual(current.listMarkers('message-tail'), previous.listMarkers('message-tail'));
    } finally { current.close(); previous.close(); }
  } finally { fs.rmSync(dir, { recursive: true, force: true }); }
});

test('validation and database write failures roll back chunks and postings together', () => {
  for (const api of [legacy, native]) {
    const Database = databaseConstructor();
    let db;
    function CapturedDatabase(...args) { return (db = new Database(...args)); }
    const index = api.createSearchIndex({ dbFile: ':memory:', Database: CapturedDatabase, probe: () => true, logger });
    try {
      assert.throws(() => index.upsert([row('a', 0, '全文检索'), { scope: 'message' }]), TypeError);
      assert.deepEqual(index.listRefs('message'), []);
      db.exec("CREATE TRIGGER reject_chunk BEFORE INSERT ON search_chunk WHEN NEW.ref_id = 'fail' BEGIN SELECT RAISE(ABORT, 'injected write failure'); END");
      assert.throws(() => index.upsert([row('a', 0, '全文检索'), row('fail', 0, '不能提交')]), /injected write failure/);
      assert.deepEqual(index.listRefs('message'), []);
      assert.deepEqual(index.search({ scope: 'message', text: '全文检索' }).results, []);
      index.upsert([row('a', 0, '全文检索'), row('b', 0, '全文检索第二段')]);
      db.exec("CREATE TRIGGER reject_delete BEFORE DELETE ON search_chunk WHEN OLD.ref_id = 'b' BEGIN SELECT RAISE(ABORT, 'injected delete failure'); END");
      assert.throws(() => index.removeRefs('message', ['a', 'b']), /injected delete failure/);
      assert.equal(index.search({ scope: 'message', text: '全文检索' }).results.length, 2);
    } finally { index.close(); }
  }
});

test('unavailable and constructor error boundaries preserve their synchronous shape', () => {
  for (const api of [legacy, native]) {
    assert.throws(() => api.createSearchIndex(), TypeError);
    const index = api.createSearchIndex({ dbFile: ':memory:', logger, probe: () => false });
    assert.equal(Object.isFrozen(index), true);
    assert.equal(index.available, false);
    assert.deepEqual(index.upsert(null), { inserted: 0, updated: 0, skipped: 0 });
    assert.deepEqual(index.search(null), { mode: 'unavailable', terms: [], results: [] });
    function BrokenDatabase() { throw new Error('open-injected'); }
    const broken = api.createSearchIndex({ dbFile: ':memory:', logger, Database: BrokenDatabase, probe: () => true });
    assert.equal(broken.reason, 'open_failed: open-injected');
    const sentinel = new Error('probe-injected');
    assert.throws(() => api.createSearchIndex({ dbFile: ':memory:', probe() { throw sentinel; } }), e => e === sentinel);
  }
});

test('schema signature rebuild and file permissions match the frozen owner', () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'index-schema-diff-'));
  const Database = databaseConstructor();
  try {
    for (const [name, api] of [['old', legacy], ['new', native]]) {
      const dbFile = path.join(dir, name + '.sqlite');
      let index = api.createSearchIndex({ dbFile, logger });
      index.upsert([row('a', 0, '旧的内容必须清除')]);
      index.writeMarker('message', 'empty', '123');
      index.close();
      const db = new Database(dbFile);
      db.prepare("UPDATE search_meta SET value = 'obsolete' WHERE key = 'signature'").all();
      db.close();
      const warnings = [];
      index = api.createSearchIndex({ dbFile, logger: { warn: value => warnings.push(value) } });
      try {
        assert.equal(index.available, true);
        assert.deepEqual(index.listRefs('message'), []);
        assert.deepEqual(index.listMarkers('message'), []);
        assert.equal(warnings.length, 1);
        assert.match(warnings[0], /search_index_rebuild/);
        if (process.platform !== 'win32') assert.equal(fs.statSync(dbFile).mode & 0o777, 0o600);
      } finally { index.close(); }
    }
  } finally { fs.rmSync(dir, { recursive: true, force: true }); }
});

test('FTS capability is probed once and a failing probe closes its connection', () => {
  const { getNative, searchTokenizer } = require('../src/native/binding');
  const freshNative = () => getNative().searchIndexApi({
    databaseConstructor, fs, path, crypto: require('node:crypto'), tokenizer: searchTokenizer,
  });
  const freshLegacy = () => {
    const file = require.resolve('./helpers/frozen-batch32/index-store');
    delete require.cache[file];
    return require(file);
  };
  for (const make of [freshLegacy, freshNative]) {
    const api = make();
    let opened = 0;
    let closed = 0;
    class NoFts {
      constructor() { opened++; }
      exec() { throw new Error('fts missing'); }
      close() { closed++; }
    }
    assert.equal(api.probeFts5(NoFts), false);
    assert.equal(api.probeFts5(databaseConstructor()), false);
    assert.equal(opened, 1);
    assert.equal(closed, 1);
  }
});

test('production index is owned by Rust and the old source is retired', () => {
  assert.equal(fs.existsSync(path.join(__dirname, '../src/search/index-store.js')), false);
  const binding = fs.readFileSync(path.join(__dirname, '../src/native/binding.js'), 'utf8');
  assert.match(binding, /searchIndexApi/);
  assert.doesNotMatch(binding, /require\(['"]\.\.\/search\/index-store/);
  const rust = fs.readFileSync(path.join(__dirname, '../native/addon/src/search_index/store.rs'), 'utf8');
  assert.match(rust, /INSERT INTO search_chunk/);
  assert.match(rust, /DELETE FROM search_fts/);
  const fixture = fs.readFileSync(path.join(__dirname, 'helpers/frozen-batch32/index-store.js'), 'utf8');
  assert.doesNotMatch(fixture, /native\/binding/);
});

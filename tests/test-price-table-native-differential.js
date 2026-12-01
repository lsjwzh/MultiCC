'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const crypto = require('node:crypto');
const native = require('../src/native/binding').priceTable;
const frozen = require('./helpers/frozen-batch35-platform/price-table');
const tick = () => new Promise(resolve => setImmediate(resolve));
function catalog(input = 2) {
  const models = Object.fromEntries(Array.from({ length: 60 }, (_, i) => ['model-' + i, {
    id: 'model-' + i, name: 'Model ' + i, cost: { input, output: 8, cache_read: 0 }, limit: { context: 200000 },
  }]));
  return { openai: { id: 'openai', name: 'OpenAI', models }, reseller: { models: { 'model-0': { cost: { input: 1, output: 2 } } } } };
}
function fixture(api, { blocked = false } = {}) {
  let now = 1800000000000, nextResponse, pending;
  const writes = [], fetches = [], warnings = [], reads = [];
  const files = new Map([
    ['/fixture/seed.json', { body: JSON.stringify(catalog()), mtime: now - 100000000 }],
  ]);
  const fileApi = {
    readFileSync(file) { reads.push(['read', file]); if (!files.has(file)) throw new Error('absent ' + file); return files.get(file).body; },
    statSync(file) { reads.push(['stat', file]); if (!files.has(file)) throw new Error('absent ' + file); return { mtimeMs: files.get(file).mtime, isFile: () => true }; },
    existsSync(file) { return files.has(file); },
    mkdirSync() { if (blocked) throw new Error('cache is read-only'); },
    writeFileSync(file, body) { writes.push(['write', file.replace(/\.tmp-.+$/, '.tmp'), body]); files.set(file, { body, mtime: now }); },
    renameSync(from, to) { writes.push(['rename', from.replace(/\.tmp-.+$/, '.tmp'), to]); files.set(to, files.get(from)); files.delete(from); },
  };
  const table = api.createPriceTable({ cacheDir: '/fixture/cache', seedPath: '/fixture/seed.json',
    opencodeCachePath: '/fixture/opencode.json', fsImpl: fileApi, now: function () { assert.equal(this, undefined); return now; },
    fetchImpl: (url, init) => { fetches.push({ url, headers: { ...init.headers }, abortable: !!init.signal }); return new Promise(resolve => { pending = () => resolve(nextResponse); }); },
    logger: { warn: message => warnings.push(message) },
  });
  return { table, files, writes, fetches, warnings, reads, advance: () => { now += 120000; },
    respond(value) { nextResponse = value; }, release() { pending(); } };
}
const response = (body, tag = 'W/"v1"', status = 200) => ({ status, ok: true,
  headers: { get: name => name === 'etag' ? tag : null }, text: async () => JSON.stringify(body) });

test('price oracle is immutable and the production owner has retired', () => {
  const source = path.join(__dirname, 'helpers/frozen-batch35-platform/price-table.js');
  assert.equal(crypto.createHash('sha256').update(fs.readFileSync(source)).digest('hex'), '5cdd7513142c5c8de04c5d7246623856c73a2e12eb3c22710bab4e0a46fc45db');
  assert.equal(fs.existsSync(path.join(__dirname, '../src/pricing/price-table.js')), false);
});

test('price helpers preserve numeric coercion and normalization edge cases', () => {
  for (const input of [null, undefined, '', 0, -1, Infinity, NaN, '0x10', ' 3.2 ', {}, 1n]) {
    for (const output of [undefined, null, 0, '4', -2]) assert.deepEqual(native.blendedPrice({ input, output }), frozen.blendedPrice({ input, output }));
  }
  for (const id of [null, '', 4, ' A/B/C:free[1m] ', 'vendor/x-20260101', 'vendor/x-2026-01-01', 'vendor-20260101/x', '\ud800', 'İ/Model']) {
    assert.deepEqual(native.normalizeModelId(id), frozen.normalizeModelId(id));
  }
});

test('creation defaults preserve getter evaluation order', () => {
  function exercise(api) {
    const trace = [];
    const options = new Proxy({ cacheDir: '/isolated', opencodeCachePath: '/isolated/open', seedPath: '/isolated/seed',
      refreshIntervalMs: 0, timeoutMs: -1, now: () => 1, logger: {} }, { get(target, key) { trace.push(key); return target[key]; } });
    const table = api.createPriceTable(options);
    return { trace, cacheFile: table.cacheFile, metaFile: table.metaFile, interval: table.refreshIntervalMs, frozen: Object.isFrozen(table) };
  }
  assert.deepEqual(exercise(native), exercise(frozen));
});

test('sync lookup, source reload and search ordering match the frozen owner', () => {
  function exercise(api) {
    const f = fixture(api);
    const first = f.table.lookup('openai/model-0');
    const hinted = f.table.lookup('model-0', { providerHint: 'reseller' });
    const search = f.table.search('model', { limit: 5 });
    f.files.set('/fixture/opencode.json', { body: JSON.stringify(catalog(7)), mtime: 1800000100000 });
    f.advance();
    const newer = f.table.lookup('model-1');
    return { first, hinted, search, newer, status: f.table.status(), reads: f.reads };
  }
  assert.deepEqual(exercise(native), exercise(frozen));
});

test('ETag, 304, force refresh and single-flight Promise identity match', async () => {
  async function exercise(api) {
    const f = fixture(api);
    const statuses = [];
    for (const [reply, force] of [[response(catalog(4)), false], [response(null, null, 304), false], [response(catalog(9), 'W/"v2"'), true]]) {
      f.respond(reply);
      const first = f.table.refresh({ force }), joined = f.table.refresh();
      assert.equal(first, joined);
      assert.equal(f.table.status().refreshing, true);
      f.release(); statuses.push(await first); f.advance();
    }
    return { statuses, fetches: f.fetches, writes: f.writes, lookup: f.table.lookup('model-1'), warnings: f.warnings };
  }
  assert.deepEqual(await exercise(native), await exercise(frozen));
});

test('cache write refusal retains new memory prices across stat reload checks', async () => {
  async function exercise(api) {
    const f = fixture(api, { blocked: true });
    f.respond(response(catalog(12)));
    const pending = f.table.refresh(); f.release();
    const after = await pending; f.advance();
    return { after, lookup: f.table.lookup('model-0'), warnings: f.warnings, status: f.table.status() };
  }
  assert.deepEqual(await exercise(native), await exercise(frozen));
});

test('malformed payload and thrown fetch preserve local answers and settle refreshing', async () => {
  async function exercise(api) {
    const f = fixture(api);
    const before = f.table.lookup('model-2');
    f.respond({ status: 200, ok: true, text: async () => '<not-json>' });
    const pending = f.table.refresh(); f.release(); const result = await pending;
    await tick();
    return { before, result, after: f.table.lookup('model-2'), warnings: f.warnings };
  }
  assert.deepEqual(await exercise(native), await exercise(frozen));
});

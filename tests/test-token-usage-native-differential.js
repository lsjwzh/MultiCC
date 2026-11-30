'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const legacy = require('./helpers/frozen-token-usage-batch27');
const native = require('../src/native/binding').tokenUsage;

function scenario(api, fail) {
  const files = new Map([['usage', JSON.stringify({ old: { inputTokens: '3', custom: [1] }, s: {
    inputTokens: 5, byProvider: { p: { outputTokens: 2, custom: 'keep' } },
  } })], ['daily', '{bad']]);
  const trace = [];
  const snapshot = { main: { inputTokens: 2, cacheRead: 1 }, sub: { inputTokens: 999 } };
  const record = { cli: 'codex', provider: 'preferred', model: 'model' };
  const histories = { zero: [{ usage: { input_tokens: '0', output_tokens: 0 } }],
    good: [{ usage: { input_tokens: 3, cache_read_input_tokens: 50, output_tokens: 4 } }],
    perTurn: [{ usage: { input_tokens: 3, output_tokens: 4 } }, { usage: { input_tokens: 5, output_tokens: 6 } }],
  };
  const apiObject = api.createTokenUsageRoutes({
    fs: { readFileSync(file) { trace.push(['read', file]); return files.get(file); } },
    atomicWriteJson(file, data) {
      trace.push(['write', file, JSON.parse(JSON.stringify(data))]);
      if (fail === file || fail === 'both') throw Object.assign(new Error('private path'), { code: file === 'usage' ? 'EACCES' : 'private/path' });
      files.set(file, JSON.stringify(data));
    },
    tokenUsageFile: 'usage', tokenDailyFile: 'daily',
    persistedSessions: new Map([['s', record], ['perTurn', { cli: 'codex-exp' }]]),
    readProviderWindows: () => ({ today: { p: { inputTokens: '2', extra: true } }, week: { p: { consumedInputTokens: '7' } } }),
    getProviderSummary: () => ({ name: 'provider' }), getEffectiveSessionModel: r => r.model,
    broadcast: (...a) => trace.push(['broadcast', ...a]),
    chatHistoryRepository: {
      listSessionIds() { if (fail === 'list') throw Object.assign(new Error('private'), { code: 'EIO' }); return ['__aux__', '__gateway__', 'old', 'broken', ...Object.keys(histories)]; },
      readStrict(id) { if (id === 'broken') throw new Error('private'); return histories[id]; },
    },
    roleTokenTracker: {
      accumulate(info) { trace.push(['accumulate', info]); return info.accept !== false; },
      accumulateObserved(info) { trace.push(['observed', info]); return info.accept !== false; },
      snapshot: id => id === 's' ? snapshot : null,
      reset: id => trace.push(['reset', id]), readLedger: () => ({}),
    },
    now: () => new Date(2026, 0, 2, 23, 59),
    logger: Object.fromEntries(['error', 'info', 'warn'].map(level => [level, (...a) => trace.push([level, ...a])])),
  });
  assert.equal(Object.isFrozen(apiObject), true);
  const results = [];
  for (const usage of [{}, { input_tokens: 2, output_tokens: 3, cache_read_input_tokens: 4 }, { input_tokens: 100000001 }, { input_tokens: 'bad', output_tokens: -1 }]) {
    results.push(apiObject.accumulateTokenUsage('s', usage, { providerId: 'p' }));
  }
  results.push(apiObject.accumulateTokenDaily('s', { output_tokens: 2 }));
  results.push(apiObject.getTokenUsage());
  results.push(apiObject.seedTokenUsageFromHistory(), apiObject.seedTokenUsageFromHistory());
  results.push(apiObject.providerTokenWindows('s', 'p'), apiObject.providerTokenWindows('old', 'unknown'), apiObject.providerTokenWindows('absent'));
  results.push(apiObject.broadcastProviderTokenStats('s', { providerId: 'p', routeAttemptId: 'attempt', turnId: 'turn' }));
  results.push(apiObject.broadcastRoleTokenStats('absent'));
  results.push(apiObject.recordRoleTokenUsage({ sessionId: 's' }), apiObject.recordUsageObserved({ sessionId: 's', accept: false }));
  results.push(apiObject.reconcileCodexRoleUsage('s', { input_tokens: 20, cached_input_tokens: 5, output_tokens: 4 }));
  results.push(apiObject.reconcileCodexRoleUsage('s', { input_tokens: 2, cache_read_input_tokens: 1 }));
  results.push(apiObject.resetRoleTokenUsage('s'));
  return { results, trace, files: [...files].map(([file, data]) => [file, data.startsWith('{bad') ? data : JSON.parse(data)]) };
}
for (const failure of [null, 'usage', 'daily', 'both', 'list']) {
  test('token usage frozen differential: ' + failure, () => {
    assert.deepEqual(scenario(native, failure), scenario(legacy, failure));
  });
}
test('token usage public normalization preserves malformed buckets, own fields, zeros and defaults', () => {
  for (const value of [undefined, null, false, [], 'text', {}, { inputTokens: '7', extra: 1 },
    { consumedInputTokens: 0, inputTokens: 9, breakdownKnown: false, cacheReadTokens: '2' },
    { freshInputTokens: undefined, outputTokens: -1, turnCount: '3' }]) {
    for (const method of ['aggregateBucket', 'normalizeUsageLedger', 'normalizeWindowBucket', 'usageComponents', 'consumedInput', 'eventTokenCount']) {
      assert.deepEqual(native[method](value), legacy[method](value), method);
    }
  }
  for (const value of [-0, 0, '0', '1e2', '1.0', '\ufeff0099\u3000', '0x10', Infinity, 9007199254740992]) {
    for (const max of [undefined, null, 0, 3, 3n, NaN]) assert.deepEqual(native.tokenCount(value, max), legacy.tokenCount(value, max));
  }
  for (const d of [new Date(2026, 0, 2), new Date(NaN)]) assert.equal(native.localDateKey(d), legacy.localDateKey(d));
  assert.deepEqual(native.EMPTY_ROLE_SNAPSHOT, legacy.EMPTY_ROLE_SNAPSHOT);
  assert.ok(Object.isFrozen(native.EMPTY_ROLE_SNAPSHOT.subByProvider));
  for (const value of [undefined, null, false, {}, { fs: {} }]) {
    const error = api => { try { api.createTokenUsageRoutes(value); } catch (e) { return [e.constructor.name, e.message]; } };
    assert.deepEqual(error(native), error(legacy));
  }
});

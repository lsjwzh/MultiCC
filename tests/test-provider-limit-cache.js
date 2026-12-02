'use strict';

// Stub the shared outbound transport: no test can accidentally use live credentials.
let testFetch = async () => { throw new Error('unexpected outbound request'); };
require('node:test').mock.method(require('../src/native/binding').outbound, 'outboundFetch',
  (...args) => testFetch(...args));
// Tests for the SQLite-backed provider-limit cache and its recorder
// (src/quota/provider-limit-cache.js + src/quota/limit-cache-recorder.js).
//
// Covers the dispatch requirements:
//   - real SQLite table keyed on (app_type, provider_id), schema + meta version
//   - idempotent upsert on a composite primary key
//   - structured window/balance summaries + compact bar text survive a restart
//   - a failed fetch never overwrites the last good data (preserve-on-failure)
//   - provider deletion prunes orphaned cache entries
//   - one-time idempotent JSON → SQLite migration; SQLite becomes the sole
//     authority and the legacy JSON is archived (never deleted, never re-written)
//   - schema-version mismatch fails closed
//   - no credentials ever reach the persisted database

const fs = require('fs');
const assert = require('node:assert/strict');
const os = require('os');
const path = require('path');
const {
  createProviderLimitCache,
  STALE_MS_DEFAULT,
  DATABASE_SCHEMA_VERSION,
} = require('./helpers/legacy-provider-limit-cache');
const {
  createLimitRecorder, PROVIDER_FAILURE_COOLDOWN_MS, AUTH_REVOKED_BLOCKED_UNTIL_MS,
} = require('../src/native/binding').limitRecorder;
const { compactBarText } = require('../src/native/binding').getQuotaBarView();
const { writeJsonAtomic } = require('../src/native/binding').stateStore;

let pass = 0, fail = 0;
function ok(cond, name) {
  if (cond) { pass++; console.log('✅', name); }
  else { fail++; console.log('❌', name); }
}
function tmpDir(label) {
  return fs.mkdtempSync(path.join(os.tmpdir(), `multicc-limit-cache-${label}-`));
}
function tmpDb(label) {
  return path.join(tmpDir(label), 'provider-limit-cache.db');
}

// Deterministic clock for reproducible freshness/stale assertions.
function fixedClock(startMs) {
  let t = startMs;
  return { now: () => t, advance: (ms) => { t += ms; } };
}

// A minimal providers facade the recorder can talk to.
function stubProviders({ appTypeForCli = () => 'claude', list = [], targets = {} } = {}) {
  return {
    appTypeForCli,
    getProvider(_appType, id) { return list.find(provider => provider.id === id) || null; },
    listProviders(appType) {
      return list.filter(p => !appType || p.appType === appType);
    },
    getProviderLimitTarget(appType, id) {
      return targets[`${appType}:${id}`] || null;
    },
  };
}

function fakeSessions(records) {
  const m = new Map();
  for (const [name, rec] of Object.entries(records)) m.set(name, rec);
  return m;
}

// ── compactBarText ──────────────────────────────────────────────────────────

function testCompactBarText() {
  const cases = [
    ['5h 20% 1.2h · 1wk 50% 3d 5h', '5h 20% 1.2h · 1wk 50% 3d 5h'],
    ['5h 20% {cd:12345} · 1wk 50% 3d 5h · {ago:999} · ⟳ 刷新', '5h 20% · 1wk 50% 3d 5h'],
    ['5h - · 1wk 75% 3d · {ago:123} · ⟳ 刷新', '5h - · 1wk 75% 3d'],
    ['⟳ 刷新', ''],
    ['', ''],
    [null, ''],
    ['¥1.23 · 余额不足', '¥1.23 · 余额不足'],
  ];
  for (const [input, expected] of cases) {
    const got = compactBarText(input);
    ok(got === expected, `compactBarText(${JSON.stringify(input)}) → ${JSON.stringify(got)}`);
  }
}

// ── SQLite schema: real table, composite PK, meta schema version ─────────────

function testSqliteSchema() {
  const file = tmpDb('schema');
  const clock = fixedClock(1_700_000_000_000);
  const cache = createProviderLimitCache({ file, now: clock.now });
  cache.record('claude', 'p-1', { kind: 'window', summaryText: '5h 80%' });
  cache.close();

  const Database = require('better-sqlite3');
  const db = new Database(file, { readonly: true });
  try {
    const version = JSON.parse(
      db.prepare("SELECT value_json FROM provider_limit_meta WHERE key = 'databaseSchemaVersion'").get().value_json,
    );
    ok(version === DATABASE_SCHEMA_VERSION, `meta databaseSchemaVersion = ${DATABASE_SCHEMA_VERSION}`);
    ok(db.prepare('PRAGMA journal_mode').get().journal_mode === 'wal', 'WAL journal mode persisted');

    const cols = db.prepare('PRAGMA table_info(provider_limit_cache)').all().map(r => r.name);
    for (const expect of ['app_type', 'provider_id', 'summary_json', 'summary_text', 'bar_text', 'fetched_at', 'updated_at', 'last_error', 'last_error_at']) {
      ok(cols.includes(expect), `table has column ${expect}`);
    }
    // Composite primary key → uniqueness by (app_type, provider_id).
    const pks = db.prepare('PRAGMA table_info(provider_limit_cache)').all()
      .filter(r => r.pk > 0).map(r => r.name).sort();
    ok(pks.join(',') === 'app_type,provider_id', `composite PK is (app_type, provider_id), got [${pks}]`);
    const rows = db.prepare('SELECT count(*) AS n FROM provider_limit_cache').get().n;
    ok(rows === 1, 'record writes exactly one row');
  } finally {
    db.close();
  }
}

// ── store: success upsert / failure preserve / restart / prune / no secrets ─

function testStore() {
  const file = tmpDb('store');
  const clock = fixedClock(1_700_000_000_000);
  const cache = createProviderLimitCache({ file, now: clock.now });

  // 1. success upsert (window)
  const w1 = cache.record('claude', 'p-1', {
    kind: 'window',
    summary: { kind: 'window', provider: 'glm', status: 'allowed', usedPercentage: 20, resetsAtMs: 12345, observedAtMs: 1_700_000_000_000 },
    summaryText: '5h 80% 1.2h',
    barText: '5h 80% {cd:12345}',
    fetchedAt: 1_700_000_000_000,
  });
  ok(w1.status === 'ok' && w1.summaryText === '5h 80% 1.2h', 'success upsert returns ok entry');
  ok(cache.get('claude', 'p-1').kind === 'window', 'get returns the window entry');
  ok(cache.key('claude', 'p-1') === 'claude:p-1', 'key is appType:providerId');

  // 2. idempotent re-record (same identity) updates in place, no duplicate keys
  cache.record('claude', 'p-1', { kind: 'window', summary: w1.summary, summaryText: '5h 70% 1.0h', fetchedAt: 1_700_000_060_000 });
  ok(Object.keys(cache.snapshot().entries).length === 1, 're-record is an upsert (single key)');
  ok(cache.get('claude', 'p-1').summaryText === '5h 70% 1.0h', 're-record overwrites the summary text');

  // 3. failed fetch preserves last good value, stamps diagnostics only
  clock.advance(10_000);
  const failEntry = cache.recordFailure('claude', 'p-1', { error: 'fetch_failed', code: 'ENETUNREACH' });
  ok(failEntry.summaryText === '5h 70% 1.0h', 'failure keeps the previous summary text');
  ok(failEntry.status === 'ok', 'failure keeps status ok (last good data still valid)');
  ok(failEntry.lastError === 'fetch_failed' && failEntry.lastErrorCode === 'ENETUNREACH', 'failure records diagnostic lastError');
  ok(failEntry.lastErrorAt != null, 'failure records lastErrorAt');

  // 4. restart recovery — a fresh cache instance on the same file sees the data
  const cache2 = createProviderLimitCache({ file, now: clock.now });
  const revived = cache2.get('claude', 'p-1');
  ok(revived && revived.summaryText === '5h 70% 1.0h', 'restart recovers the persisted summary');
  ok(revived && revived.lastError === 'fetch_failed', 'restart recovers the failure diagnostic');
  ok(revived && revived.kind === 'window', 'restart recovers the structured kind');
  ok(revived && revived.summary && revived.summary.usedPercentage === 20, 'restart recovers the structured summary fields');

  // 5. prune drops orphan entries (deleted/renamed provider)
  cache.record('codex', 'p-gone', { kind: 'balance', summaryText: '¥2.00', summary: { kind: 'balance', available: true } });
  const live = new Set([cache.key('claude', 'p-1')]);
  const removed = cache.prune(live);
  ok(removed === 1, 'prune removes the orphan');
  ok(cache.get('codex', 'p-gone') === null, 'orphan is gone after prune');
  ok(cache.get('claude', 'p-1') !== null, 'live entry survives prune');

  // 6. no credentials anywhere on disk (close first so WAL is checkpointed)
  cache.close();
  cache2.close();
  const raw = fs.readFileSync(file, 'utf8');
  const lower = raw.toLowerCase();
  ok(!/token/.test(lower), 'persisted database contains no "token"');
  ok(!/apikey/.test(lower) && !/api_key/.test(lower), 'persisted database contains no api key');
  ok(!/anthopic_auth|anthropic_auth/.test(lower), 'persisted database contains no auth env keys');
}

// ── recorder: session DTOs / provider results / vendor routes / claude ──────

function testRecorder() {
  const file = tmpDb('recorder');
  const clock = fixedClock(1_700_000_000_000);
  const cache = createProviderLimitCache({ file, now: clock.now });

  const glmTarget = { providerId: 'p-glm', appType: 'claude', host: 'open.bigmodel.cn', apiKey: 'sk-secret', strategy: 'glm-monitor' };
  const deepseekTarget = { providerId: 'p-ds', appType: 'claude', host: 'api.deepseek.com', apiKey: 'sk-secret', strategy: 'deepseek-balance' };
  const providers = stubProviders({
    appTypeForCli: () => 'claude',
    list: [
      { id: 'p-glm', appType: 'claude', name: 'GLM', baseUrl: 'https://open.bigmodel.cn/api/paas/v4' },
      { id: 'p-ds', appType: 'claude', name: 'DeepSeek', baseUrl: 'https://api.deepseek.com/v1' },
    ],
    targets: { 'claude:p-glm': glmTarget, 'claude:p-ds': deepseekTarget },
  });
  const sessions = fakeSessions({
    s1: { cli: 'claude', provider: 'p-glm' },
    s2: { cli: 'claude', provider: 'p-ds' },
  });
  const recorder = createLimitRecorder({ cache, persistedSessions: sessions, providers, now: clock.now });

  // window DTO from the poller → structured window summary + compact text
  const w = recorder.recordSession('s1', { kind: 'window', rateLimitType: 'five_hour', status: 'allowed', utilization: 0.2, resetsAt: 1_700_000_360_000, provider: 'glm' });
  ok(w && w.kind === 'window', 'recordSession(window) records a window entry');
  ok(w.summaryText === '5h 80%', 'window DTO renders a compact segment text');
  ok(w.summary.usedPercentage === 20 && w.summary.provider === 'glm', 'window DTO stores normalized structured fields');

  // balance DTO → structured balance + ¥ text
  const b = recorder.recordSession('s2', { kind: 'balance', available: true, total: 12.5, currency: 'CNY' });
  ok(b && b.kind === 'balance', 'recordSession(balance) records a balance entry');
  ok(b.summaryText === '¥12.50', 'balance DTO renders ¥ compact text');
  ok(b.summary.total === 12.5 && b.summary.available === true, 'balance DTO stores normalized structured fields');

  const exact = recorder.recordSession('s2', {
    kind: 'window', rateLimitType: 'five_hour', status: 'rejected', utilization: 0.9,
    resetsAt: 1_700_000_360_000, provider: 'glm',
  }, 'p-glm');
  ok(exact && cache.get('claude', 'p-glm').summary.status === 'rejected',
    'an explicit proxy provider wins over a session preference that has already changed');

  // provider-balance runtime result → same recorder path
  const viaProvider = recorder.recordProvider('claude', 'p-glm', { ok: true, providerId: 'p-glm', dto: { kind: 'window', rateLimitType: 'five_hour', status: 'rejected', utilization: 1.0, resetsAt: 1_700_000_360_000, provider: 'glm' } });
  ok(viaProvider && viaProvider.summary.status === 'rejected' && viaProvider.summaryText === '5h 0%', 'recordProvider(ok) records the DTO summary');

  // provider-balance failure → diagnostics, no data overwrite
  const before = cache.get('claude', 'p-glm').summaryText;
  recorder.recordProvider('claude', 'p-glm', { ok: false, reason: 'fetch_failed' });
  const after = cache.get('claude', 'p-glm');
  ok(after.summaryText === before && after.lastError === 'fetch_failed', 'provider failure preserves data and stamps error');

  // vendor route: zhipu host match → records against every provider on that host
  const zhipuResult = { status: 'ok', fetchedAt: 1_700_000_000_000, sites: [{ host: 'open.bigmodel.cn', site: 'bigmodel', ok: true, usedPercent: 40, weeklyUsedPercent: 55, resetsAt: 1_700_000_360_000 }] };
  const n = recorder.recordVendor({ kind: 'zhipu', result: zhipuResult, host: 'open.bigmodel.cn' });
  ok(n >= 1, 'recordVendor(zhipu) records for the host-matched provider');
  const zv = cache.get('claude', 'p-glm');
  ok(zv && zv.kind === 'zhipu' && zv.summaryText.length > 0, 'zhipu vendor summary text stored');

  // vendor route failure without session → no record at all (preserve contract)
  recorder.recordVendor({ kind: 'zhipu', result: { status: 'unavailable', error: 'boom' }, host: 'open.bigmodel.cn' });
  ok(cache.get('claude', 'p-glm').summaryText === zv.summaryText, 'vendor failure with no session never overwrites');

  // claude usage-page scrape
  const claudeResult = { status: 'ok', fetchedAt: 1_700_000_000_000, summary: [{ window: '5h', usedPercent: 30 }, { window: '1wk', usedPercent: 60 }] };
  const c = recorder.recordClaude('s1', claudeResult, '5h 70% {cd:1} · 1wk 40% 3d · ⟳ 刷新');
  ok(c && c.kind === 'claude', 'recordClaude records a claude entry');
  ok(c.summaryText === '5h 70% · 1wk 40% 3d', 'claude compact text strips placeholders and refresh action');
  ok(c.summary.windows.length === 2, 'claude structured windows stored');

  // host/baseUrl matchers
  ok(recorder.resolveByHost('open.bigmodel.cn').some(m => m.providerId === 'p-glm'), 'resolveByHost finds the glm provider');
  ok(recorder.resolveByBaseUrl('https://open.bigmodel.cn/api/paas/v4').some(m => m.providerId === 'p-glm'), 'resolveByBaseUrl finds by baseUrl');
  ok(recorder.resolveByBaseUrl('https://open.bigmodel.cn/api/paas/v4/chat/completions').some(m => m.providerId === 'p-glm'), 'resolveByBaseUrl matches by host + path prefix');
  ok(recorder.resolveByHost('unrelated.example.com').length === 0, 'unknown host matches nothing');

  const cooldown = recorder.recordProviderFailure({
    sessionId: 's2', providerId: 'p-glm', category: 'rate_limit', httpStatus: 429,
  });
  ok(cooldown && cooldown.kind === 'availability'
    && cooldown.summary.blockedUntilMs === clock.now() + 5 * 60_000,
  'provider failure records a bounded availability cooldown');

  // Revocation is repaired by a human logging in, not by a window rolling over,
  // so it cannot be a timed cooldown: Auto would re-select the dead credential
  // the moment the timer lapsed. The park is held until the credential is
  // re-established (see testRevokedParkAndRelease).
  const parked = recorder.recordProviderFailure({ providerId: 'p-ds', category: 'authentication_permission' });
  ok(parked && parked.summary.kind === 'availability'
    && parked.summary.category === 'authentication_permission'
    && parked.summary.revoked === true
    && parked.summary.blockedUntilMs === AUTH_REVOKED_BLOCKED_UNTIL_MS,
  'a revoked credential parks the provider permanently, and says why');
  ok(AUTH_REVOKED_BLOCKED_UNTIL_MS > PROVIDER_FAILURE_COOLDOWN_MS,
  'revocation outlasts a self-clearing rate limit');

  cache.close();
  const reopened = createProviderLimitCache({ file, now: clock.now });
  const persistedCooldown = reopened.get('claude', 'p-glm');
  ok(persistedCooldown?.summary?.kind === 'availability'
    && persistedCooldown.summary.httpStatus === 429,
  'provider availability cooldown survives a cache restart');
  reopened.close();
}

// ── revocation is a state, not a timer ──────────────────────────────────────

// The blind spot this closes: the credential file looks locally healthy — the
// access token still has hours on it — while the server has killed the token
// family. Nothing inside multicc can repair that, so the only correct reaction
// is to keep the account out of Auto's pool until a human logs in again.
function testRevokedParkAndRelease() {
  const { limitState } = require('../src/native/binding').getAutoProviderPolicy();
  const file = tmpDb('revoked');
  const clock = fixedClock(1_700_000_000_000);
  const cache = createProviderLimitCache({ file, now: clock.now });
  // `catalog` is live: the end-to-end case below adds the account's provider
  // to it after the store mints the account id.
  const catalog = [
    { id: 'p-ds', appType: 'claude', name: 'Claude 官方 · a' },
    { id: 'p-glm', appType: 'claude', name: 'GLM' },
  ];
  const recorder = createLimitRecorder({
    cache,
    persistedSessions: fakeSessions({}),
    providers: stubProviders({ list: catalog }),
  });

  recorder.recordProviderFailure({ providerId: 'p-ds', category: 'authentication_permission', httpStatus: 401 });
  const parked = cache.get('claude', 'p-ds');
  ok(limitState(parked, { now: clock.now() }).reason === 'provider_credential_revoked',
    'a revoked account leaves the pool with a reason that names the cause');

  // A year later, and with the timestamp tampered into the past: still out. The
  // flag is what Auto reads, so the park cannot lapse or be clocked away.
  ok(limitState(parked, { now: clock.now() + 365 * 24 * 3600_000 }).state === 'exhausted',
    'a revoked park does not lapse on its own');
  const backdated = { ...parked, summary: { ...parked.summary, blockedUntilMs: clock.now() - 1 } };
  ok(limitState(backdated, { now: clock.now() }).state === 'exhausted',
    'the revoked flag outranks the timestamp');

  // A re-login writes a working credential; that write is what lifts the park.
  const released = recorder.releaseProviderFailure({ providerId: 'p-ds' });
  ok(released && released.summary.revoked !== true, 'a re-established credential lifts the park');
  ok(limitState(cache.get('claude', 'p-ds'), { now: clock.now() }).state !== 'exhausted',
    'the account is selectable again the moment its login succeeds');

  // A session may pin the bare official alias ("claude-official") instead of a
  // per-account id, and the alias follows whichever account is the default at
  // spawn time. Auto's candidate pool is keyed on the concrete account id, so a
  // park recorded against the alias is read back by nobody — the dead account
  // stays eligible and keeps being re-selected. The alias must resolve to the
  // account it currently means before the failure is recorded.
  catalog.push({
    id: 'claude-official', appType: 'claude', name: 'Claude 官方 · b',
    activeAccountId: 'cb120a4b1e0ca3c2',
  });
  recorder.recordProviderFailure({ providerId: 'claude-official', category: 'authentication_permission', httpStatus: 401 });
  const concrete = cache.get('claude', 'claude-official-cb120a4b1e0ca3c2');
  ok(concrete && concrete.summary && concrete.summary.revoked === true,
    'a bare official alias parks the concrete account Auto actually pools on');
  ok(limitState(concrete, { now: clock.now() }).reason === 'provider_credential_revoked',
    'and that parked account is what Auto reads as revoked');
  ok(cache.get('claude', 'claude-official') === null,
    'the alias itself is never parked, since nothing reads it');

  // The other direction: an ordinary 429 must keep its bounded cooldown, so a
  // healthy account's stream of refreshes can never release a real rate limit.
  recorder.recordProviderFailure({ providerId: 'p-glm', category: 'rate_limit', httpStatus: 429 });
  ok(recorder.releaseProviderFailure({ providerId: 'p-glm' }) === null,
    'a refresh never lifts a cooldown that is not a revocation');
  ok(limitState(cache.get('claude', 'p-glm'), { now: clock.now() }).state === 'exhausted',
    'the 429 is still holding');

  ok(recorder.releaseProviderFailure({ providerId: 'no-such-provider' }) === null,
    'an unknown provider is not an error');
  ok(recorder.releaseProviderFailure({}) === null, 'a missing provider id is not an error');

  // End to end, the way server.js wires it: the official-account store's write
  // hook is the release signal. Pinned here because the two halves live in
  // different modules — a rename on either side would otherwise leave the
  // account parked forever with every unit test still green.
  const { createOfficialAccountStore } = require('../src/native/binding').officialAccounts;
  const binding = require('../src/native/binding');
  const officialCatalog = binding.officialCatalog;
  const { accountProviderId } = officialCatalog;
  const store = createOfficialAccountStore({
    root: tmpDir('hook'),
    onCredentialWritten: binding.getNative().hostClaudeCredentialWritten({ catalog: officialCatalog, limitRecorder: recorder }),
  });
  const account = store.createClaudeAccount({ label: '被吊销' });
  const accountId = accountProviderId('claude', account.id);
  catalog.push({ id: accountId, appType: 'claude', name: 'Claude 官方 · 被吊销' });
  recorder.recordProviderFailure({ providerId: accountId, category: 'authentication_permission', httpStatus: 401 });
  ok(limitState(cache.get('claude', accountId), { now: clock.now() }).state === 'exhausted',
    'the revoked account is out of the pool');
  store.writeClaudeCredential(account.id, { access_token: 'at-new', refresh_token: 'rt-new' });
  ok(limitState(cache.get('claude', accountId), { now: clock.now() }).state !== 'exhausted',
    'the login write hook puts the account back into the pool');
  cache.close();
}

// ── stale/freshness projection ──────────────────────────────────────────────

function testStale() {
  const file = tmpDb('stale');
  const clock = fixedClock(1_700_000_000_000);
  const cache = createProviderLimitCache({ file, now: clock.now });
  cache.record('claude', 'p-a', { kind: 'window', summaryText: '5h 80%', fetchedAt: clock.now() });
  const staleAfterMs = STALE_MS_DEFAULT;
  ok(cache.get('claude', 'p-a').fetchedAt != null, 'entry carries fetchedAt');
  ok(staleAfterMs === 10 * 60 * 1000, 'default stale window is 10 minutes');
  cache.close();
}

// ── JSON → SQLite migration ─────────────────────────────────────────────────

function writeLegacyJson(file, entries, updatedAt) {
  writeJsonAtomic(file, { entries, updatedAt }, { kind: 'provider-limit-cache', schemaVersion: 1 });
}

function testMigration() {
  const dir = tmpDir('migrate');
  const db = path.join(dir, 'provider-limit-cache.db');
  const legacy = path.join(dir, 'provider-limit-cache.json');
  const clock = fixedClock(1_700_000_000_000);

  // Legacy file written by the previous JSON-backed implementation.
  writeLegacyJson(legacy, {
    'claude:p-1': {
      appType: 'claude', providerId: 'p-1', kind: 'window', status: 'ok',
      summary: { kind: 'window', provider: 'glm', usedPercentage: 20, resetsAtMs: 12345, observedAtMs: 1_700_000_000_000 },
      summaryText: '5h 80%', barText: '5h 80% {cd:1}', fetchedAt: 1_700_000_000_000,
      updatedAt: 1_700_000_000_000, lastError: null, lastErrorAt: null,
    },
    'codex:p-2': {
      appType: 'codex', providerId: 'p-2', kind: 'balance', status: 'ok',
      summary: { kind: 'balance', available: true, total: 12.5, currency: 'CNY' },
      summaryText: '¥12.50', barText: null, fetchedAt: 1_700_000_000_000,
      updatedAt: 1_700_000_000_000, lastError: null, lastErrorAt: null,
    },
  }, 1_700_000_000_000);

  const cache = createProviderLimitCache({ file: db, legacyJsonFile: legacy, now: clock.now });
  ok(cache.migration.migrated === true, 'migration reports migrated:true');
  ok(cache.migration.legacyEntryCount === 2, 'migration imports all legacy entries');
  ok(cache.migration.created === true, 'migration reports the DB was created');

  const e1 = cache.get('claude', 'p-1');
  const e2 = cache.get('codex', 'p-2');
  ok(e1 && e1.summaryText === '5h 80%' && e1.summary.usedPercentage === 20, 'migrated window entry intact');
  ok(e2 && e2.summaryText === '¥12.50' && e2.summary.currency === 'CNY', 'migrated balance entry intact');
  ok(e1.updatedAt === 1_700_000_000_000, 'migrated entry keeps updatedAt');

  // Legacy JSON is archived (kept, never deleted), never re-written.
  ok(!fs.existsSync(legacy), 'legacy JSON removed from its live path');
  ok(fs.existsSync(cache.migration.archivedJsonFile), 'legacy JSON archived to *.migrated');
  ok(cache.migration.archivedJsonFile.endsWith('.migrated'), 'archive name is provider-limit-cache.json.migrated');

  // Runtime no longer treats JSON as authority: a record only touches the DB,
  // the JSON path stays absent, and a fresh instance reads the updated row.
  cache.record('claude', 'p-1', { kind: 'window', summaryText: '5h 50%', fetchedAt: 1_700_000_060_000 });
  ok(!fs.existsSync(legacy), 'recording does not recreate the JSON file');
  cache.close();

  const cache2 = createProviderLimitCache({ file: db, legacyJsonFile: legacy, now: clock.now });
  ok(cache2.migration.migrated === false, 're-open with archived JSON is not a re-migration');
  ok(cache2.get('claude', 'p-1').summaryText === '5h 50%', 'fresh instance reads the DB (JSON is not authoritative)');
  cache2.close();

  // Migration is idempotent even if the JSON reappears (crash window): a
  // re-created legacy JSON fills only gaps (INSERT OR IGNORE), then archives.
  writeLegacyJson(legacy, {
    'codex:p-2': {
      appType: 'codex', providerId: 'p-2', kind: 'balance', status: 'ok',
      summary: { kind: 'balance', available: true, total: 12.5, currency: 'CNY' },
      summaryText: '¥12.50 (old)', barText: null, fetchedAt: 1_700_000_000_000,
      updatedAt: 1_700_000_000_000, lastError: null, lastErrorAt: null,
    },
  }, 1_700_000_000_000);
  const cache3 = createProviderLimitCache({ file: db, legacyJsonFile: legacy, now: clock.now });
  ok(cache3.migration.migrated === true, 'reappeared legacy JSON triggers catch-up');
  ok(cache3.get('codex', 'p-2').summaryText === '¥12.50', 'catch-up never overwrites newer DB rows (gap-fill only)');
  ok(cache3.get('claude', 'p-1').summaryText === '5h 50%', 'existing rows untouched by catch-up');
  ok(!fs.existsSync(legacy), 'reappeared legacy JSON archived again');
  cache3.close();
}

// ── schema guard: unsupported version fails closed ──────────────────────────

function testSchemaGuard() {
  const file = tmpDb('guard');
  const cache = createProviderLimitCache({ file });
  cache.record('claude', 'p-1', { kind: 'window', summaryText: '5h 80%' });
  cache.close();

  const Database = require('better-sqlite3');
  const db = new Database(file);
  db.prepare("UPDATE provider_limit_meta SET value_json = ? WHERE key = 'databaseSchemaVersion'").run(JSON.stringify(99));
  db.close();

  let threw = false;
  try {
    const reopened = createProviderLimitCache({ file });
    reopened.close();
  } catch (e) {
    threw = /unsupported schema version/.test(String(e.message));
  }
  ok(threw, 'opening a DB with an unsupported schema version fails closed');
}

// ── a second window and the 429 → quota re-read hand-off ────────────────────

function testWeeklyWindowAndRejectionRefresh() {
  const { limitState } = require('../src/native/binding').getAutoProviderPolicy();
  const file = tmpDb('weekly');
  const clock = fixedClock(1_700_000_000_000);
  const cache = createProviderLimitCache({ file, now: clock.now });
  const providers = stubProviders({
    list: [{ id: 'p-glm', appType: 'claude', name: 'GLM', baseUrl: 'https://open.bigmodel.cn/api/anthropic' }],
  });
  const sessions = fakeSessions({ s1: { cli: 'claude', provider: 'p-glm' } });
  const recorder = createLimitRecorder({ cache, persistedSessions: sessions, providers, now: clock.now });

  // GLM: the 5h window is empty but the weekly one is spent until its reset.
  const weeklyReset = clock.now() + 36 * 3600_000;
  const entry = recorder.recordSession('s1', {
    kind: 'window', provider: 'glm', rateLimitType: 'five_hour', status: 'allowed',
    utilization: 0, resetsAt: null, weeklyUtilization: 1, weeklyResetsAt: weeklyReset,
  });
  ok(Array.isArray(entry.summary.windows) && entry.summary.windows.length === 2
    && entry.summary.windows[1].usedPercent === 100 && entry.summary.windows[1].resetMs === weeklyReset,
  'a GLM reading keeps its weekly window next to the 5h one');
  const stored = cache.get('claude', 'p-glm');
  ok(limitState(stored, { now: clock.now() }).state === 'exhausted',
    'a full weekly window makes the line exhausted although 5h is empty');
  ok(limitState(stored, { now: clock.now() + 3600_000, staleAfterMs: 600_000 }).state === 'exhausted',
    'an aged reading still blocks until the reset it published');
  ok(limitState(stored, { now: weeklyReset + 1, staleAfterMs: 600_000 }).state === 'stale',
    'after the published reset the aged reading no longer blocks');
  const fiveHourOnly = recorder.recordSession('s1', {
    kind: 'window', provider: 'glm', rateLimitType: 'five_hour', status: 'allowed', utilization: 0.3,
  });
  ok(fiveHourOnly.summary.windows.length === 2 && fiveHourOnly.summary.windows[0].usedPercent === 30
    && fiveHourOnly.summary.windows[1].usedPercent === 100,
  'a 5h-only reading replaces the 5h cycle and keeps the still-running weekly one');
  ok(limitState(cache.get('claude', 'p-glm'), { now: clock.now() }).state === 'exhausted',
    'a 5h-only reading cannot hide a spent week');

  // Once that week's reset has passed, it is no longer carried forward.
  clock.advance(37 * 3600_000);
  const afterReset = recorder.recordSession('s1', {
    kind: 'window', provider: 'glm', rateLimitType: 'five_hour', status: 'allowed', utilization: 0.1,
  });
  ok(!('windows' in afterReset.summary), 'an expired cycle is dropped, a lone window keeps the old summary shape');

  // 429: the cooldown is recorded at once, then the quota runtime re-reads.
  const refreshed = [];
  recorder.setRefresher((appType, id) => { refreshed.push(`${appType}:${id}`); return Promise.resolve(); });
  const cooldown = recorder.recordProviderFailure({ providerId: 'p-glm', category: 'rate_limit', httpStatus: 429 });
  ok(cooldown && cooldown.kind === 'availability', 'a rejection still records its availability cooldown');
  ok(refreshed.length === 1 && refreshed[0] === 'claude:p-glm', 'a rejection asks the quota runtime to re-read that provider');
  recorder.setRefresher(() => { throw new Error('boom'); });
  ok(recorder.recordProviderFailure({ providerId: 'p-glm', httpStatus: 429 })?.kind === 'availability',
    'a throwing refresher never breaks the rejection record');
  cache.close();
}

// ── every source keeps its 5h / week / month cycles ─────────────────────────

function testEverySourceKeepsItsCycles() {
  const { limitState } = require('../src/native/binding').getAutoProviderPolicy();
  const { pollCodexUsage } = require('../src/native/binding').usageLimitPoller;
  const file = tmpDb('cycles');
  const clock = fixedClock(1_700_000_000_000);
  const cache = createProviderLimitCache({ file, now: clock.now });
  const providers = stubProviders({
    list: [
      { id: 'p-kimi', appType: 'claude', name: 'Kimi', baseUrl: 'https://api.kimi.com/coding' },
      { id: 'p-ark', appType: 'claude', name: 'Ark', baseUrl: 'https://ark.cn-beijing.volces.com/api/coding' },
      { id: 'p-zhipu', appType: 'claude', name: 'Zhipu', baseUrl: 'https://open.bigmodel.cn/api/anthropic' },
      { id: 'claude-official-a', appType: 'claude', name: 'Official' },
      { id: 'codex-official-a', appType: 'codex', name: 'Codex Official' },
    ],
    targets: {
      'claude:p-kimi': { host: 'api.kimi.com' },
      'claude:p-zhipu': { host: 'open.bigmodel.cn' },
    },
  });
  const recorder = createLimitRecorder({ cache, persistedSessions: fakeSessions({}), providers, now: clock.now });
  const later = clock.now() + 3 * 24 * 3600_000;

  // Kimi: the month is spent while 5h and week still have room.
  recorder.recordVendor({ kind: 'kimi', host: 'api.kimi.com', result: { status: 'ok', fetchedAt: clock.now(), summary: [
    { window: '5h', label: '5小时用量', usedPercent: 15, resetMs: clock.now() + 3600_000 },
    { window: '1wk', label: '本周用量', usedPercent: 64, resetMs: later },
    { window: '1m', label: '本月总用量', usedPercent: 100, resetMs: later },
  ] } });
  const kimi = cache.get('claude', 'p-kimi');
  ok(kimi.summary.windows.map(w => w.window).join(',') === '5h,1wk,1m', 'kimi stores its 5h, week and month cycles');
  ok(limitState(kimi, { now: clock.now() }).state === 'exhausted', 'a spent kimi month makes the line exhausted');

  // Ark: the plan matching the provider baseUrl, percent is used.
  recorder.recordVendor({ kind: 'ark', baseUrl: 'https://ark.cn-beijing.volces.com/api/coding/v3', result: { status: 'ok', fetchedAt: clock.now(), items: [
    { product: 'agent-plan', subscribed: true, periods: [{ label: 'weekly', percent: 100, resetAt: later }] },
    { product: 'coding-plan', subscribed: true, periods: [
      { label: '5h', percent: 20, resetAt: clock.now() + 3600_000 },
      { label: 'weekly', percent: 40, resetAt: later },
      { label: 'monthly', percent: 100, resetAt: later },
    ] },
  ] } });
  const ark = cache.get('claude', 'p-ark');
  ok(ark.summary.windows.map(w => w.window).join(',') === '5h,1wk,1m', 'ark stores the matching plan\'s cycles');
  ok(limitState(ark, { now: clock.now() }).state === 'exhausted', 'a spent ark month makes the line exhausted');

  // Zhipu vendor route: 5h + week.
  recorder.recordVendor({ kind: 'zhipu', host: 'open.bigmodel.cn', result: { status: 'ok', fetchedAt: clock.now(), sites: [
    { host: 'open.bigmodel.cn', ok: true, usedPercent: 10, resetsAt: clock.now() + 3600_000, weeklyUsedPercent: 100, weeklyResetsAt: later },
  ] } });
  ok(limitState(cache.get('claude', 'p-zhipu'), { now: clock.now() }).state === 'exhausted',
    'the zhipu vendor route keeps its weekly cycle');

  // Claude: the official sweep has 5h + 7d; the proxy header only 5h.
  recorder.recordOfficialWindows('claude', 'claude-official-a', { windows: [
    { window: '5h', label: 'Current session', usedPercent: 10, resetMs: clock.now() + 3600_000 },
    { window: '7d', label: 'Weekly', usedPercent: 100, resetMs: later },
  ] });
  const official = cache.get('claude', 'claude-official-a');
  ok(official.summaryText === '5h 90% · 1wk 0%', 'official cache uses canonical remaining percentages and week token');
  ok(official.barText.includes(`{cd:${clock.now() + 3600_000}|5h}`)
    && official.barText.includes(`{cd:${later}|1wk}`), 'official cache retains both reset anchors');
  recorder.recordOfficialWindows('codex', 'codex-official-a', { windows: [
    { window: '7d', label: 'Weekly', usedPercent: 30, resetMs: later },
  ] });
  ok(cache.get('codex', 'codex-official-a').kind === 'codex', 'official Codex snapshots retain their vendor identity');
  recorder.recordSession('any', { rateLimitType: 'five_hour', status: 'allowed', utilization: 0.2, resetsAt: Math.trunc((clock.now() + 3600_000) / 1000) }, 'claude-official-a');
  const claude = cache.get('claude', 'claude-official-a');
  ok(claude.summary.windows.length === 2 && claude.summary.windows.some(w => w.window === '7d' && w.usedPercent === 100),
    'a claude 5h header does not erase the swept weekly cycle');
  ok(limitState(claude, { now: clock.now() }).state === 'exhausted', 'the spent claude week still blocks after a 5h header');

  // Codex: the usage read reports both 5h and week; both are kept.
  const body = { plan_type: 'plus', rate_limit: { limit_reached: false,
    primary_window: { used_percent: 100, limit_window_seconds: 18000, reset_at: Math.trunc(clock.now() / 1000) + 1800 },
    secondary_window: { used_percent: 30, limit_window_seconds: 604800, reset_at: Math.trunc(later / 1000) },
  } };
  return withFetch(body, async () => {
    const dto = await pollCodexUsage({}, clock.now(), 1000, () => ({ accessToken: 't', accountId: 'a' }));
    ok(dto.rateLimitType === 'weekly' && dto.utilization === 0.3, 'the codex bar still shows the week');
    recorder.recordProvider('codex', 'codex-official-a', { ok: true, dto });
    const codex = cache.get('codex', 'codex-official-a');
    ok(codex.summary.windows.map(w => w.window).join(',') === '5h,1wk', 'codex keeps its 5h cycle next to the week');
    ok(limitState(codex, { now: clock.now() }).state === 'exhausted', 'a spent codex 5h makes the line exhausted');
    cache.close();
  });
}

async function withFetch(body, fn) {
  const original = testFetch;
  testFetch = async () => new Response(JSON.stringify(body), { status: 200, headers: { 'content-type': 'application/json' } });
  try { return await fn(); } finally { testFetch = original; }
}

function testSharedSnapshots() {
  const { connectProviderLimitSync } = require('../src/native/binding');
  const clock = fixedClock(1_700_000_000_000);
  const cache = createProviderLimitCache({ file: tmpDb('shared'), now: clock.now });
  const sessions = new Map([
    ['a', { cli: 'claude', provider: 'shared' }],
    ['b', { cli: 'claude-exp', provider: 'shared' }],
    ['other', { cli: 'claude', provider: 'different' }],
    ['protocol', { cli: 'codex', provider: 'shared' }],
    ['auto', { cli: 'claude', providerSelection: { candidates: [{ providerId: 'shared' }] } }],
  ]);
  const sent = [];
  const stop = connectProviderLimitSync({ cache, persistedSessions: sessions,
    providers: { appTypeForCli: cli => cli.startsWith('claude') ? 'claude' : 'codex' },
    broadcast: (id, data) => sent.push({ id, data }),
  });
  cache.subscribe(() => { throw new Error('disconnected'); });
  const entry = cache.record('claude', 'shared', { kind: 'window', fetchedAt: clock.now(),
    summary: { provider: 'glm', usedPercentage: 25, resetsAtMs: clock.now() + 3_600_000, secret: 'private-token' } });
  ok(sent.map(e => e.id).join(',') === 'a,b,auto', '同供应商的会话同步，其他供应商及协议隔离');
  ok(JSON.stringify(sent[0].data.bar) === JSON.stringify(sent[1].data.bar), '两个会话收到完全相同的共享余量条');
  ok(!JSON.stringify(sent).includes('private-token'), '共享事件不包含原始响应字段');
  const ignored = cache.record('claude', 'shared', { kind: 'window', fetchedAt: clock.now() - 1,
    summary: { usedPercentage: 99 } });
  ok(ignored.updatedAt === entry.updatedAt && sent.length === 3, '过期读数不能覆盖或重新推送新读数');
  const next = cache.record('claude', 'shared', { kind: 'window', fetchedAt: clock.now(),
    summary: { usedPercentage: 40 } });
  ok(next.updatedAt > entry.updatedAt, '同毫秒内的缓存版本也严格递增');
  const failure = cache.recordFailure('claude', 'shared', { error: 'private-failure' });
  ok(failure.summary.usedPercentage === 40 && failure.updatedAt > next.updatedAt, '失败只更新诊断版本，保留最近成功读数');
  ok(!JSON.stringify(sent).includes('private-failure'), '推送不泄露失败详情');
  const count = sent.length;
  cache.record('claude', 'shared', { kind: 'availability', summary: { status: 'rejected' } });
  ok(sent.length === count, '线路健康状态不冒充余量快照');
  stop();
  cache.record('claude', 'shared', { kind: 'window', summary: { usedPercentage: 50 } });
  ok(sent.length === count, '取消订阅后停止推送');
  cache.close();
}

// ── structured rejection: the *scope* of a 429 decides what is parked ───────

function testStructuredRejectionPark() {
  const { limitState } = require('../src/native/binding').getAutoProviderPolicy();
  const file = tmpDb('rejection');
  const clock = fixedClock(1_700_000_000_000);
  const now = clock.now();
  const cache = createProviderLimitCache({ file, now: clock.now });
  const recorder = createLimitRecorder({
    cache,
    persistedSessions: fakeSessions({}),
    providers: stubProviders({ list: [{ id: 'p-glm', appType: 'claude', name: 'GLM' }] }),
    now: clock.now,
  });
  const fail = rejection => recorder.recordProviderFailure({
    providerId: 'p-glm', category: 'rate_limit', httpStatus: 429, rejection,
  });
  const fiveMinutes = now + PROVIDER_FAILURE_COOLDOWN_MS;
  const hour = now + 3600_000;

  // No rejection, a transient one, or a request-scoped one: today's 5-minute
  // cooldown, no structured fields.
  const plain = recorder.recordProviderFailure({ providerId: 'p-glm', category: 'rate_limit', httpStatus: 429 });
  ok(plain.summary.blockedUntilMs === fiveMinutes && !plain.summary.rejection && !plain.summary.scope,
    'no rejection keeps the legacy 5-minute cooldown');
  const transient = fail({ kind: 'transient', scope: 'account', window: null, resetMs: now + 3600_000 });
  ok(transient.summary.blockedUntilMs === fiveMinutes && !transient.summary.rejection,
    'a transient rejection keeps the legacy 5-minute cooldown');
  const requestScoped = fail({ kind: 'entitlement', scope: 'request', resetMs: now + 3600_000, model: 'claude-fable-5-1' });
  ok(requestScoped.summary.blockedUntilMs === fiveMinutes && !requestScoped.summary.scope,
    'a request-scoped rejection parks nothing narrower than today');

  // Account window with a known reset: park until it, not for five minutes.
  const resetAt = now + 47 * 3600_000;
  const windowed = fail({ kind: 'window', scope: 'account', window: '5h', resetMs: resetAt, code: 'rate_limit_exceeded', source: 'headers' });
  ok(windowed.summary.blockedUntilMs === resetAt, 'a window rejection parks the account until its real reset');
  ok(windowed.summary.category === 'billing_quota'
    && windowed.summary.rejection.kind === 'window'
    && windowed.summary.rejection.window === '5h'
    && windowed.summary.rejection.code === 'rate_limit_exceeded'
    && windowed.summary.rejection.scope === 'account',
  'a window rejection records billing_quota and a compact rejection');

  const capped = fail({ kind: 'window', scope: 'account', window: '1m', resetMs: now + 40 * 24 * 3600_000 });
  ok(capped.summary.blockedUntilMs === now + 8 * 24 * 3600_000,
    'a reset beyond eight days is capped');
  const pastReset = fail({ kind: 'window', scope: 'account', window: '5h', resetMs: now - 1 });
  ok(pastReset.summary.blockedUntilMs === fiveMinutes,
    'a reset already in the past falls back to the legacy default');

  // Model-scoped entitlement: the one-model 429 that used to park the account.
  const modelPark = fail({ kind: 'entitlement', scope: 'model', window: null, resetMs: null, code: 'usage_credits_required', model: 'claude-fable-5-1', source: 'text' });
  ok(modelPark.summary.scope === 'model' && modelPark.summary.model === 'claude-fable-5-1',
    'a model-scoped rejection records the model, not just the account');
  ok(modelPark.summary.blockedUntilMs === hour && modelPark.summary.rejection.scope === 'model',
    'an entitlement without a reset blocks that model for an hour');

  const stateFor = model => limitState(modelPark, { now, model });
  ok(stateFor('claude-fable-5-1').reason === 'provider_model_cooldown_active', 'the blocked wire model is exhausted');
  ok(stateFor('fable').state === 'exhausted', 'a bare family alias matches the blocked model');
  ok(stateFor('claude-fable-5-1[1m]').state === 'exhausted', 'a variant tag matches the blocked model');
  ok(stateFor('sonnet').state === 'stale' && stateFor('sonnet').reason === 'provider_model_cooldown_other_model',
    'another family stays eligible and says why');
  ok(stateFor('claude-opus-5-5').state === 'stale', 'another Claude family stays eligible');
  ok(limitState(modelPark, { now }).state === 'exhausted', 'no candidate model stays conservative');
  ok(limitState(modelPark, { now, model: null }).state === 'exhausted', 'an unknown candidate model stays conservative');

  // A per-model window with a published reset uses it.
  const modelWindow = fail({ kind: 'window', scope: 'model', window: '1wk', resetMs: now + 6 * 24 * 3600_000, model: 'claude-opus-5-5' });
  ok(modelWindow.summary.scope === 'model' && modelWindow.summary.blockedUntilMs === now + 6 * 24 * 3600_000,
    'a model-scoped window parks that model until its reset');

  // A longer account park that is still running must not be replaced by the
  // narrower entry: that would hand the account back for every other model.
  const accountUntil = now + 2 * 3600_000;
  const accountPark = fail({ kind: 'window', scope: 'account', window: '5h', resetMs: accountUntil });
  ok(accountPark.summary.blockedUntilMs === accountUntil && !accountPark.summary.scope, 'the account park is active');
  const narrow = fail({ kind: 'entitlement', scope: 'model', model: 'claude-fable-5-1' });
  ok(narrow.summary.blockedUntilMs === accountUntil && !narrow.summary.scope
    && narrow.summary.rejection?.kind === 'window',
  'a shorter model park does not replace a longer active account park');
  const replaced = fail({ kind: 'window', scope: 'account', window: '5h', resetMs: now + 60_000 });
  const longerModel = fail({ kind: 'entitlement', scope: 'model', model: 'claude-fable-5-1' });
  ok(longerModel.summary.scope === 'model' && longerModel.summary.blockedUntilMs === hour,
    'a longer model park replaces a shorter account park');

  // Model scope that cannot name the model, and a rejection whose fields do not
  // validate, both fall back to the account-wide rule.
  const nameless = fail({ kind: 'window', scope: 'model', window: '5h', resetMs: now + 2 * 3600_000, model: '   ' });
  ok(!nameless.summary.scope && nameless.summary.blockedUntilMs === now + 2 * 3600_000,
    'a model scope without a model parks the whole account');
  const unknownKind = fail({ kind: 'mystery', scope: 'account', resetMs: now + 3600_000 });
  ok(unknownKind.summary.blockedUntilMs === fiveMinutes && !unknownKind.summary.rejection,
    'an unrecognized rejection kind is ignored');
  const cyclic = { kind: 'window', scope: 'account', resetMs: now + 60_000 };
  cyclic.unused = cyclic;
  ok(fail(cyclic).summary.blockedUntilMs === now + 60_000,
    'unrelated cyclic upstream fields do not break rejection processing');

  // Revocation stays a state, not a 429.
  const revoked = recorder.recordProviderFailure({
    providerId: 'p-glm', category: 'authentication_permission', httpStatus: 401,
    rejection: { kind: 'billing', scope: 'account', resetMs: now + 3600_000 },
  });
  ok(revoked.summary.revoked === true && revoked.summary.blockedUntilMs === AUTH_REVOKED_BLOCKED_UNTIL_MS,
    'a rejection never narrows a revoked-credential park');
  cache.close();
}

// ── a bare 429 never downgrades a stronger park ─────────────────────────────

// The host now writes the 429s the proxy could not attribute. Those records
// carry no structured verdict, so they must stay the *weakest* evidence in the
// store: an earlier reset-bearing park (or a revoked credential) is never
// shortened by them, or the next Auto turn would hand the account back early.
function testBareRateLimitKeepsStrongerPark() {
  const file = tmpDb('bare-429');
  const clock = fixedClock(1_700_000_000_000);
  const now = clock.now();
  const cache = createProviderLimitCache({ file, now: clock.now });
  const recorder = createLimitRecorder({
    cache,
    persistedSessions: fakeSessions({}),
    providers: stubProviders({
      list: [
        { id: 'p-glm', appType: 'claude', name: 'GLM' },
        { id: 'p-ds', appType: 'claude', name: 'Claude 官方 · a' },
      ],
    }),
    now: clock.now,
  });
  const bare = () => recorder.recordProviderFailure({
    providerId: 'p-glm', category: 'rate_limit', httpStatus: 429,
  });

  const longPark = recorder.recordProviderFailure({
    providerId: 'p-glm', category: 'rate_limit', httpStatus: 429,
    rejection: { kind: 'window', scope: 'account', window: '5h', resetMs: now + 3 * 3600_000 },
  });
  ok(longPark.summary.blockedUntilMs === now + 3 * 3600_000, 'a reset-bearing park holds until its reset');
  ok(bare().summary.blockedUntilMs === now + 3 * 3600_000,
    'a bare 429 never shortens a longer reset-bearing park');

  // A shorter cooldown still replaces a shorter park — nothing is frozen.
  recorder.recordProviderFailure({
    providerId: 'p-glm', category: 'rate_limit', httpStatus: 429,
    rejection: { kind: 'window', scope: 'account', window: '5h', resetMs: now + 60_000 },
  });
  ok(bare().summary.blockedUntilMs === now + PROVIDER_FAILURE_COOLDOWN_MS,
    'a bare 429 still applies over a park that has already lapsed');

  // A caller that supplies a verdict keeps the legacy replacement rule, even
  // when that verdict says the reset is already behind us.
  const replaced = recorder.recordProviderFailure({
    providerId: 'p-glm', category: 'rate_limit', httpStatus: 429,
    rejection: { kind: 'window', scope: 'account', window: '5h', resetMs: now - 1 },
  });
  ok(replaced.summary.blockedUntilMs === now + PROVIDER_FAILURE_COOLDOWN_MS,
    'a structured past reset still falls back to the default cooldown');

  // Revocation is a state: no 429 — bare or structured — may lift it.
  recorder.recordProviderFailure({ providerId: 'p-ds', category: 'authentication_permission', httpStatus: 401 });
  const afterBare = recorder.recordProviderFailure({ providerId: 'p-ds', category: 'rate_limit', httpStatus: 429 });
  ok(afterBare.summary.revoked === true && afterBare.summary.blockedUntilMs === AUTH_REVOKED_BLOCKED_UNTIL_MS,
    'a bare 429 never un-parks a revoked credential');
  const afterStructured = recorder.recordProviderFailure({
    providerId: 'p-ds', category: 'rate_limit', httpStatus: 429,
    rejection: { kind: 'billing', scope: 'account', resetMs: now + 3600_000 },
  });
  ok(afterStructured.summary.revoked === true,
    'a billing wall does not lift a revoked park either (only a re-login does)');
  cache.close();
}

function testNativeRejectionBoundaries() {
  const request = require('../src/native/binding').getNative().quotaRejectionRequestValue;
  const now = 1_700_000_000_000;
  const park = rejection => request('park', { rejection, now });
  const longModel = 'x'.repeat(119) + '😀';
  const result = park({ kind: ' WINDOW ', scope: 'MODEL', model: longModel, resetMs: now + 9 * 86400_000, code: ' code ' });
  ok(result.scope === 'model' && result.model === longModel.slice(0, 120)
    && result.blockedUntilMs === now + 8 * 86400_000 && result.code === 'code',
  'native rejection keeps UTF-16 slicing and bounds the model deadline');
  const noModel = park({ kind: 'billing', scope: 'model', model: ' ', resetMs: Infinity });
  ok(noModel.scope === 'account' && noModel.blockedUntilMs === null && noModel.billable,
    'missing model cannot narrow account scope and nonfinite reset is ignored');
  const previous = { summary: { kind: 'availability', status: 'ReJected', blockedUntilMs: now + 600_000 } };
  ok(request('keeps', { previous, now, modelUntil: now + 300_000 }),
    'a stronger account park survives a model park');
  ok(!request('keeps', { previous, now, modelUntil: now + 700_000 }),
    'a shorter account park does not override the model deadline');
}

// Frozen pre-migration expressions: this is deliberately independent of the
// Rust implementation so the final migration gate detects behavior drift.
function testNativeCacheMutationPolicy() {
  const request = require('../src/native/binding').getNative().limitCacheRecorderRequestValue;
  const prior = {
    appType: 'claude', providerId: 'p', kind: 'window', status: 'ok',
    summary: { label: '中文😀', value: 20 }, summaryText: 'previous', barText: 'bar',
    fetchedAt: 100, updatedAt: 105, lastError: null, lastErrorCode: null,
    lastErrorAt: null, lastAttemptAt: 100,
  };
  for (const previous of [null, prior]) for (const entry of [
    {}, { kind: 'balance', summary: { value: 1 }, summaryText: '', barText: '新', fetchedAt: 101 },
    { kind: '', summary: null, summaryText: 42, barText: null, fetchedAt: 99 },
    { kind: 'window', summary: { label: '\ud800' }, fetchedAt: 100.9 },
  ]) for (const now of [0, 104, 200.5]) {
    const fetchedAt = entry.fetchedAt != null ? Math.trunc(entry.fetchedAt) : now;
    const late = !!previous && previous.fetchedAt > fetchedAt;
    ok(request('cacheIsLate', { previous, fetchedAt }) === late, 'native cache late-observation decision matches legacy');
    const plan = request('cacheSuccess', { appType: 'claude', providerId: 'p', previous, now, fetchedAt, entry });
    if (late) {
      ok(plan.write === false && JSON.stringify(plan.entry) === JSON.stringify(previous), 'native cache preserves stale observation');
      continue;
    }
    const expected = {
      appType: 'claude', providerId: 'p', kind: entry.kind || (previous ? previous.kind : 'quota'),
      status: 'ok', summary: entry.summary != null ? entry.summary : (previous ? previous.summary : null),
      summaryText: typeof entry.summaryText === 'string' ? entry.summaryText : (previous ? previous.summaryText : ''),
      barText: typeof entry.barText === 'string' ? entry.barText : (previous ? previous.barText : null),
      fetchedAt, updatedAt: Math.max(now, (previous?.updatedAt || 0) + 1),
      lastError: null, lastErrorCode: null, lastErrorAt: null, lastAttemptAt: now,
    };
    ok(plan.write === true && JSON.stringify(plan.entry) === JSON.stringify(expected), 'native cache success matches legacy');
  }
  for (const previous of [null, prior]) for (const meta of [{}, { error: '失败\ud800', code: 429 }]) {
    const now = 104;
    const expected = previous ? { ...previous } : {
      appType: 'claude', providerId: 'p', kind: 'unknown', status: 'error',
      summary: null, summaryText: '', barText: null, fetchedAt: null, updatedAt: now,
    };
    expected.lastError = meta.error ? String(meta.error) : null;
    expected.lastErrorCode = meta.code ? String(meta.code) : null;
    expected.lastErrorAt = now;
    expected.lastAttemptAt = now;
    expected.updatedAt = Math.max(now, (previous?.updatedAt || 0) + 1);
    const actual = request('cacheFailure', { appType: 'claude', providerId: 'p', previous, meta, now });
    ok(JSON.stringify(actual) === JSON.stringify(expected), 'native cache failure matches legacy and preserves last good value');
  }
}

async function testNativeTransactionalStore() {
  const file = tmpDb('native-transaction');
  const initial = createProviderLimitCache({ file, now: () => 100 });
  initial.record('claude', 'p', { kind: 'window', summaryText: 'old', fetchedAt: 100 });
  initial.close();
  const addon = require('../src/native/binding').getNative();
  const store = new addon.RustProviderLimitStore();
  const call = (op, input = {}) => store.requestAsync(op, input);
  await call('openExisting', { file });
  const stale = await call('record', {
    appType: 'claude', providerId: 'p', entry: { fetchedAt: 99, summaryText: 'stale' }, now: 200,
  });
  ok(stale.write === false && stale.entry.summaryText === 'old', 'native transaction discards stale writes');
  const updated = await call('record', {
    appType: 'claude', providerId: 'p', entry: { fetchedAt: 101, summary: { text: '\ud800' } }, now: 201,
  });
  ok(updated.write === true && updated.entry.summary.text === '\ud800', 'native transaction preserves UTF-16 summary');
  const failed = await call('recordFailure', {
    appType: 'claude', providerId: 'p', meta: { error: 'offline' }, now: 202,
  });
  ok(failed.lastError === 'offline' && failed.summary.text === '\ud800', 'native failure keeps the committed summary');
  const snapshot = await call('snapshot');
  ok(snapshot.entries['claude:p'].summary.text === '\ud800', 'native snapshot reads stored JSON losslessly');
  ok(await call('prune', { liveKeys: ['claude:p'] }) === 0, 'native prune retains referenced cache keys');
  ok(await call('prune', { liveKeys: [] }) === 1, 'native prune deletes orphaned cache keys');
  await call('close');
  await assert.rejects(call('get', { appType: 'claude', providerId: 'p' }), /provider_limit_store_closed/);

  const freshFile = tmpDb('native-new');
  const fresh = new addon.RustProviderLimitStore();
  await fresh.requestAsync('openWithoutLegacy', { file: freshFile, now: 300 });
  ok(fs.existsSync(freshFile), 'native empty cache is published as a SQLite file');
  await fresh.requestAsync('close', {});
  const legacyFile = path.join(path.dirname(freshFile), 'legacy.json');
  fs.writeFileSync(legacyFile, '{"legacy":"untouched"}');
  const guarded = new addon.RustProviderLimitStore();
  await assert.rejects(guarded.requestAsync('openWithoutLegacy', {
    file: freshFile, legacyFile, now: 300,
  }), /legacy JSON import has not been migrated/);
  ok(fs.readFileSync(legacyFile, 'utf8') === '{"legacy":"untouched"}',
    'native cutover guard keeps legacy files untouched');
}

async function testAsyncNativeCacheHost() {
  const { createNativeProviderLimitCache } = require('../src/native/binding').providerLimitCache;
  const dir = tmpDir('native-host');
  const file = path.join(dir, 'limits.db');
  const legacy = path.join(dir, 'limits.json');
  writeLegacyJson(legacy, { 'claude:p': {
    appType: 'claude', providerId: 'p', kind: 'window', status: 'ok',
    summary: { label: '旧值' }, summaryText: 'old', barText: null,
    fetchedAt: 100, updatedAt: 100, lastError: null, lastErrorCode: null,
    lastErrorAt: null, lastAttemptAt: 100,
  } }, 100);
  const observed = [], trends = [];
  const cache = createNativeProviderLimitCache({ file, legacyJsonFile: legacy, now: () => 200,
    logger: null, onRecord: entry => trends.push(entry.summaryText) });
  cache.subscribe(entry => observed.push(entry.summaryText));
  await cache.ready();
  ok(cache.migration.migrated && cache.migration.legacyEntryCount === 1 && !fs.existsSync(legacy),
    'async host completes and archives the verified legacy import');
  const [one, two] = await Promise.all([
    cache.record('claude', 'p', { summaryText: 'first', fetchedAt: 101 }),
    cache.record('claude', 'p', { summaryText: 'second', fetchedAt: 102 }),
  ]);
  ok(one.summaryText === 'first' && two.summaryText === 'second'
    && observed.join(',') === 'first,second' && trends.join(',') === 'first,second',
  'async host serializes committed writes and notifications');
  await cache.record('claude', 'p', { summaryText: 'late', fetchedAt: 99 });
  ok(observed.length === 2 && (await cache.get('claude', 'p')).summaryText === 'second',
    'late async observation cannot overwrite or notify');
  const failed = await cache.recordFailure('claude', 'p', { error: 'offline' });
  ok(failed.summaryText === 'second' && failed.lastError === 'offline' && trends.length === 2,
    'async failure keeps the committed good data and does not sample history');
  await cache.close();
  await assert.rejects(cache.get('claude', 'p'), /database is closed/);
}

async function testAsyncRecorderParity() {
  const { createNativeProviderLimitCache } = require('../src/native/binding').providerLimitCache;
  const now = () => 1_700_000_000_000;
  const oldCache = createProviderLimitCache({ file: tmpDb('recorder-old'), now });
  const newCache = createNativeProviderLimitCache({ file: tmpDb('recorder-native'), now, logger: null });
  await newCache.ready();
  const providers = stubProviders({ list: [{ id: 'p', appType: 'claude' }] });
  const args = { persistedSessions: fakeSessions({ s: { cli: 'claude', provider: 'p' } }), providers, now };
  const oldRecorder = createLimitRecorder({ ...args, cache: oldCache });
  const newRecorder = createLimitRecorder({ ...args, cache: newCache });
  const compare = async (name, invoke) => {
    const oldResult = await invoke(oldRecorder);
    const newResult = await invoke(newRecorder);
    ok(JSON.stringify(oldResult) === JSON.stringify(newResult), `async recorder ${name} matches sync result`);
    ok(JSON.stringify(oldCache.get('claude', 'p')) === JSON.stringify(await newCache.get('claude', 'p')),
      `async recorder ${name} matches sync stored row`);
  };
  await compare('window', recorder => recorder.recordSession('s', {
    kind: 'window', rateLimitType: 'five_hour', status: 'allowed', utilization: 0.2,
    resetsAt: now() + 3_600_000, provider: 'glm',
  }));
  await compare('official windows', recorder => recorder.recordOfficialWindows('claude', 'p', {
    windows: [{ window: '7d', usedPercent: 70, resetMs: now() + 86_400_000 }], fetchedAt: now(),
  }));
  await compare('account rejection', recorder => recorder.recordProviderFailure({
    providerId: 'p', category: 'rate_limit', httpStatus: 429,
    rejection: { kind: 'window', scope: 'account', window: '5h', resetMs: now() + 7_200_000 },
  }));
  await compare('preserve long rejection', recorder => recorder.recordProviderFailure({
    providerId: 'p', category: 'rate_limit', httpStatus: 429,
  }));
  await compare('revocation', recorder => recorder.recordProviderFailure({
    providerId: 'p', category: 'authentication_permission', httpStatus: 401,
  }));
  await compare('release', recorder => recorder.releaseProviderFailure({ providerId: 'p' }));
  const workbuddy = 'codebuddy-native:codebuddy';
  await newRecorder.recordProviderFailure({ providerId: workbuddy, category: 'billing_quota', httpStatus: 429 });
  await newCache.prune(newRecorder.liveKeys());
  const parked = await newCache.get('codebuddy', workbuddy);
  assert.ok(parked?.summary?.blockedUntilMs > now(), 'catalog refresh preserves the WorkBuddy cooldown');
  assert.equal(await newRecorder.recordProviderFailure({ providerId: 'codebuddy-native:unknown', httpStatus: 429 }), null);
  const first = 'opencode-native:my-provider', backup = 'opencode-native:opencode';
  await newRecorder.recordProviderFailure({ providerId: first, category: 'billing_quota', httpStatus: 429 });
  await newCache.prune(newRecorder.liveKeys());
  assert.ok((await newCache.get('opencode', first))?.summary?.blockedUntilMs > now());
  assert.equal(await newRecorder.recordProviderFailure({ providerId: 'opencode-native:无效/线路', httpStatus: 429 }), null);
  const { createAutoProviderRuntime } = require('../src/native/binding').autoProviderRuntime;
  const runtime = createAutoProviderRuntime({ providers, providerLimitCache: newCache, now });
  const session = { id: '额度冷却', cli: 'opencode', providerSelection: {
    version: 1, mode: 'auto', sticky: false, maxAttempts: 2,
    candidates: [
      { providerId: first, model: 'my-provider/model', priority: 1 },
      { providerId: backup, model: 'opencode/model', priority: 2 },
    ],
  } };
  const turn = await runtime.beginTurnAsync({ session, turnId: '再次选线' });
  assert.equal(turn.initial().providerId, backup, '选线读取已落盘并经目录刷新的冷却，跳过受限账号');
  oldCache.close();
  await newCache.close();
}

require('./helpers/limit-cache-recorder-differential')(ok);
testNativeCacheMutationPolicy();
testSharedSnapshots();
testBareRateLimitKeepsStrongerPark();
testNativeRejectionBoundaries();
testCompactBarText();
testSqliteSchema();
testStore();
testRecorder();
testRevokedParkAndRelease();
testStale();
testMigration();
testSchemaGuard();
testWeeklyWindowAndRejectionRefresh();
testStructuredRejectionPark();
testEverySourceKeepsItsCycles().then(testNativeTransactionalStore).then(testAsyncNativeCacheHost).then(testAsyncRecorderParity).then(() => {
  console.log(`\n${pass} passed, ${fail} failed`);
  if (fail > 0) process.exit(1);
}, (error) => { console.error(error); process.exit(1); });

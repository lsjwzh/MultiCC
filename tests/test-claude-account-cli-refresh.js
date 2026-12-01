'use strict';

// Simulation of per-account Claude refresh through the claude CLI.
//
// Two fakes stand in for the outside world, and both keep the one property the
// whole design hinges on:
//   - a token server whose refresh tokens are SINGLE-USE and rotating — a
//     spent token answers invalid_grant, exactly like the real endpoint, so a
//     double spend (two holders of one token family) shows up as a rejection;
//   - a `claude` executable, spawned for real, that keys its credential slot on
//     CLAUDE_CONFIG_DIR (<dir>/.credentials.json, the non-macOS layout) and only
//     refreshes on an authenticated turn inside its own 5 minute window.
// The macOS Keychain slot is checked separately against a recorded runner; the
// service-name contract itself was confirmed against the real CLI (claude
// 2.1.285: a seeded `Claude Code-credentials-<hash>` slot reads as logged in,
// an empty config dir as logged out).

const test = require('node:test');
const assert = require('node:assert/strict');
const crypto = require('node:crypto');
const fs = require('node:fs');
const http = require('node:http');
const os = require('node:os');
const path = require('node:path');

const { createOfficialAccountStore } = require('../src/native/binding').officialAccounts;
const { createCliLoginDetector } = require('../src/native/binding').officialCliLogin;
const { createCodexAccountRefreshSupervisor } = require('../src/native/binding').codexAccountsRefresh;
const { createClaudeAccountCredentialService } = require('../src/native/binding').accountCredentials;
const { createClaudeAccountRefreshSupervisor, createCliCredentialSlot, keychainServiceFor, jitteredIntervalMs, accountPhaseMs } = require('../src/native/binding').claudeAccountsRefresh;
const { TOKEN_URL } = require('../src/native/binding').claudeOfficialOAuth;

const MIN = 60 * 1000;

// ── fake token server: single-use rotating refresh tokens ────────────────────
function startTokenServer() {
  const families = new Map(); // family -> {gen, refresh}
  const events = [];          // {family, ok}
  const issue = (family) => {
    const f = families.get(family) || { gen: -1 };
    f.gen += 1;
    f.refresh = `rt-${family}-${f.gen}`;
    families.set(family, f);
    return { access_token: `at-${family}-${f.gen}`, refresh_token: f.refresh, expires_in: 3600 };
  };
  const server = http.createServer((req, res) => {
    let body = '';
    req.on('data', c => { body += c; });
    req.on('end', () => {
      let rt = '';
      try { rt = JSON.parse(body).refresh_token || ''; } catch (_) { rt = new URLSearchParams(body).get('refresh_token') || ''; }
      const family = (/^rt-(.+)-\d+$/.exec(rt) || [])[1];
      const f = family && families.get(family);
      if (!f || f.refresh !== rt) {
        events.push({ family: family || '?', ok: false });
        res.writeHead(400, { 'Content-Type': 'application/json' });
        return res.end(JSON.stringify({ error: 'invalid_grant' }));
      }
      events.push({ family, ok: true });
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify(issue(family)));
    });
  });
  return new Promise(resolve => server.listen(0, '127.0.0.1', () => {
    const url = `http://127.0.0.1:${server.address().port}/v1/oauth/token`;
    resolve({
      url,
      issue,
      events,
      rotations: family => events.filter(e => e.family === family && e.ok).length,
      rejections: () => events.filter(e => !e.ok).length,
      // Stands in for a fetch that multicc's reader no longer owns: the token
      // endpoint is reached only by the fake CLI, and the rotation counts above
      // are what prove the reader never spent a token itself.
      fetch: (target, init) => (String(target) === TOKEN_URL
        ? globalThis.fetch(url, init)
        : Promise.resolve(new Response('{}', { status: 503 }))),
      close: () => new Promise(r => server.close(r)),
    });
  }));
}

// ── fake claude CLI ──────────────────────────────────────────────────────────
const FAKE_CLAUDE = `#!/usr/bin/env node
const fs = require('fs'), path = require('path');
const dir = process.env.CLAUDE_CONFIG_DIR || '';
fs.appendFileSync(process.env.FAKE_CLAUDE_LOG, JSON.stringify({
  args: process.argv.slice(2), configDir: dir,
  anthropicKey: !!process.env.ANTHROPIC_API_KEY,
  secureStorageDir: process.env.CLAUDE_SECURESTORAGE_CONFIG_DIR || null,
}) + '\\n');
if (process.env.FAKE_CLAUDE_MODE === 'fail') process.exit(1);
const file = path.join(dir, '.credentials.json');
let store; try { store = JSON.parse(fs.readFileSync(file, 'utf8')); } catch (_) { process.exit(1); }
const o = store.claudeAiOauth;
const turn = process.argv.includes('-p');
if (!turn || o.expiresAt - Date.now() > 5 * 60 * 1000) process.exit(0); // nothing due
setTimeout(async () => {
  const res = await fetch(process.env.FAKE_OAUTH_URL, { method: 'POST', headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ grant_type: 'refresh_token', refresh_token: o.refreshToken }) });
  if (!res.ok) process.exit(1);
  const j = await res.json();
  store.claudeAiOauth = { ...o, accessToken: j.access_token, refreshToken: j.refresh_token, expiresAt: Date.now() + j.expires_in * 1000 };
  fs.writeFileSync(file, JSON.stringify(store));
}, Number(process.env.FAKE_CLAUDE_DELAY_MS || 0));
`;

async function setup(opts = {}) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'claude-cli-refresh-'));
  const server = await startTokenServer();
  const accounts = createOfficialAccountStore({ root: path.join(dir, 'store') });
  const bin = path.join(dir, 'claude');
  fs.writeFileSync(bin, FAKE_CLAUDE, { mode: 0o755 });
  const log = path.join(dir, 'claude.log');
  fs.writeFileSync(log, '');
  const env = { FAKE_OAUTH_URL: server.url, FAKE_CLAUDE_LOG: log, ...(opts.env || {}) };
  const supervisor = createClaudeAccountRefreshSupervisor({
    accounts, platform: 'linux', claudeBin: bin, extraEnv: env, user: 'tester',
    isEnabled: () => true,
    // Spacing/jitter knobs under test need to reach the supervisor.
    ...(opts.supervisor || {}),
  });
  // An own-token account, as multicc's PKCE login leaves it.
  const addAccount = (family, expiresInMs) => {
    const { id } = accounts.createClaudeAccount({ label: family });
    const t = server.issue(family);
    accounts.writeClaudeCredential(id, {
      access_token: t.access_token, refresh_token: t.refresh_token,
      expired: new Date(Date.now() + expiresInMs).toISOString(), email: `${family}@example.com`,
    });
    return id;
  };
  const calls = () => fs.readFileSync(log, 'utf8').split('\n').filter(Boolean).map(l => JSON.parse(l));
  return {
    dir, server, accounts, supervisor, addAccount, calls, bin, env,
    done: async () => { supervisor.stop(); await server.close(); fs.rmSync(dir, { recursive: true, force: true }); },
  };
}

test('two own-token accounts are each refreshed by the CLI under their own CLAUDE_CONFIG_DIR', async () => {
  const prevKey = process.env.ANTHROPIC_API_KEY;
  process.env.ANTHROPIC_API_KEY = 'sk-leak-check';
  const t = await setup({ env: { CLAUDE_SECURESTORAGE_CONFIG_DIR: '/elsewhere' } });
  try {
    const a = t.addAccount('alice', 3 * MIN);
    const b = t.addAccount('bob', 3 * MIN);
    const results = await t.supervisor.checkAll('test');
    assert.deepEqual(results.map(r => r.outcome), ['refreshed', 'refreshed']);

    assert.equal(t.accounts.readClaudeCredential(a).access_token, 'at-alice-1');
    assert.equal(t.accounts.readClaudeCredential(b).access_token, 'at-bob-1');
    assert.ok(Date.parse(t.accounts.readClaudeCredential(a).expired) > Date.now() + 50 * MIN);
    assert.equal(t.accounts.readClaudeCredential(a).email, 'alice@example.com', 'identity fields survive the adopt');
    assert.equal(t.server.rotations('alice'), 1);
    assert.equal(t.server.rotations('bob'), 1);
    assert.equal(t.server.rejections(), 0, 'no refresh token was spent twice');

    const turns = t.calls().filter(c => c.args.includes('-p'));
    assert.deepEqual(turns.map(c => c.configDir).sort(), [t.accounts.claudeHomeDir(a), t.accounts.claudeHomeDir(b)].sort());
    for (const c of t.calls()) {
      assert.equal(c.anthropicKey, false, 'inherited ANTHROPIC_* routing is stripped');
      assert.equal(c.secureStorageDir, null, 'an inherited secure-storage override cannot redirect the slot');
    }
    for (const id of [a, b]) {
      assert.equal(fs.existsSync(path.join(t.accounts.claudeHomeDir(id), '.credentials.json')), false, 'slot cleared after adopt');
    }
  } finally {
    if (prevKey === undefined) delete process.env.ANTHROPIC_API_KEY; else process.env.ANTHROPIC_API_KEY = prevKey;
    await t.done();
  }
});

test('a fresh account spawns nothing and writes no slot', async () => {
  const t = await setup();
  try {
    const id = t.addAccount('carol', 50 * MIN);
    const [r] = await t.supervisor.checkAll('test');
    assert.equal(r.outcome, 'fresh');
    assert.equal(t.calls().length, 0);
    assert.equal(fs.existsSync(t.accounts.claudeHomeDir(id)), false);
  } finally { await t.done(); }
});

// The CLI's own login, imported into the store, shares its token family.
// A copy of the CLI's login, as an earlier (unreleased) build left it in the
// store: the CLI's own token family, tagged source:'cli-import'.
function makeCliCopy(t, family = 'cli', expiresInMs = 3 * MIN) {
  const tok = t.server.issue(family);
  const { id } = t.accounts.createClaudeAccount({ label: '' });
  t.accounts.writeClaudeCredential(id, {
    access_token: tok.access_token, refresh_token: tok.refresh_token,
    expired: new Date(Date.now() + expiresInMs).toISOString(), email: 'me@example.com', source: 'cli-import',
  });
  return { id, cliRefreshToken: tok.refresh_token };
}

test('a copy of the CLI login is never rotated: not by the CLI run, not by a read — it waits for its own login', async () => {
  const t = await setup();
  try {
    const copy = makeCliCopy(t, 'cli', 30 * 1000);
    assert.equal(t.accounts.listClaudeAccounts()[0].cliCopy, true);

    const [r] = await t.supervisor.checkAll('test');
    assert.equal(r.outcome, 'cli_copy');
    assert.equal(t.calls().length, 0, 'no CLI run for a copy');

    const credentials = createClaudeAccountCredentialService({ accounts: t.accounts, fetch: t.server.fetch, exclusive: t.supervisor.exclusive });
    const got = await credentials.readAccountToken(copy.id);
    assert.equal(got.token, null);
    assert.equal(got.reason, 'cli_copy_needs_login');
    assert.equal(t.server.rotations('cli'), 0, 'the CLI keeps the only live use of its refresh token');

    // Why: a second holder rotating the same family logs the first one out.
    const stolen = await t.server.fetch(TOKEN_URL, { method: 'POST', body: JSON.stringify({ refresh_token: copy.cliRefreshToken }) });
    assert.equal(stolen.status, 200);
    const cliOwn = await t.server.fetch(TOKEN_URL, { method: 'POST', body: JSON.stringify({ refresh_token: copy.cliRefreshToken }) });
    assert.equal(cliOwn.status, 400, 'the CLI\'s next refresh fails: invalid_grant');
  } finally { await t.done(); }
});

test('a copy that is still valid keeps serving its access token until it lapses', async () => {
  const t = await setup();
  try {
    const copy = makeCliCopy(t, 'cli', 30 * MIN);
    const credentials = createClaudeAccountCredentialService({ accounts: t.accounts, fetch: t.server.fetch });
    assert.equal((await credentials.readAccountToken(copy.id)).token, 'at-cli-0');
  } finally { await t.done(); }
});

test('signing the copy in through multicc gives it its own family; from then on it is refreshed like any account', async () => {
  const t = await setup();
  try {
    const copy = makeCliCopy(t, 'cli', 50 * MIN);
    // What the relogin route's PKCE completion writes (src/routes/claude-accounts.js).
    const own = t.server.issue('mine');
    t.accounts.writeClaudeCredential(copy.id, {
      access_token: own.access_token, refresh_token: own.refresh_token,
      expired: new Date(Date.now() + 3 * MIN).toISOString(), source: 'login', importedRefreshHash: undefined,
    });
    assert.equal(t.accounts.listClaudeAccounts()[0].cliCopy, false);

    const [r] = await t.supervisor.checkAll('test');
    assert.equal(r.outcome, 'refreshed');
    assert.equal(t.server.rotations('mine'), 1);
    assert.equal(t.server.rotations('cli'), 0, 'the CLI login is untouched');
    assert.equal(t.server.rejections(), 0);
  } finally { await t.done(); }
});

test('a slot left holding a newer token (rotated, never read back) is adopted, not overwritten', async () => {
  const t = await setup();
  try {
    const id = t.addAccount('dave', 3 * MIN);
    // Simulate a crash right after the CLI rotated: the slot has gen 1, the account gen 0.
    const rotated = t.server.issue('dave');
    await createCliCredentialSlot({ configDir: t.accounts.claudeHomeDir(id), platform: 'linux' }).write({
      claudeAiOauth: { accessToken: rotated.access_token, refreshToken: rotated.refresh_token, expiresAt: Date.now() + 60 * MIN },
    });
    const [r] = await t.supervisor.checkAll('test');
    assert.equal(r.outcome, 'recovered');
    assert.equal(t.calls().length, 0, 'no CLI run: re-seeding the spent token would have lost the account');
    assert.equal(t.accounts.readClaudeCredential(id).refresh_token, rotated.refresh_token);
    assert.equal(fs.existsSync(path.join(t.accounts.claudeHomeDir(id), '.credentials.json')), false);
  } finally { await t.done(); }
});

test('when the CLI cannot refresh, the slot is cleared and the read reports it without spending anything', async () => {
  const t = await setup({ env: { FAKE_CLAUDE_MODE: 'fail' } });
  try {
    const id = t.addAccount('erin', 30 * 1000);
    const [r] = await t.supervisor.checkAll('test');
    assert.notEqual(r.outcome, 'refreshed');
    assert.equal(t.accounts.readClaudeCredential(id).access_token, 'at-erin-0', 'account untouched');
    assert.equal(fs.existsSync(path.join(t.accounts.claudeHomeDir(id), '.credentials.json')), false);

    const credentials = createClaudeAccountCredentialService({
      accounts: t.accounts,
      exclusive: t.supervisor.exclusive,
      onNeedsRefresh: accountId => t.supervisor.checkAccount(accountId, 'read-miss'),
    });
    const got = await credentials.readAccountToken(id);
    assert.equal(got.token, null, 'no second holder may rotate this credential');
    assert.match(got.reason, /^cli_refresh_/);
    assert.equal(t.server.rotations('erin'), 0, 'the read did not spend the refresh token');
    assert.equal(t.server.rejections(), 0, 'and sent no dead grant to the endpoint');
  } finally { await t.done(); }
});

test('a request arriving mid CLI refresh waits for it instead of spending the same token', async () => {
  const t = await setup({ env: { FAKE_CLAUDE_DELAY_MS: '400' } });
  try {
    const id = t.addAccount('frank', 3 * MIN);
    const credentials = createClaudeAccountCredentialService({ accounts: t.accounts, fetch: t.server.fetch, exclusive: t.supervisor.exclusive });
    const sweep = t.supervisor.checkAll('test');
    await new Promise(r => setTimeout(r, 100)); // the CLI is now mid-refresh
    const got = await credentials.readAccountToken(id);
    const [r] = await sweep;
    assert.equal(r.outcome, 'refreshed');
    assert.equal(got.token, 'at-frank-1', 'the request got the CLI\'s token');
    assert.equal(t.server.rotations('frank'), 1);
    assert.equal(t.server.rejections(), 0);
  } finally { await t.done(); }
});

test('control: a read cannot double-spend, because it has no rotation path at all', async () => {
  const t = await setup({ env: { FAKE_CLAUDE_DELAY_MS: '400' } });
  try {
    const id = t.addAccount('gina', 30 * 1000);
    // No supervisor, no onNeedsRefresh, no shared lock — the worst case. The
    // read still returns the lapsed token as lapsed instead of renewing it,
    // which is what makes an invalid_grant storm structurally impossible.
    const credentials = createClaudeAccountCredentialService({ accounts: t.accounts });
    const read = await credentials.readAccountToken(id);
    assert.equal(read.token, null);
    assert.equal(read.reason, 'access_token_expired');
    assert.equal(t.server.rotations('gina'), 0);
    assert.equal(t.server.rejections(), 0, 'nothing was sent to the token endpoint');
  } finally { await t.done(); }
});

test('a config dir whose account is gone is swept with its slot', async () => {
  const t = await setup();
  try {
    const orphan = path.join(t.accounts.root, 'claude', 'abcdefabcdefabcd.home');
    fs.mkdirSync(orphan, { recursive: true });
    fs.writeFileSync(path.join(orphan, '.credentials.json'), '{}');
    await t.supervisor.checkAll('test');
    assert.equal(fs.existsSync(orphan), false);
  } finally { await t.done(); }
});

test('macOS slot: the CLI\'s service name, $USER account, token via stdin hex only', async () => {
  const calls = [];
  const items = new Map();
  const run = async (file, args, opts = {}) => {
    calls.push({ file, args, input: opts.input || null });
    if (args[0] === '-i') {
      const m = /-s "([^"]+)" -X "([0-9a-f]+)"/.exec(opts.input);
      items.set(m[1], Buffer.from(m[2], 'hex').toString('utf8'));
      return { code: 0, stdout: '' };
    }
    const svc = args[args.indexOf('-s') + 1];
    if (args[0] === 'find-generic-password') return items.has(svc) ? { code: 0, stdout: items.get(svc) } : { code: 44, stdout: '' };
    if (args[0] === 'delete-generic-password') { items.delete(svc); return { code: 0, stdout: '' }; }
    return { code: 1, stdout: '' };
  };
  const dir = '/Users/someone/.multicc/official-accounts/claude/0123456789abcdef.home';
  const slot = createCliCredentialSlot({ configDir: dir, platform: 'darwin', run, user: 'someone' });
  const expected = `Claude Code-credentials-${crypto.createHash('sha256').update(dir).digest('hex').slice(0, 8)}`;
  assert.equal(slot.service, expected);
  assert.equal(keychainServiceFor(dir), expected);
  assert.notEqual(slot.service, 'Claude Code-credentials', 'never the default login');

  assert.equal(await slot.write({ claudeAiOauth: { accessToken: 'at-secret', refreshToken: 'rt-secret', expiresAt: 1 } }), true);
  const write = calls.at(-1);
  assert.deepEqual(write.args, ['-i']);
  assert.match(write.input, /^add-generic-password -U -a "someone" -s "Claude Code-credentials-[0-9a-f]{8}" -X "[0-9a-f]+"\n$/);
  for (const c of calls) assert.ok(!c.args.join(' ').includes('secret'), 'the token never reaches argv');

  const back = await slot.read();
  assert.equal(back.ok, true);
  assert.equal(back.refreshToken, 'rt-secret');
  assert.deepEqual(calls.at(-1).args, ['find-generic-password', '-a', 'someone', '-s', expected, '-w']);
  await slot.remove();
  assert.equal((await slot.read()).ok, false);
});

// ── the CLI's own login is only detected, never copied ──────────────────────

function detectorSetup({ claudeCli = null, profile = null, codexAuth = null } = {}) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'cli-login-detect-'));
  const accounts = createOfficialAccountStore({ root: path.join(dir, 'store') });
  const codexAuthFile = path.join(dir, 'codex-home', 'auth.json');
  if (codexAuth) {
    fs.mkdirSync(path.dirname(codexAuthFile), { recursive: true });
    fs.writeFileSync(codexAuthFile, JSON.stringify(codexAuth));
  }
  let profileCalls = 0;
  const detector = createCliLoginDetector({
    accounts, codexAuthFile,
    readClaudeCli: async () => claudeCli,
    fetchProfile: async () => { profileCalls += 1; if (!profile) throw new Error('offline'); return profile; },
  });
  return { dir, accounts, detector, profileCalls: () => profileCalls, done: () => fs.rmSync(dir, { recursive: true, force: true }) };
}

const jwt = p => `x.${Buffer.from(JSON.stringify(p)).toString('base64url')}.y`;
const codexLogin = (email, accountId, rt = 'rt-x') => ({
  auth_mode: 'chatgpt',
  tokens: { id_token: jwt({ email }), access_token: jwt({ exp: Math.floor(Date.now() / 1000) + 3600 }), refresh_token: rt, account_id: accountId },
});

test('claude: a signed-in CLI that the store does not have yields a reminder, and nothing is written', async () => {
  const t = detectorSetup({
    claudeCli: { ok: true, accessToken: 'at-cli', refreshToken: 'rt-cli', expiresAt: Date.now() + 3600e3 },
    profile: { email: 'me@example.com', account_uuid: 'uuid-me' },
  });
  try {
    await t.detector.detect();
    assert.deepEqual(t.detector.status('claude'), { loggedIn: true, email: 'me@example.com', inStore: false });
    assert.equal(t.accounts.listClaudeAccounts().length, 0, 'the CLI login is never copied into the store');
    await t.detector.detect();
    assert.equal(t.profileCalls(), 1, 'one profile lookup per CLI token');

    // A copy of that login does not count — it still needs its own sign-in.
    const { id: copyId } = t.accounts.createClaudeAccount({ label: '' });
    t.accounts.writeClaudeCredential(copyId, { access_token: 'at-cli', refresh_token: 'rt-cli', account_uuid: 'uuid-me', source: 'cli-import' });
    assert.equal(t.detector.status('claude').inStore, false);

    // The user signs in here: the reminder goes away.
    const { id } = t.accounts.createClaudeAccount({ label: '' });
    t.accounts.writeClaudeCredential(id, { access_token: 'at-own', refresh_token: 'rt-own', account_uuid: 'uuid-me', email: 'me@example.com', source: 'login' });
    assert.equal(t.detector.status('claude').inStore, true);
  } finally { t.done(); }
});

test('claude: no CLI login, or an unknown identity with an account already signed in, means no reminder', async () => {
  const none = detectorSetup({ claudeCli: { ok: false } });
  try {
    await none.detector.detect();
    assert.deepEqual(none.detector.status('claude'), { loggedIn: false });
  } finally { none.done(); }

  const offline = detectorSetup({ claudeCli: { ok: true, accessToken: 'at-cli', expiresAt: Date.now() + 3600e3 }, profile: null });
  try {
    await offline.detector.detect();
    assert.equal(offline.detector.status('claude').inStore, false, 'nothing signed in: remind');
    const { id } = offline.accounts.createClaudeAccount({ label: '' });
    offline.accounts.writeClaudeCredential(id, { access_token: 'at-own', refresh_token: 'rt-own', email: 'other@example.com' });
    assert.equal(offline.detector.status('claude').inStore, true, 'identity unknown but an account exists: stay quiet');
  } finally { offline.done(); }
});

test('codex: the reminder matches on account_id AND email; an API-key auth.json is not a login', async () => {
  const t = detectorSetup({ codexAuth: codexLogin('me@example.com', 'ws-1') });
  try {
    assert.deepEqual(t.detector.status('codex'), { loggedIn: true, email: 'me@example.com', inStore: false });
    const write = (email, rt) => {
      const { id } = t.accounts.createCodexAccount({ label: '' });
      fs.mkdirSync(path.dirname(t.accounts.codexAuthFile(id)), { recursive: true });
      fs.writeFileSync(t.accounts.codexAuthFile(id), JSON.stringify(codexLogin(email, 'ws-1', rt)));
    };
    write('teammate@example.com', 'rt-t');
    assert.equal(t.detector.status('codex').inStore, false, 'same workspace, different person');
    write('me@example.com', 'rt-me');
    assert.equal(t.detector.status('codex').inStore, true);
  } finally { t.done(); }

  const key = detectorSetup({ codexAuth: { OPENAI_API_KEY: 'sk-x' } });
  try { assert.deepEqual(key.detector.status('codex'), { loggedIn: false }); } finally { key.done(); }
});

test('codex: a copy is skipped by the refresher until its own `codex login` rewrites auth.json', async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'codex-copy-'));
  try {
    const accounts = createOfficialAccountStore({ root: path.join(dir, 'store') });
    const { id } = accounts.createCodexAccount({ label: '' });
    const file = accounts.codexAuthFile(id);
    fs.mkdirSync(path.dirname(file), { recursive: true });
    fs.writeFileSync(file, JSON.stringify(codexLogin('me@example.com', 'ws-1', 'rt-cli')));
    const importedAt = new Date(Date.now() + 60e3); // the copy's file predates the tag
    accounts.writeCodexMeta(id, { source: 'cli-import', importedAt: importedAt.toISOString() });
    let checks = 0;
    const supervisor = createCodexAccountRefreshSupervisor({ accounts, makeRefresher: () => ({ check: async () => { checks += 1; return { outcome: 'fresh' }; }, status: () => ({}) }) });
    assert.equal(accounts.listCodexAccounts()[0].cliCopy, true);
    assert.deepEqual((await supervisor.checkAll('test')).map(r => r.outcome), ['cli_copy']);
    assert.equal(checks, 0);

    // `codex login` with CODEX_HOME=<account dir> rewrites auth.json later on.
    fs.writeFileSync(file, JSON.stringify(codexLogin('me@example.com', 'ws-1', 'rt-own')));
    const later = new Date(importedAt.getTime() + 10e3);
    fs.utimesSync(file, later, later);
    assert.equal(accounts.listCodexAccounts()[0].cliCopy, false);
    assert.deepEqual((await supervisor.checkAll('test')).map(r => r.outcome), ['fresh']);
    assert.equal(checks, 1);
  } finally { fs.rmSync(dir, { recursive: true, force: true }); }
});

// ── staggering: two triggers, one rotation ───────────────────────────────────
// Boot, periodic and manual checks all decide independently whether an account is
// due. Nothing but the refresher's own decline cooldown used to stand between
// them, and a *successful* rotation cleared that cooldown — so the only thing
// keeping a second trigger off the same single-use refresh token was the new
// expiry landing outside the buffer, which is not something multicc controls.

test('an autonomous check inside the gap is staggered, and spawns no CLI', async () => {
  // A CLI that cannot rotate, so the account stays due and the next check really
  // would reach the slot again; deferCooldownMs 0 takes the refresher's own
  // 90s decline cooldown out of the way so the gap is the only thing left.
  // The clock is driven by hand: a due account's *first* check is already spread
  // by its cadence phase, which has to be stepped over before the gate itself is
  // what is on trial.
  const GAP = MIN;
  let clock = Date.now();
  const t = await setup({ env: { FAKE_CLAUDE_MODE: 'fail' }, supervisor: { now: () => clock, minCheckGapMs: GAP, deferCooldownMs: 0 } });
  try {
    const due = t.addAccount('alice', 3 * MIN);   // inside the 6 min buffer
    t.addAccount('bob', 60 * MIN);                // nowhere near it
    const outcomes = results => new Map(results.map(r => [r.accountId, r.outcome]));
    const phase = accountPhaseMs(due, GAP);

    // First sight only takes the account's place in the cadence; the ladder waits
    // for that slice, then runs.
    assert.equal(outcomes(await t.supervisor.checkAll('periodic')).get(due),
      phase === 0 ? 'deferred' : 'staggered', 'first sight is spaced');
    clock += phase + 1;                           // its slice arrives

    const first = outcomes(await t.supervisor.checkAll('periodic'));
    assert.equal(first.get(due), 'deferred');
    assert.deepEqual([...first.values()].filter(o => o === 'fresh'), ['fresh']);
    const spawned = t.calls().length;
    assert.ok(spawned > 0, 'the due account did reach the slot');

    const second = await t.supervisor.checkAll('periodic');
    assert.equal(outcomes(second).get(due), 'staggered',
      'the same tick lands again: held back');
    assert.equal(second.find(r => r.accountId === due).retryInMs > 0, true);
    assert.equal(outcomes(second).get([...outcomes(second).keys()].find(id => id !== due)), 'fresh',
      'while the cheap fresh account is unaffected');
    assert.equal(t.calls().length, spawned, 'the spacing gate is upstream of the CLI');

    // A manual check was never staggered away — an operator asking directly gets
    // an answer, and leaving the stamp behind is what holds the tick back after.
    await t.supervisor.checkAccount(due, 'manual');
    assert.ok(t.calls().length > spawned, 'a manual check still runs');
    assert.equal(outcomes(await t.supervisor.checkAll('periodic')).get(due), 'staggered',
      'and the tick behind it is held back by the manual check that just ran');
    assert.equal(typeof t.supervisor.status(due).lastCheckAt, 'number', 'the gate state is inspectable');

    // Control: with the gap switched off the very same second check reaches the
    // slot again — so it is the gate that held it back, not the account turning
    // fresh or the CLI suddenly agreeing to rotate.
    const unspaced = createClaudeAccountRefreshSupervisor({
      accounts: t.accounts, platform: 'linux', claudeBin: t.bin, extraEnv: t.env, user: 'tester',
      isEnabled: () => true, now: () => clock, minCheckGapMs: 0, deferCooldownMs: 0,
    });
    assert.deepEqual(
      (await unspaced.checkAll('periodic')).filter(r => r.accountId === due).map(r => r.outcome),
      ['deferred'],
    );
    assert.ok(t.calls().length > spawned + 1, 'and it does spawn the CLI');
  } finally { await t.done(); }
});

test('by default one cadence is one attempt: the gap is never below the interval', async () => {
  // A default gap below the cadence would be inert against the periodic tick —
  // which is half of what the gate is for — so the two are pinned together here.
  let clock = Date.now();
  const t = await setup({ env: { FAKE_CLAUDE_MODE: 'fail' }, supervisor: { now: () => clock, deferCooldownMs: 0 } });
  try {
    const due = t.addAccount('alice', 3 * MIN);
    const outcome = results => results.find(r => r.accountId === due).outcome;
    const phase = accountPhaseMs(due, 2 * MIN);
    await t.supervisor.checkAll('periodic');      // first sight, spaced
    clock += phase + 1;                           // past that slice
    assert.equal(outcome(await t.supervisor.checkAll('periodic')), 'deferred');
    const spawned = t.calls().length;
    assert.equal(outcome(await t.supervisor.checkAll('periodic')), 'staggered',
      'a second tick inside the 2 min cadence is held back with default options');
    assert.equal(t.calls().length, spawned);
  } finally { await t.done(); }
});

test('each account occupies its own slice of the cadence, and always the same one', () => {
  const W = 2 * MIN;
  const ids = ['0f1e2d3c4b5a6978', 'aabbccddeeff0011', '1234567890abcdef', 'ffffffffffffffff', '9c8b7a6f5e4d3c2b'];
  const phases = ids.map(id => accountPhaseMs(id, W));
  for (const phase of phases) assert.ok(phase >= 0 && phase < W, `outside the cadence: ${phase}`);
  assert.equal(new Set(phases).size, ids.length, 'distinct accounts land on distinct slices');
  assert.deepEqual(phases, ids.map(id => accountPhaseMs(id, W)), 'and always on the same slice');
  assert.equal(accountPhaseMs(ids[0], 0), 0, 'no window, no offset');
  assert.equal(accountPhaseMs(ids[0], -5), 0);
});

test('accounts that lapse together do not fan their ladders out in one burst', async () => {
  // The restart case: the in-memory stamps are gone and every account is due at
  // once, so without a phase they would each seed a slot and run a CLI ladder in
  // the same second. The clock is driven by hand, so what the sweep may touch is
  // decided by each account's own phase rather than by the wall clock.
  const GAP = 2 * MIN;
  let clock = Date.now();
  const t = await setup({ env: { FAKE_CLAUDE_MODE: 'fail' }, supervisor: { now: () => clock, minCheckGapMs: GAP, deferCooldownMs: 0 } });
  try {
    const ids = [t.addAccount('alice', 4 * MIN), t.addAccount('bob', 4 * MIN), t.addAccount('carol', 4 * MIN)];
    const phases = new Map(ids.map(id => [id, accountPhaseMs(id, GAP)]));
    const outcome = (results, id) => results.find(r => r.accountId === id).outcome;
    const launcher = id => phases.get(id) === 0;   // its slice is the head of the cadence
    assert.ok(Math.max(...phases.values()) > 0, 'the phases really are spread');

    const first = await t.supervisor.checkAll('periodic');
    for (const id of ids) {
      assert.equal(outcome(first, id), launcher(id) ? 'deferred' : 'staggered', `account ${id}`);
    }
    assert.ok(ids.some(id => outcome(first, id) === 'staggered'), 'the burst is broken up');
    assert.ok(t.calls().length <= 2, 'at most the one account whose slice arrived spawned a CLI');

    // A cadence later every slice has arrived, and each account runs once.
    clock += GAP + 1;
    const later = await t.supervisor.checkAll('periodic');
    for (const id of ids) assert.equal(outcome(later, id), 'deferred', `account ${id} by the next cadence`);
  } finally { await t.done(); }
});

test('the fresh short-circuit never consumes the gap', async () => {
  // Cheap reads above the gate (fresh / needs-login / no-expiry) must stay free:
  // a fresh account polled twice must answer `fresh` twice, not `staggered`.
  const t = await setup({ supervisor: { minCheckGapMs: 5 * MIN } });
  try {
    t.addAccount('alice', 60 * MIN);
    assert.deepEqual((await t.supervisor.checkAll('periodic')).map(r => r.outcome), ['fresh']);
    assert.deepEqual((await t.supervisor.checkAll('periodic')).map(r => r.outcome), ['fresh']);
    assert.equal(t.calls().length, 0, 'a fresh account spawns nothing');
  } finally { await t.done(); }
});

test('the periodic cadence is jittered inside its bound', () => {
  const nominal = 120_000;
  assert.equal(jitteredIntervalMs(nominal, 0.15, 0.5), nominal, 'the middle draw keeps the nominal cadence');
  assert.equal(jitteredIntervalMs(nominal, 0.15, 0), nominal - 18_000);
  assert.equal(jitteredIntervalMs(nominal, 0.15, 1), nominal + 18_000);
  // Never below a second, however short the interval or unlucky the draw.
  assert.equal(jitteredIntervalMs(1000, 0.15, 0), 1000);
  // No draw can silently double the cadence.
  for (let i = 0; i <= 20; i++) {
    const value = jitteredIntervalMs(nominal, 0.15, i / 20);
    assert.ok(value >= nominal - 18_000 && value <= nominal + 18_000, `draw ${i} out of band: ${value}`);
  }
});

// Frozen supervisor control flow is independent of the new native owner. Both
// worlds use synthetic credentials and an injected security runner only.
const frozenAccountRefresh = require('./helpers/frozen-b30/claude-accounts-refresh');
const nativeAccountRefresh = require('../src/native/binding').claudeAccountsRefresh;

test('Rust account refresh helpers retain the frozen public contract', () => {
  assert.deepEqual(Object.keys(nativeAccountRefresh).sort(), Object.keys(frozenAccountRefresh).sort());
  for (const dir of ['/tmp/a', '/tmp/e\u0301', '/tmp/é', '']) {
    assert.equal(nativeAccountRefresh.keychainServiceFor(dir), frozenAccountRefresh.keychainServiceFor(dir));
  }
  for (const id of ['a'.repeat(16), '账号', 42, undefined]) {
    for (const window of [0, -1, 1, 90000, '120000', 1.9, Infinity, NaN]) {
      assert.equal(nativeAccountRefresh.accountPhaseMs(id, window), frozenAccountRefresh.accountPhaseMs(id, window));
    }
  }
  for (const interval of [0, 1000, 120000, '120000']) for (const ratio of [0, 0.15, 1]) {
    for (const draw of [0, 0.5, 1, NaN]) {
      assert.equal(nativeAccountRefresh.jitteredIntervalMs(interval, ratio, draw), frozenAccountRefresh.jitteredIntervalMs(interval, ratio, draw));
    }
  }
  for (const USER of ['fixture', 'a.b_c-d', 'bad user', '测试']) {
    assert.equal(nativeAccountRefresh.keychainAccount({ USER }), frozenAccountRefresh.keychainAccount({ USER }));
  }
  assert.equal(Object.isFrozen(nativeAccountRefresh.DEFAULT_SCOPES), true);
  assert.throws(() => nativeAccountRefresh.createClaudeAccountRefreshSupervisor(), TypeError);
});

async function accountRefreshWorld(api, root, mode) {
  const id = 'a'.repeat(16), clock = 1700000000000;
  const home = path.join(root, 'claude', `${id}.home`);
  const events = [], items = new Map();
  let failWrite = mode === 'persist-failure';
  let data = {
    access_token: 'old-access', refresh_token: 'old-refresh',
    expired: new Date(clock + MIN).toISOString(), scopes: ['custom-scope'], subscription_type: 'pro',
  };
  const rotated = { claudeAiOauth: { accessToken: 'new-access', refreshToken: 'new-refresh', expiresAt: clock + 3600000, scopes: ['new-scope'], subscriptionType: 'max' } };
  const service = api.keychainServiceFor(home);
  if (mode === 'leftover') items.set(service, JSON.stringify(rotated));
  if (mode === 'older-leftover') items.set(service, JSON.stringify({ claudeAiOauth: { ...rotated.claudeAiOauth, expiresAt: clock } }));
  if (mode === 'fresh') data.expired = new Date(clock + 3600000).toISOString();
  if (mode === 'copy') data.source = 'cli-import';
  if (mode === 'no-expiry') data.expired = 'invalid';
  if (mode === 'needs-login') data.refresh_token = '';
  // The orphan sweep recognizes a live account by its on-disk record.
  fs.mkdirSync(path.dirname(home), { recursive: true, mode: 0o700 });
  fs.writeFileSync(path.join(path.dirname(home), id + '.json'), JSON.stringify(data), { mode: 0o600 });
  const run = async (file, args, opts) => {
    events.push(['run', file, args, opts]);
    const key = args[args.indexOf('-s') + 1];
    if (args[0] === 'find-generic-password') return { code: items.has(key) ? 0 : 44, stdout: items.get(key) || '' };
    if (args[0] === 'delete-generic-password') { items.delete(key); return { code: 0 }; }
    if (args[0] === '-i') {
      if (mode === 'seed-failure') return { code: 1 };
      const [, key, hex] = /-s "([^"]+)" -X "([0-9a-f]+)"/.exec(opts.input);
      items.set(key, Buffer.from(hex, 'hex').toString());
      return { code: 0 };
    }
    throw new Error('unexpected synthetic process');
  };
  const accounts = {
    root, claudeHomeDir: () => home, readClaudeCredential: () => data,
    listClaudeAccounts: () => [{ id, loggedIn: true }],
    writeClaudeCredential: (key, value) => {
      events.push(['persist', key, value]);
      if (failWrite) { failWrite = false; throw new Error('synthetic disk failure'); }
      data = { ...data, ...value };
    },
  };
  const status = mode === 'parked' ? { parked: { failureClass: 'rejected' } }
    : mode === 'cooldown' ? { retryAfter: clock + 5000 } : {};
  const options = {
    accounts, now: () => clock, platform: 'darwin', user: 'fixture', run,
    minCheckGapMs: mode === 'staggered' ? 90000 : 0,
    isEnabled: () => mode !== 'disabled',
    logger: Object.fromEntries(['info', 'warn', 'error'].map(level => [level, (...a) => events.push([level, ...a])])),
    makeRefresher: key => {
      events.push(['factory', key]);
      return { status: () => status, check: async reason => {
        events.push(['check', reason]);
        if (['rotated', 'persist-failure'].includes(mode)) items.set(service, JSON.stringify(rotated));
        if (mode === 'moved-refresh') items.set(service, JSON.stringify({ claudeAiOauth: { accessToken: 'old-access', refreshToken: 'moved', expiresAt: clock + MIN } }));
        if (mode === 'throw') throw new Error('synthetic CLI error');
        return { outcome: 'deferred', detail: 'fixture', step: 'probe' };
      } };
    },
  };
  const supervisor = api.createClaudeAccountRefreshSupervisor(options);
  // Construction fixes the factory even for accounts first refreshed later.
  options.makeRefresher = () => { throw new Error('replacement factory was used'); };
  assert.equal(Object.isFrozen(supervisor), true);
  const first = supervisor.checkAll(mode === 'staggered' ? 'periodic' : 'manual');
  assert.ok(first instanceof Promise);
  const results = [await first];
  if (mode === 'persist-failure') results.push(await supervisor.checkAccount(id));
  const snapshot = supervisor.status(id);
  const order = [];
  const rejected = supervisor.exclusive(id, () => { order.push('reject'); throw new Error('lock failure'); });
  const next = supervisor.exclusive(id, () => { order.push('next'); return 7; });
  await assert.rejects(rejected, /lock failure/);
  assert.equal(await next, 7);
  supervisor.stop();
  return { results, events, data, items: [...items], snapshot, order };
}

test('Rust supervisor matches frozen recovery, rollback, spacing and rejected-lock traces', async () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'b30-account-refresh-'));
  try {
    for (const mode of ['rotated', 'leftover', 'older-leftover', 'persist-failure', 'moved-refresh', 'throw', 'seed-failure', 'fresh', 'copy', 'no-expiry', 'needs-login', 'parked', 'cooldown', 'staggered', 'disabled']) {
      const expected = await accountRefreshWorld(frozenAccountRefresh, root, mode);
      const actual = await accountRefreshWorld(nativeAccountRefresh, root, mode);
      assert.deepEqual(actual, expected, mode);
      if (mode === 'persist-failure') {
        assert.deepEqual(actual.results.map(rows => Array.isArray(rows) ? rows : rows.outcome), [[], 'recovered']);
        assert.equal(actual.items.length, 0, 'failed adoption retained the slot for the next check');
      }
      if (mode === 'moved-refresh') assert.equal(actual.items.length, 1, 'the sole changed refresh token must survive');
    }
  } finally { fs.rmSync(root, { recursive: true, force: true }); }
});

test('Rust slot preserves large stdin fallback, command failure and Promise shape', async () => {
  async function world(api) {
    const calls = [];
    const slot = api.createCliCredentialSlot({ configDir: '/synthetic/slot', user: 'fixture', platform: 'darwin',
      run: async (...args) => { calls.push(args); return { code: 1 }; } });
    const pending = slot.write({ token: 'x'.repeat(5000) });
    assert.ok(pending instanceof Promise);
    const written = await pending;
    const read = await slot.read();
    const removed = await slot.remove();
    return { calls, written, read, removed };
  }
  assert.deepEqual(await world(nativeAccountRefresh), await world(frozenAccountRefresh));
});

test('Rust supervisor preserves timer mount order, idempotent start and pending boot after stop', async () => {
  async function world(api) {
    const saved = { setInterval: global.setInterval, clearInterval: global.clearInterval, setTimeout: global.setTimeout };
    const calls = [], callbacks = [];
    let nextId = 0;
    const timer = kind => (callback, ms) => {
      const id = ++nextId;
      calls.push([kind, id, ms]); callbacks.push(callback);
      return { id, unref: () => calls.push(['unref', id]) };
    };
    global.setInterval = timer('interval');
    global.setTimeout = timer('timeout');
    global.clearInterval = handle => calls.push(['clear', handle.id]);
    try {
      const supervisor = api.createClaudeAccountRefreshSupervisor({ accounts: {}, user: 'fixture',
        random: () => { calls.push(['random']); return 0.5; },
        isEnabled: () => { calls.push(['enabled']); return false; },
      });
      assert.equal(supervisor.start(), undefined);
      supervisor.start(); supervisor.stop(); supervisor.stop();
      await callbacks[1](); // the original boot timeout intentionally survives stop
      supervisor.start(); supervisor.stop();
      return calls;
    } finally { Object.assign(global, saved); }
  }
  assert.deepEqual(await world(nativeAccountRefresh), await world(frozenAccountRefresh));
});

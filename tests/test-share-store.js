'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const test = require('node:test');
const { createPaths } = require('../src/native/binding').appPaths;

test('a share link root is reduced to a bare http(s) origin', () => {
  const share = require('../src/native/binding').createSessionShareStore();

  assert.equal(share.normalizePublicBaseUrl(undefined), null);
  assert.equal(share.normalizePublicBaseUrl(''), null);
  assert.equal(share.normalizePublicBaseUrl('  '), null);
  assert.equal(share.normalizePublicBaseUrl('  https://mac.example-host.ts.net/  '), 'https://mac.example-host.ts.net');
  assert.equal(share.normalizePublicBaseUrl('http://192.168.1.10:3000'), 'http://192.168.1.10:3000');
  // 带路径的地址要归到根：/share/<token> 是拼在根上的，照收会把链接指到
  // 「/manage/share/<token>」这种根本不存在的地方。
  assert.equal(share.normalizePublicBaseUrl('https://abc.vicp.fun/manage'), 'https://abc.vicp.fun');

  for (const bad of ['not a url', 'ftp://files.example.test', 'javascript:alert(1)',
    'https://user:pw@share.example.test', `https://${'a'.repeat(3000)}.example.test`]) {
    assert.throws(() => share.normalizePublicBaseUrl(bad), /invalid share base url/,
      `must reject ${bad.slice(0, 40)}`);
  }
});

test('share create and revoke publish memory only after the durable write', () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-share-store-'));
  const previousDataDir = process.env.MULTICC_DATA_DIR;
  process.env.MULTICC_DATA_DIR = root;

  try {
    const share = require('../src/native/binding').createSessionShareStore();
    const file = createPaths({ dataDir: root }).sharesFile;

    assert.throws(
      () => share.create('session-a', { expiresAt: 'not-a-timestamp' }),
      /invalid share expiry/,
    );
    assert.throws(
      () => share.create('session-a', { password: 'x'.repeat(4097) }),
      /share password is too long/,
    );

    // A directory at the target path deterministically makes atomic rename
    // fail on every supported platform without relying on user permissions.
    fs.mkdirSync(file, { recursive: true });
    assert.throws(
      () => share.create('session-a', { access: 'view', label: 'first' }),
      error => !!error && typeof error.code === 'string',
    );
    assert.deepEqual(share.listForSession('session-a'), [],
      'failed create must not leave an in-memory-only share');

    fs.rmSync(file, { recursive: true, force: true });
    const created = share.create('session-a', { access: 'view', label: 'durable' });
    assert.equal(JSON.parse(fs.readFileSync(file, 'utf8'))[created.token].label, 'durable');
    const protectedShare = share.create('session-a', { access: 'view', password: 'pw' });
    assert.equal(share.verifyPassword(protectedShare.token, 'x'.repeat(4097)), false);

    fs.rmSync(file, { force: true });
    fs.mkdirSync(file);
    assert.throws(
      () => share.remove(created.token),
      error => !!error && typeof error.code === 'string',
    );
    assert.equal(share.get(created.token).token, created.token,
      'failed revoke must keep the last durable in-memory snapshot');

    fs.rmSync(file, { recursive: true, force: true });
    assert.equal(share.remove(created.token), true);
    assert.equal(share.get(created.token), null);
    const persisted = JSON.parse(fs.readFileSync(file, 'utf8'));
    assert.equal(Object.hasOwn(persisted, created.token), false);
    assert.equal(Object.hasOwn(persisted, protectedShare.token), true);
  } finally {
    if (previousDataDir === undefined) delete process.env.MULTICC_DATA_DIR;
    else process.env.MULTICC_DATA_DIR = previousDataDir;
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test('native share store matches the independently frozen legacy records and rollback contract', () => {
  const crypto = require('node:crypto');
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-share-diff-'));
  const oldDir = process.env.MULTICC_DATA_DIR;
  const oldNow = Date.now;
  const oldError = console.error;
  const oraclePath = require.resolve('./helpers/frozen-b30/share');
  const seed = {
    token: 'fixed-token', sessionId: 'session', access: 'operate', createdAt: 100,
    expiresAt: 200, label: null, publicBaseUrl: null,
    salt: '001122-text-salt', secret: '001122-text-secret',
    pwHash: crypto.scryptSync('密碼🔐', '001122-text-salt', 32).toString('hex'),
  };
  try {
    const results = [];
    for (const side of ['legacy', 'native']) {
      const dataDir = path.join(root, side);
      process.env.MULTICC_DATA_DIR = dataDir;
      const file = createPaths({ dataDir }).sharesFile;
      fs.mkdirSync(path.dirname(file), { recursive: true });
      fs.writeFileSync(file, JSON.stringify({ [seed.token]: seed }));
      delete require.cache[oraclePath];
      const store = side === 'legacy' ? require(oraclePath)
        : require('../src/native/binding').createSessionShareStore({ dataDir });
      Date.now = () => 200;
      const record = store.get(seed.token);
      assert.strictEqual(store.get(seed.token), record, 'get preserves record identity');
      const expectedCookie = crypto.createHmac('sha256', seed.secret).update(seed.token).digest('hex');
      assert.equal(store.authCookieValue(record), expectedCookie);
      assert.throws(() => store.authCookieValue({ token: seed.token }), TypeError);
      const savedSalt = record.salt;
      delete record.salt;
      try { assert.throws(() => store.verifyPassword(seed.token, 'password'), TypeError); }
      finally { record.salt = savedSalt; }
      assert.equal(store.verifyPassword(seed.token, '密碼🔐'), true);
      assert.equal(store.verifyPassword(seed.token, 'wrong'), false);
      assert.equal(store.verifyPassword(seed.token, 'x'.repeat(4097)), false);
      const before = store.publicRec(record);
      assert.deepEqual(store.access(seed.token, { cookies: { [store.cookieName(seed.token)]: expectedCookie } }),
        { access: 'operate', sessionId: 'session' });
      const messages = [{ role: 'system', content: 42, tools: [{ name: 'tool', input: { a: 1 }, secret: 'drop' }] }];
      const snapshot = store.createMessageShare('session', messages);
      const live = store.create('session');
      assert.equal(snapshot.access, 'view');
      assert.equal(store.get(snapshot.token).messages[0].role, 'assistant');
      assert.equal(store.get(snapshot.token).messages[0].content, '');
      fs.rmSync(file); fs.mkdirSync(file);
      console.error = () => {};
      assert.equal(store.removeForSession('session'), 0);
      assert.equal(store.get(live.token).token, live.token);
      Date.now = () => 201;
      assert.equal(store.get(seed.token), null, 'expiry strictly exceeds boundary');
      Date.now = () => 200;
      assert.strictEqual(store.get(seed.token), record, 'failed expiration retains prior snapshot');
      fs.rmSync(file, { recursive: true });
      assert.equal(store.removeForSession('session'), 2);
      assert.equal(store.get(snapshot.token).token, snapshot.token, 'message snapshot survives session removal');
      results.push({ before, messages: store.get(snapshot.token).messages,
        remaining: store.listForSession('session').map(({ token, ...r }) => r) });
    }
    assert.deepEqual(results[1], results[0]);
  } finally {
    Date.now = oldNow; console.error = oldError;
    delete require.cache[oraclePath];
    if (oldDir === undefined) delete process.env.MULTICC_DATA_DIR;
    else process.env.MULTICC_DATA_DIR = oldDir;
    fs.rmSync(root, { recursive: true, force: true });
  }
});

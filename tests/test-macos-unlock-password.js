'use strict';

// macos-unlock-password: Keychain-backed lock password store. The /usr/bin/security
// process is faked so tests never touch the real keychain and never print secrets.
const test = require('node:test');
const assert = require('node:assert/strict');
const { createUnlockPassword, SERVICE, MAX_PASSWORD_LENGTH } = require('../src/native/binding').macosUnlockPassword;

const AGENT_APP = '/Applications/MultiCC Agent.app';

function harness(scripted = {}) {
  const calls = [];
  const execFileFn = (file, args, opts, cb) => {
    calls.push({ file, args });
    const hit = scripted[args[0]];
    if (hit && hit.error) return cb(hit.error, hit.stdout || '', hit.stderr || '');
    return cb(null, (hit && hit.stdout) || '', (hit && hit.stderr) || '');
  };
  const make = (o = {}) => createUnlockPassword({
    platform: 'darwin', execFileFn, account: 'zhuanz', agentAppPath: AGENT_APP, ...o,
  });
  return { calls, execFileFn, make };
}

test('unlock password is mac-only and probes presence without asking for the secret', async () => {
  const h = harness({ 'find-generic-password': { stdout: 'keychain: "login"\n' } });
  const linux = createUnlockPassword({ platform: 'linux', execFileFn: h.execFileFn });
  assert.equal(linux.isAvailable(), false);
  assert.equal(await linux.hasPassword(), false);

  const up = h.make();
  assert.equal(await up.hasPassword(), true);
  assert.equal(h.calls[0].file, '/usr/bin/security');
  assert.equal(h.calls[0].args[0], 'find-generic-password');
  assert.equal(h.calls[0].args.includes('-w'), false, 'presence probe never fetches the value');

  const missing = harness({ 'find-generic-password': { error: Object.assign(new Error('not found'), { code: 44 }), stderr: 'item not found' } });
  assert.equal(await missing.make().hasPassword(), false);
});

test('default keychain ACL authorizes the global Applications bundle and honors an explicit override', async t => {
  const previous = process.env.MULTICC_AGENT_APP;
  t.after(() => {
    if (previous === undefined) delete process.env.MULTICC_AGENT_APP;
    else process.env.MULTICC_AGENT_APP = previous;
  });
  const h = harness();
  delete process.env.MULTICC_AGENT_APP;
  await createUnlockPassword({ platform: 'darwin', execFileFn: h.execFileFn, account: 'test' }).setPassword('fixture-value');
  assert.equal(h.calls[0].args[h.calls[0].args.indexOf('-T') + 1], AGENT_APP);
  process.env.MULTICC_AGENT_APP = '/custom/MultiCC Agent.app';
  await createUnlockPassword({ platform: 'darwin', execFileFn: h.execFileFn, account: 'test' }).setPassword('fixture-value');
  assert.equal(h.calls[1].args[h.calls[1].args.indexOf('-T') + 1], process.env.MULTICC_AGENT_APP);
});

test('unlock password stores with add-generic-password -U and rejects invalid input', async () => {
  const h = harness();
  const up = h.make();
  await up.setPassword('s3cret');
  const add = h.calls.find(c => c.args[0] === 'add-generic-password');
  assert.ok(add);
  assert.ok(add.args.includes('-U'));
  assert.ok(add.args.includes('-s') && add.args.includes(SERVICE));
  assert.ok(add.args.includes('-a') && add.args.includes('zhuanz'));
  assert.ok(add.args.includes('-w') && add.args.includes('s3cret'));
  // 钥匙串默认只信任创建条目的应用（security(1)），不把 Agent 写进 ACL 的话
  // 它读一次就弹一次系统授权框（锁屏时点不到 → Agent 卡死）。
  const t = add.args.indexOf('-T');
  assert.ok(t > -1, 'agent app is pre-authorized in the item ACL');
  assert.equal(add.args[t + 1], AGENT_APP);

  await assert.rejects(() => up.setPassword(''), /password is required/);
  await assert.rejects(() => up.setPassword('x'.repeat(MAX_PASSWORD_LENGTH + 1)), /too long/);

  // 失败消息只带安全 detail，绝不回显密码本身。
  const failing = harness({
    'add-generic-password': { error: new Error('EACCES'), stderr: 'errSecInteractionNotAllowed' },
  });
  const error = await failing.make().setPassword('topsecret').catch(e => e);
  assert.match(error.message, /未能保存/);
  assert.ok(!String(error.message).includes('topsecret'));
});

test('unlock password clears via delete-generic-password and tolerates a missing entry', async () => {
  const h = harness({ 'delete-generic-password': { error: Object.assign(new Error('not found'), { code: 44 }) } });
  const up = h.make();
  await up.clearPassword();
  assert.equal(h.calls[0].args[0], 'delete-generic-password');

  const linux = createUnlockPassword({ platform: 'linux', execFileFn: h.execFileFn });
  await linux.clearPassword();
  assert.equal(h.calls.length, 1, 'non-macOS clear is a no-op');
});
test('keychain failures are errors, never absent credentials or successful deletion', async () => {
  const h = harness({ 'find-generic-password': { error: new Error('denied') }, 'delete-generic-password': { error: new Error('denied') } });
  await assert.rejects(h.make().hasPassword(), /无法读取/);
  await assert.rejects(h.make().clearPassword(), /未能删除/);
});

test('cb0263ed differential: UTF-16 length and exact keychain exit code', async () => {
  const { compareLeaf, outcome } = require('./helpers/compare-ten-leaves');
  await compareLeaf('macos-unlock-password.js', async ({ createUnlockPassword }) => {
    const calls = [];
    let code;
    const port = createUnlockPassword({ platform: 'darwin', account: 'fixture', agentAppPath: '/stub',
      execFileFn(file, args, opts, cb) {
        calls.push([file, args[0], args.includes('-w'), opts.timeout]);
        cb(code === undefined ? null : { code });
      } });
    const results = [];
    for (const value of [undefined, '', '😀'.repeat(1024), '😀'.repeat(1024) + 'x']) {
      results.push(await outcome(() => port.setPassword(value)));
    }
    for (code of [44, '44', 3, undefined]) {
      results.push(await outcome(port.hasPassword), await outcome(port.clearPassword));
    }
    return { calls, results };
  }, require('../src/native/binding').macosUnlockPassword);
});

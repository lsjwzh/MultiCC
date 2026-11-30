'use strict';

// agy 账号存储在 native/core/src/agy_accounts.rs，规则本身由 Rust 单测钉住。
// 这里只测 Node 边界上剩下的两件事：
//   * `accountEnv()` 经原生模块读活动账号，且不改写任何存储规则；
//   * 登录环境变量白名单与厂商登录流程表。
// 任何账号读写逻辑重新长回 JS，都会先在这里露出来。

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

const { accountEnv, hasAccount } = require('../src/native/binding').agyAccounts;

const REAL_HOME = process.env.HOME;

function tempHome(tag) {
  return fs.mkdtempSync(path.join(os.tmpdir(), `agy-accounts-${tag}-`));
}

function writeJson(file, value) {
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, JSON.stringify(value));
}

const ROOT = ['.multicc', 'official-accounts', 'agy'];

function accountRoot(home) {
  return path.join(home, ...ROOT);
}

function accountHome(home, id) {
  return path.join(accountRoot(home), `${id}.home`);
}

/// 直接按 Rust 的磁盘布局造状态：账号目录 + `<id>.json` 元数据。
function createAccount(home, id, label = '工作号') {
  const dir = accountHome(home, id);
  fs.mkdirSync(path.join(dir, '.gemini'), { recursive: true });
  writeJson(path.join(accountRoot(home), `${id}.json`), {
    id, label, createdAt: 1, source: 'created',
  });
  return dir;
}

function setActive(home, id) {
  writeJson(path.join(accountRoot(home), 'active.json'), { id });
}

test.afterEach(() => {
  if (REAL_HOME === undefined) delete process.env.HOME;
  else process.env.HOME = REAL_HOME;
});

test('no pin leaves HOME untouched', () => {
  const home = tempHome('unpinned');
  createAccount(home, '0123456789abcdef');
  assert.equal(accountEnv(home), null);
});

function expectedAccountEnv(dir) {
  if (process.platform === 'linux') {
    return {
      HOME: dir,
      XDG_CONFIG_HOME: path.join(dir, '.config'),
      XDG_DATA_HOME: path.join(dir, '.local', 'share'),
      XDG_CACHE_HOME: path.join(dir, '.cache'),
      DBUS_SESSION_BUS_ADDRESS: '',
      GNOME_KEYRING_CONTROL: '',
      GNOME_KEYRING_PID: '',
    };
  }
  if (process.platform === 'win32') {
    return {
      HOME: dir,
      USERPROFILE: dir,
      APPDATA: path.join(dir, 'AppData', 'Roaming'),
      LOCALAPPDATA: path.join(dir, 'AppData', 'Local'),
    };
  }
  return { HOME: dir };
}

test('the active account is read through the native module', () => {
  const home = tempHome('pinned');
  const id = '0123456789abcdef';
  const dir = createAccount(home, id);
  setActive(home, id);
  assert.deepEqual(accountEnv(home), expectedAccountEnv(dir));
});

test('a missing account directory is not a pin', () => {
  const home = tempHome('missing');
  const id = '0123456789abcdef';
  writeJson(path.join(accountRoot(home), `${id}.json`), { id, label: 'x', createdAt: 1 });
  setActive(home, id);
  assert.equal(accountEnv(home), null);
});

test('a malformed id in active.json is not a pin', () => {
  const home = tempHome('malformed');
  const dir = path.join(accountRoot(home), '..', '..', 'escape');
  fs.mkdirSync(dir, { recursive: true });
  writeJson(path.join(accountRoot(home), 'active.json'), { id: '../../escape' });
  assert.equal(accountEnv(home), null);
});

test('an empty HOME is not a pin', () => {
  assert.equal(accountEnv(''), null);
  assert.throws(
    () => accountEnv('', '0123456789abcdef'),
    error => error.code === 'AGY_ACCOUNT_MISSING',
  );
});

test('explicit accountId overrides global active and fails closed when missing', () => {
  const home = tempHome('binding');
  const firstId = '0123456789abcdef';
  const secondId = 'fedcba9876543210';
  const firstDir = createAccount(home, firstId, '一号');
  const secondDir = createAccount(home, secondId, '二号');
  setActive(home, firstId);

  assert.equal(hasAccount(firstId, home), true);
  assert.equal(hasAccount(secondId, home), true);
  assert.equal(hasAccount('ffffffffffffffff', home), false);
  assert.equal(hasAccount('../../etc', home), false);

  assert.deepEqual(accountEnv(home, null), expectedAccountEnv(firstDir));
  assert.deepEqual(accountEnv(home, secondId), expectedAccountEnv(secondDir));
  assert.throws(
    () => accountEnv(home, 'ffffffffffffffff'),
    error => error.code === 'AGY_ACCOUNT_MISSING' && /重新选择账户/.test(error.message),
  );
  assert.throws(
    () => accountEnv(home, '../../etc'),
    error => error.code === 'AGY_ACCOUNT_MISSING',
  );
});

test('login env may pin HOME and nothing else', () => {
  const { sanitizeLoginEnv } = require('../src/native/binding').officialAccounts;
  assert.deepEqual(
    sanitizeLoginEnv({ HOME: '/tmp/acc' }, 'agy-login'),
    { ok: true, env: { HOME: '/tmp/acc' } },
  );
  assert.equal(sanitizeLoginEnv({ HOME: 'relative/path' }, 'agy-login').ok, false);
  assert.equal(sanitizeLoginEnv({ HOME: '/tmp/a\nb' }, 'agy-login').ok, false);
  // Keys outside the allowlist are dropped, never passed to the shell.
  assert.deepEqual(
    sanitizeLoginEnv({ HOME: '/tmp/acc', PATH: '/bin' }, 'agy-login').env,
    { HOME: '/tmp/acc' },
  );
  assert.equal(sanitizeLoginEnv({ HOME: '/tmp/acc' }, null).ok, false);
});

test('agy is a whitelisted interactive login flow', () => {
  const { vendorLoginForCli, cliForLoginFlow, vendorLoginTerminalCmd } =
    require('../src/native/binding').getVendorLogin();
  const spec = vendorLoginForCli('agy');
  assert.equal(spec.loginFlow, 'agy-login');
  assert.equal(cliForLoginFlow('agy-login'), 'agy');
  assert.equal(vendorLoginTerminalCmd('agy-login', { agy: '/opt/homebrew/bin/agy' }), '/opt/homebrew/bin/agy');
});

test('the bridge no longer carries an account-home flag', () => {
  const { parseArgs } = require('./helpers/native-acp-bridge');
  // HOME 由父进程的 buildChildEnv 钉好，桥进程继承即可。
  const options = parseArgs(['--agent-bin', 'agy', '--', 'hi']);
  assert.equal('accountHome' in options, false);
});

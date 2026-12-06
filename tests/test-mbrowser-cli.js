'use strict';

// Black-box CLI contract tests for the native Rust mbrowser (via the shell
// wrapper `skills/multicc-browser/bin/mbrowser` -> `multicc-gateway mbrowser`).
// Pure unit tests for argument parsing, snapshot rendering, keys, gateway and
// cookie seeding live in `native/mbrowser/src/tests.rs`.

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { spawn, spawnSync } = require('node:child_process');

const ROOT = path.resolve(__dirname, '..');
const MBROWSER = path.join(ROOT, 'skills', 'multicc-browser', 'bin', 'mbrowser');

const TEMP = fs.mkdtempSync(path.join(os.tmpdir(), 'mbrowser-cli-'));
process.on('exit', () => { try { fs.rmSync(TEMP, { recursive: true, force: true }); } catch (_) { /* ignore */ } });

const CHILD_ENV = {
  ...process.env,
  MULTICC_DATA_DIR: path.join(TEMP, 'state'),
  MBROWSER_PROFILES_DIR: path.join(TEMP, 'profiles'),
  MBROWSER_PROFILE: '',
  MULTICC_SESSION_ID: '',
  MBROWSER_MAIN_USER_DATA_DIR: path.join(TEMP, 'main-chrome'),
  MULTICC_CDP_DIR: path.join(TEMP, 'cdpd'),
  MULTICC_BASE_URL: 'http://127.0.0.1:9',
  MBROWSER_ISO_DATA_ROOT: path.join(TEMP, 'plugins-data'),
};

function run(args, env = {}) {
  return spawnSync(MBROWSER, args, {
    encoding: 'utf8',
    timeout: 60000,
    env: { ...CHILD_ENV, ...env },
  });
}

test('--help and --version succeed; usage failures exit 2', () => {
  const help = run(['--help']);
  assert.equal(help.status, 0, help.stderr);
  assert.match(help.stdout, /^usage: mbrowser <command>/);
  assert.equal(run(['help']).status, 0);

  const version = run(['--version']);
  assert.equal(version.status, 0, version.stderr);
  assert.match(version.stdout.trim(), /^mbrowser [0-9a-f]{12} \(rust\)$/);
  assert.equal(version.stdout.trim().includes('\n'), false);

  const noArgs = run([]);
  assert.equal(noArgs.status, 2);
  assert.match(noArgs.stdout, /^usage: mbrowser/);

  const unknown = run(['bogus']);
  assert.equal(unknown.status, 2);
  assert.match(unknown.stderr, /unknown command "bogus"/);
  assert.match(unknown.stderr, /usage: mbrowser/);

  const unknownFlag = run(['open', '--headlesss', 'https://a.test']);
  assert.equal(unknownFlag.status, 2);
  assert.match(unknownFlag.stderr, /unknown flag --headlesss/);

  const badName = run(['status', '../evil']);
  assert.equal(badName.status, 2);
  assert.match(badName.stderr, /invalid profile name/);
});

test('lifecycle commands that need no daemon report instead of failing', () => {
  const status = run(['status', 'ghost']);
  assert.equal(status.status, 0);
  assert.match(status.stdout, /profile ghost: daemon down/);

  const stop = run(['stop', 'ghost']);
  assert.equal(stop.status, 0);
  assert.match(stop.stdout, /profile ghost: already stopped/);

  const missing = run(['start', 'ghost']);
  assert.equal(missing.status, 1);
  assert.match(missing.stderr, /not_created/);
  assert.match(missing.stderr, /--create/);
  assert.equal(fs.existsSync(path.join(CHILD_ENV.MULTICC_DATA_DIR, 'browser', 'profiles', 'ghost.json')), false,
    'a refused start writes no profile config');

  const unattached = run(['attach', 'ghost']);
  assert.equal(unattached.status, 2);
  assert.match(unattached.stderr, /attach needs --cdp-url/);

  const remote = run(['attach', 'ghost', '--cdp-url', 'http://10.1.2.3:9222']);
  assert.equal(remote.status, 2);
  assert.match(remote.stderr, /loopback/);
  assert.equal(fs.existsSync(path.join(CHILD_ENV.MULTICC_DATA_DIR, 'browser', 'profiles', 'ghost.json')), false,
    'a rejected attach writes no profile config');
});

test('a page command never mints a profile just because -p was mistyped', () => {
  const stateFile = path.join(CHILD_ENV.MULTICC_DATA_DIR, 'browser', 'profiles', 'ghost2.json');
  const profileDir = path.join(CHILD_ENV.MBROWSER_PROFILES_DIR, 'ghost2');

  const evalRun = run(['eval', '1+1', '-p', 'ghost2']);
  assert.equal(evalRun.status, 1, evalRun.stdout);
  assert.match(evalRun.stderr, /not_created/);
  assert.match(evalRun.stderr, /--create/);
  assert.equal(fs.existsSync(stateFile), false, 'no profile config is written');
  assert.equal(fs.existsSync(profileDir), false, 'no user-data-dir is created');
  assert.equal(evalRun.stdout.includes('tab'), false, 'no daemon ever answered');

  const pingRun = run(['ping', '-p', 'ghost2']);
  assert.equal(pingRun.status, 1);
  assert.match(pingRun.stderr, /does not exist/);
  assert.equal(fs.existsSync(profileDir), false);

  const bareRef = run(['click', '--ref', '-p', 'ghost2']);
  assert.equal(bareRef.status, 2);
  assert.match(bareRef.stderr, /flag --ref needs a value/);

  const bareOut = run(['screenshot', '--out', '--json']);
  assert.equal(bareOut.status, 2);
  assert.match(bareOut.stderr, /flag --out needs a value/);

  const bareText = run(['wait', '--text']);
  assert.equal(bareText.status, 2);
  assert.match(bareText.stderr, /flag --text needs a value/);
});

test('--json emits a single machine-readable document', () => {
  const profiles = run(['profiles', '--json']);
  assert.equal(profiles.status, 0, profiles.stderr);
  const parsed = JSON.parse(profiles.stdout);
  assert.deepEqual(parsed.profiles.map(profile => [profile.name, profile.kind]), [['main', 'main']]);
  assert.equal(parsed.profiles[0].userDataDir, CHILD_ENV.MBROWSER_MAIN_USER_DATA_DIR);
  assert.equal(parsed.profiles[0].headed, false, 'the user\'s own window is never reported as one of ours');
  assert.equal(typeof parsed.text, 'string');

  const doctor = run(['doctor', '--json']);
  assert.equal(doctor.status, 0, doctor.stderr);
  const report = JSON.parse(doctor.stdout);
  assert.equal(report.runtime, 'rust');
  assert.equal(typeof report.version, 'string');
  assert.ok(Array.isArray(report.candidates));
  assert.equal(report.profiles.length, 1);
  assert.equal(report.main.debuggable, false);
  assert.equal(report.gateway.running, false);

  const text = run(['doctor']);
  assert.equal(text.status, 0, text.stderr);
  assert.match(text.stdout, new RegExp(`state: ${CHILD_ENV.MULTICC_DATA_DIR.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}`));
  assert.match(text.stdout, new RegExp(`profiles-root: ${CHILD_ENV.MBROWSER_PROFILES_DIR.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}`));
});

test('站点索引仅保留域名、过滤失效 Profile，标签重复更新且查询不会启动浏览器', () => {
  const env = { MULTICC_DATA_DIR: path.join(TEMP, 'registry-state'), MBROWSER_PROFILES_DIR: path.join(TEMP, 'registry-profiles') };
  fs.mkdirSync(path.join(env.MBROWSER_PROFILES_DIR, 'work'), { recursive: true });
  fs.mkdirSync(path.join(env.MBROWSER_PROFILES_DIR, 'personal'), { recursive: true });
  assert.equal(run(['sites', '--json'], env).status, 0);
  assert.equal(fs.existsSync(path.join(env.MULTICC_DATA_DIR, 'browser', 'run')), false);
  const result = run(['tag', 'work', '--domain', 'https://user:secret@www.Example.com/private?token=hidden#secret', '--label', '工作账号', '--json'], env);
  assert.equal(result.status, 0, result.stderr);
  assert.equal(JSON.parse(result.stdout).domain, 'www.example.com');
  assert.equal(run(['tag', 'work', '--domain', 'www.example.com', '--label', '新标签'], env).status, 0);
  assert.equal(run(['tag', 'personal', '--domain', 'www.example.com'], env).status, 0);
  let sites = JSON.parse(run(['sites', 'www.example.com', '--json'], env).stdout);
  assert.equal(sites.candidates.length, 2);
  assert.equal(sites.candidates.find(entry => entry.profile === 'work').label, '新标签');
  assert.equal(JSON.parse(run(['sites', 'example.com', '--json'], env).stdout).candidates.length, 0, '不同子域名不可混用账号');
  const file = path.join(env.MULTICC_DATA_DIR, 'browser', 'sites.json');
  const raw = fs.readFileSync(file, 'utf8');
  assert.equal(/private|token|secret|hidden|user:/.test(raw), false, raw);
  assert.equal(fs.statSync(file).mode & 0o777, 0o600);
  fs.rmSync(path.join(env.MBROWSER_PROFILES_DIR, 'personal'), { recursive: true });
  sites = JSON.parse(run(['sites', 'www.example.com', '--json'], env).stdout);
  assert.deepEqual(sites.candidates.map(entry => entry.profile), ['work']);
  assert.equal(run(['tag', 'ghost', '--domain', 'example.com'], env).status, 1);
  assert.equal(run(['tag', 'work', '--domain', 'file:///tmp/secret'], env).status, 2);
  assert.equal(run(['sites', 'data:text/plain,secret'], env).status, 2);
  assert.equal(fs.existsSync(path.join(env.MBROWSER_PROFILES_DIR, 'ghost')), false);
  assert.equal(fs.existsSync(path.join(env.MULTICC_DATA_DIR, 'browser', 'run')), false);
});

test('站点登记并发写入保留所有账号，损坏文件不会被覆盖', async () => {
  const env = { ...CHILD_ENV, MULTICC_DATA_DIR: path.join(TEMP, 'parallel-state'), MBROWSER_PROFILES_DIR: path.join(TEMP, 'parallel-profiles') };
  const names = Array.from({ length: 12 }, (_, i) => `account-${i}`);
  for (const name of names) fs.mkdirSync(path.join(env.MBROWSER_PROFILES_DIR, name), { recursive: true });
  await Promise.all(names.map(name => new Promise((resolve, reject) => {
    const child = spawn(MBROWSER, ['tag', name, '--domain', 'same.example', '--label', name], { env, stdio: ['ignore', 'ignore', 'pipe'] });
    let error = '';
    child.stderr.on('data', chunk => { error += chunk; });
    child.on('error', reject);
    child.on('exit', code => code === 0 ? resolve() : reject(new Error(error)));
  })));
  const sites = JSON.parse(run(['sites', 'same.example', '--json'], env).stdout);
  assert.deepEqual(sites.candidates.map(entry => entry.profile).sort(), names.sort());
  const file = path.join(env.MULTICC_DATA_DIR, 'browser', 'sites.json');
  assert.equal(fs.existsSync(`${file}.lock`), false);
  fs.writeFileSync(file, '{broken');
  assert.equal(run(['tag', names[0], '--domain', 'same.example'], env).status, 1);
  assert.equal(fs.readFileSync(file, 'utf8'), '{broken');
  assert.equal(fs.existsSync(`${file}.lock`), false);
});

test('SKILL.md preserves the no-focus-stealing contract and native Rust description', () => {
  const skill = fs.readFileSync(path.join(ROOT, 'skills', 'multicc-browser', 'SKILL.md'), 'utf8');
  assert.match(skill, /原生 Rust/);
  assert.match(skill, /Page\.bringToFront/);
  assert.match(skill, /Target\.activateTarget/);
  assert.match(skill, /不抢焦点/);
});

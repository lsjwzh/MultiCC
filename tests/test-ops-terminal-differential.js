'use strict';
const { test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const frozen = require('./helpers/frozen-batch32/ops-terminal');
const current = require('../src/native/binding').opsTerminal;
const tick = () => new Promise(resolve => setImmediate(resolve));
const response = () => ({ statusCode: 200, body: null,
  status(n) { this.statusCode = n; return this; }, json(body) { this.body = body; return this; } });

test('native terminal owns the retired API and ships its process-only port', () => {
  const read = p => fs.readFileSync(path.join(__dirname, '..', p), 'utf8');
  assert.equal(fs.existsSync(path.join(__dirname, '../src/routes/ops-terminal.js')), false);
  assert.doesNotMatch(read('tests/helpers/frozen-batch32/ops-terminal.js'), /\.opsTerminal|opsTerminalApi/);
  assert.match(read('native/addon/src/lib.rs'), /mod ops_terminal;/);
  assert.match(read('src/native/management-ports.js'), /expose\('opsTerminal', \(\) => native\(\)\.opsTerminalApi/);
  assert.match(read('src/native/binding.js'), /createOpsTerminalRoutes: module\.exports\.opsTerminal\.createOpsTerminalRoutes/);
  assert.doesNotMatch(read('src/native/ops-process-ports.js'), /function (probeEnv|createOpsTerminalRoutes|installAdvice|snapshot|append)/);
  assert.match(read('scripts/desktop-bundle-server.js'), /'src\/native\/ops-process-ports.js'/);
  assert.match(read('scripts/standalone-bundle.js'), /require\('\.\/desktop-bundle-server'\)/);
  assert.deepEqual(Object.keys(current).sort(), Object.keys(frozen).sort());
  assert.deepEqual(current.GIT_INSTALL_COMMANDS, frozen.GIT_INSTALL_COMMANDS);
  assert.equal(Object.isFrozen(current.GIT_INSTALL_COMMANDS), true);
  for (const key of Object.keys(frozen)) {
    if (typeof frozen[key] === 'function') assert.equal(current[key].length, frozen[key].length, key);
  }
});

async function probe(api, scenario) {
  const calls = [];
  const { platform, git = true, shim = true, pm = 'apt-get', uid = '994', sudo = true,
    name = 'ops <bot>', email = 'ops', reject = '', refreshFails = false } = scenario;
  const exec = async command => {
    calls.push(command);
    if (command === reject) throw new Error('probe failed');
    let stdout;
    if (command === 'command -v git' && git) stdout = '/usr/bin/git\n';
    if (command === 'git --version') stdout = 'git version 2.56.0\n';
    if (command === 'xcode-select -p' && shim) stdout = '/Library/Developer\n';
    if (command === 'git config --get user.name' && name) stdout = name + '\n';
    if (command === 'git config --get user.email' && email) stdout = email + '\n';
    if (command === 'id -un') stdout = 'multicc\n';
    if (command === 'id -u') stdout = uid + '\n';
    if (command === 'sudo -n true' && sudo) stdout = '';
    if (command.startsWith('for c in') && pm) stdout = pm + '\n';
    if (command === 'command -v brew' && pm === 'brew') stdout = '/brew\n';
    if (command === `where ${pm}`) stdout = pm + '\n';
    return { code: stdout === undefined ? 1 : 0, stdout: stdout || '' };
  };
  const routes = api.createOpsTerminalRoutes({ platform, exec,
    findGit(tool) { calls.push(['find', tool]); return git ? 'C:\\Program Files\\Git\\git.exe' : null; },
    async runGit(file, args) {
      calls.push([file, args]);
      return { code: 0, stdout: args[0] === '--version' ? 'git version 2.56.0' : args[2] === 'user.name' ? name : email };
    },
    async refreshEnv(options) { calls.push(['refresh', options]); if (refreshFails) throw new Error('registry failed'); },
  });
  const res = response(); let error;
  const returned = routes.envHandler({}, res, e => { error = e.message; });
  assert.ok(returned instanceof Promise);
  assert.equal(await returned, undefined);
  return { calls, error, status: res.statusCode, body: res.body };
}
test('environment probe order, install privileges, shim guard and rejection match frozen', async () => {
  for (const platform of ['linux', 'darwin', 'win32', 'freebsd']) {
    for (const scenario of [{}, { git: false, pm: null }, { name: '', email: '' },
      { shim: false, pm: 'brew' }, { uid: '0', pm: 'dnf' }, { uid: 'bad', sudo: false },
      { pm: 'choco', refreshFails: true }, { pm: 'scoop' }, { pm: '__proto__' }, { reject: 'id -u' }]) {
      const input = { platform, ...scenario };
      assert.deepEqual(await probe(current, input), await probe(frozen, input), JSON.stringify(input));
    }
  }
});

async function jobs(api, mode) {
  let clock = 0, onOutput, complete, reject;
  const audit = [], calls = [], views = [];
  const routes = api.createOpsTerminalRoutes({ platform: 'win32', now: () => clock,
    log: { warn(...args) { audit.push(args); if (mode === 'audit-throws') throw new Error('logger'); } },
    refreshEnv: async options => { calls.push(['refresh', options]); throw new Error('registry'); },
    start(command, options) {
      calls.push(['start', command, options.timeoutMs]); onOutput = options.onOutput;
      if (mode === 'start-throws') throw new Error('start failed');
      options.onOutput('sync\ud800😀');
      return { stop() { calls.push('stop'); if (mode === 'stop-throws') throw new Error('stop failed'); },
        done: new Promise((resolve, fail) => { complete = resolve; reject = fail; }) };
    },
  });
  function invoke(key, request) {
    const res = response(); let error, returned;
    try { returned = routes[key](request, res); } catch (e) { error = e.message; }
    views.push({ status: res.statusCode, body: res.body, error, returned: returned === res ? 'response' : typeof returned });
  }
  const mounted = [];
  routes.mountRoutes({ get: (p, f) => mounted.push(['get', p, Object.keys(routes).find(k => routes[k] === f)]),
    post: (p, f) => mounted.push(['post', p, Object.keys(routes).find(k => routes[k] === f)]) });
  invoke('statusHandler', {});
  for (const command of [null, false, 42, '', ' \n ', '😀'.repeat(1001)]) invoke('startHandler', { body: { command } });
  invoke('startHandler', { body: { command: 'secret=canary' } });
  invoke('startHandler', { body: { command: 'busy' } });
  if (onOutput) onOutput('😀'.repeat(api.MAX_OUTPUT_CHARS / 2) + '\udfffZ');
  clock = 80;
  for (const from of [undefined, null, -1, 'Infinity', 'NaN', 0, '2.9', 3, 1e9, [], [4]]) invoke('statusHandler', { query: { from } });
  invoke('stopHandler', { body: { from: '3' } });
  if (complete) {
    if (mode === 'reject') reject(new Error('process failed'));
    else complete(mode === 'empty' ? null : { code: 7, timedOut: true, error: 'spawn failed\ud800' });
    await tick(); await tick();
    clock = 150;
    invoke('statusHandler', {});
    invoke('stopHandler', {});
    invoke('startHandler', { body: { command: 'next' } });
    complete({ code: 0 }); await tick(); await tick();
  }
  assert.ok(!JSON.stringify(audit).includes('canary'));
  return { mounted, views, calls, audit };
}
test('jobs preserve sync API, UTF-16 tails, audit, errors, cancellation and replacement', async () => {
  for (const mode of ['normal', 'empty', 'reject', 'start-throws', 'stop-throws', 'audit-throws']) {
    assert.deepEqual(await jobs(current, mode), await jobs(frozen, mode), mode);
  }
});

test('construction and mount errors remain synchronous TypeErrors', () => {
  const outcome = (api, options, app) => {
    try { api.createOpsTerminalRoutes(options).mountRoutes(app); return null; }
    catch (e) { return [e.name, e.message]; }
  };
  for (const options of [undefined, null, {}]) {
    for (const app of [undefined, null, {}, { get() {} }, { get: 1, post() {} }]) {
      assert.deepEqual(outcome(current, options, app), outcome(frozen, options, app));
    }
  }
});

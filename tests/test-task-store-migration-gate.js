'use strict';
// 任务仓储升级闸门（src/task-shell/migration-gate.js）：迁移期间工作线程替正式服务占住
// 端口、报告进度；完成后让出端口；空间不足自动重试；其他失败停住而不是崩溃重启。
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs'), os = require('node:os'), path = require('node:path'), net = require('node:net');
const { spawn } = require('node:child_process');
const { describeMigration } = require('../src/native/binding').getTaskStoreMigrationProgress();
const { runTaskStoreMigrationGate } = require('../src/native/binding').migrationGate;

test('进度：各阶段折算成单调递增的总百分比，失败带上空间数字', () => {
  const at = 1_000_000;
  const states = [
    { phase: 'backup', dbBytes: 100, backupPartial: '/p' }, { phase: 'scan' },
    { phase: 'rewrite', done: 10, total: 100 }, { phase: 'rewrite', done: 90, total: 100 },
    { phase: 'compact', done: 1, total: 2 }, { phase: 'ledger', done: 0, total: 1 }, { phase: 'vacuum', updatedAt: at },
  ].map(s => describeMigration({ startedAt: at - 5000, ...s }, { now: at + 4000, statSize: () => 60 }));
  const percents = states.map(s => s.percent);
  assert.deepEqual(percents, [...percents].sort((a, b) => a - b));
  assert.equal(states[0].percent, 9, '备份按半成品大小算');
  assert.equal(describeMigration({ phase: 'backup', done: 1, total: 1, dbBytes: 100, backupPartial: '/gone' }).percent, 15,
    '备份改名后半成品已不在，按 1/1 算而不是掉回 0');
  assert.ok(states.at(-1).percent < 99 && states.at(-1).percent >= 90, '整理阶段不会报到完成');
  assert.equal(states[0].elapsedMs, 9000);
  const failed = describeMigration({ phase: 'failed', error: 'task_store_migration_needs_space: need 9 bytes free, have 1', needBytes: 9, freeBytes: 1 });
  assert.deepEqual(failed.error, { code: 'task_store_migration_needs_space', message: 'task_store_migration_needs_space: need 9 bytes free, have 1', needBytes: 9, freeBytes: 1 });
  assert.equal(describeMigration(null).step, 'starting');
});

test('闸门：不需要迁移时零开销；空间不足自动重试直到成功，进度页先报原因再清掉', t => {
  const quiet = { info() {}, error() {} };
  let opened = 0;
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-gate-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const file = path.join(dir, 'shell.sqlite');
  fs.writeFileSync(`${file}.migration.json`, '{"phase":"vacuum"}');
  const idle = runTaskStoreMigrationGate({ file, port: 1, host: '127.0.0.1', logger: quiet,
    addon: { taskStoreMigrationPending: () => false }, openPage: () => { opened += 1; } });
  assert.deepEqual(idle, { migrated: false });
  assert.equal(opened, 0);
  assert.equal(fs.existsSync(`${file}.migration.json`), false, '已是新版本时清掉上次留下的进度文件');
  const events = [];
  let calls = 0;
  const result = runTaskStoreMigrationGate({ file: '/x', port: 1, host: '127.0.0.1', logger: quiet,
    sleep: ms => events.push(['sleep', ms]),
    openPage: () => ({ fail: f => events.push(['fail', f && f.retrying]), stop: () => events.push(['stop']) }),
    addon: { taskStoreMigrationPending: () => true,
      migrateTaskStore: () => { if (++calls < 3) throw new Error('task_store_migration_needs_space: need 9 bytes free, have 1'); return '{"from":1,"to":2}'; } } });
  assert.deepEqual(result, { migrated: true, report: { from: 1, to: 2 } });
  assert.deepEqual(events, [['fail', true], ['sleep', 30000], ['fail', null], ['fail', true], ['sleep', 30000], ['fail', null], ['stop']]);
});

test('启动闸门使用数据目录，空仓储无需读取网络策略或打开迁移页', t => {
  const { taskMigrationGateAtBoot } = require('../src/native/binding').getNative();
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-boot-gate-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const file = path.join(root, 'shell.sqlite');
  fs.writeFileSync(file + '.migration.json', '{}');
  assert.deepEqual(taskMigrationGateAtBoot({
    environment: { MULTICC_DATA_DIR: root },
    appPaths: { createPaths({ dataDir }) {
      assert.equal(dataDir, root);
      return { taskShellDbFile: file };
    } },
    getNetworkPolicy: () => assert.fail('network policy must stay lazy'),
    logger: { info: () => assert.fail('migration must be skipped') },
  }), { migrated: false });
  assert.equal(fs.existsSync(file + '.migration.json'), false);
});

test('启动迁移页限制监听地址并保留 Worker 进度握手', () => {
  const { taskMigrationPage } = require('../src/native/binding').getNative();
  const events = [];
  let options;
  class Worker {
    constructor(file, { workerData }) {
      assert.equal(file, '/host/binding.js');
      options = workerData;
      this.flag = new Int32Array(workerData.signal);
      Atomics.store(this.flag, 0, 1);
    }
    on(event) { events.push(event); }
    postMessage(message) {
      events.push(message);
      if (message.type === 'stop') Atomics.store(this.flag, 0, 2);
    }
    unref() { events.push('unref'); }
  }
  const page = taskMigrationPage({ filename: '/host/binding.js', loadWorker: () => Worker },
    { file: '/data/task.sqlite', port: 5678, host: '0.0.0.0' });
  assert.equal(options.host, '127.0.0.1');
  assert.equal(options.port, 5678);
  assert.equal(options.behindGateway, false);
  assert.equal(options.progressFile, '/data/task.sqlite.migration.json');
  page.fail({ retrying: true });
  page.stop();
  assert.deepEqual(events, ['error', { type: 'failure', failure: { retrying: true } }, { type: 'stop' }, 'unref']);
});

function freePort() {
  return new Promise(resolve => { const s = net.createServer().listen(0, '127.0.0.1', () => { const { port } = s.address(); s.close(() => resolve(port)); }); });
}
// 子进程里跑闸门：假原生模块写进度文件，成功场景等待测试确认进度后再结束。
function runChild(t, port, file, mode) {
  const script = `
    const fs = require('fs');
    const { runTaskStoreMigrationGate } = require(${JSON.stringify(path.resolve(__dirname, '../src/native/binding'))}).migrationGate;
    const block = ms => Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, ms);
    const write = s => fs.writeFileSync(${JSON.stringify(file)} + '.migration.json', JSON.stringify({ startedAt: Date.now(), ...s }));
    runTaskStoreMigrationGate({ file: ${JSON.stringify(file)}, port: ${port}, host: '0.0.0.0', logger: { info() {}, error() {} },
      addon: { taskStoreMigrationPending: () => true, migrateTaskStore: () => {
        write({ phase: 'rewrite', done: 50, total: 100 });
        if (${JSON.stringify(mode)} === 'ok') {
          const deadline = Date.now() + 10000;
          while (!fs.existsSync(${JSON.stringify(file)} + '.release') && Date.now() < deadline) block(30);
          if (!fs.existsSync(${JSON.stringify(file)} + '.release')) throw new Error('test release timed out');
        } else block(1500);
        if (${JSON.stringify(mode)} === 'fail') { write({ phase: 'failed', error: 'boom: broken' }); throw new Error('boom: broken'); }
        return '{}';
      } } });
    require('http').createServer((q, r) => r.end('real')).listen(${port}, '127.0.0.1', () => console.log('listening'));`;
  const child = spawn(process.execPath, ['-e', script], { stdio: ['ignore', 'pipe', 'inherit'] });
  t.after(() => child.kill('SIGKILL'));
  return child;
}
async function poll(url, accept = 'application/json') {
  for (let i = 0; i < 100; i++) {
    try { const r = await fetch(url, { headers: { accept } }); return { status: r.status, text: await r.text() }; }
    catch { await new Promise(r => setTimeout(r, 30)); }
  }
  throw new Error('never answered');
}

test('闸门：迁移期间端口回 503 + 进度（接口 JSON、浏览器进度页），完成后让出端口给正式服务', async t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-gate-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const port = await freePort();
  const child = runChild(t, port, path.join(dir, 'shell.sqlite'), 'ok');
  let out = '';
  child.stdout.on('data', d => { out += d; });
  let ready, body;
  for (let i = 0; i < 100; i++) {
    ready = await poll(`http://127.0.0.1:${port}/readyz`);
    body = JSON.parse(ready.text);
    if (body.migration.percent === 47) break;
    await new Promise(r => setTimeout(r, 30));
  }
  assert.equal(ready.status, 503);
  assert.equal(body.phase, 'data-migration');
  assert.equal(body.migration.state, 'running');
  assert.equal(body.migration.percent, 47);
  const html = await poll(`http://127.0.0.1:${port}/`, 'text/html');
  assert.equal(html.status, 503);
  assert.match(html.text, /正在升级任务数据/);
  assert.match(html.text, /fetch\('\/readyz'/, '页面轮询就绪状态，连不上时继续等而不是停在错误页');
  fs.writeFileSync(path.join(dir, 'shell.sqlite.release'), '');
  if (!out.includes('listening')) await new Promise(resolve => child.stdout.on('data', () => out.includes('listening') && resolve()));
  assert.equal((await poll(`http://127.0.0.1:${port}/readyz`)).text, 'real', '正式服务拿到了同一个端口');
});

test('闸门：迁移失败不崩溃重启，端口报告原因；SIGTERM 照常结束进程', async t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-gate-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const port = await freePort();
  const child = runChild(t, port, path.join(dir, 'shell.sqlite'), 'fail');
  let failed;
  for (let i = 0; i < 100 && !failed; i++) {
    const body = JSON.parse((await poll(`http://127.0.0.1:${port}/readyz`)).text);
    if (body.migration.state === 'failed') failed = body.migration;
    else await new Promise(r => setTimeout(r, 50));
  }
  assert.equal(failed.error.code, 'boom');
  assert.equal(child.exitCode, null, '停在失败页，不退出');
  const exited = new Promise(resolve => child.once('exit', (code, signal) => resolve(signal)));
  child.kill('SIGTERM');
  assert.equal(await exited, 'SIGTERM');
});

test('冻结的升级进度在相同的时钟、计数、失败与文件状态下得到相同结果', () => {
  const frozen = require('./helpers/frozen-migration-progress');
  const { createHash } = require('node:crypto');
  const source = fs.readFileSync(require.resolve('./helpers/frozen-migration-progress'));
  assert.equal(createHash('sha1').update('blob ' + source.length + '\0').update(source).digest('hex'),
    '2135ed0db8b4c6544ee7c734cd0e5187cb0bd87b');
  const at = 1700000000000;
  function project(fn, fields, failure, size) {
    const trace = [];
    const state = fields && new Proxy(fields, { get(obj, key) { trace.push(key); return obj[key]; } });
    const thrown = new Error('stat failed');
    try {
      const view = fn(state, { now: at, failure, statSize(file) {
        trace.push(['stat', file]);
        if (size === 'throw') throw thrown;
        return size;
      } });
      if (view.total && typeof view.total === 'object') assert.equal(view.total, fields.total);
      return { trace, view, keys: Object.keys(view) };
    } catch (error) {
      if (error !== thrown) throw error;
      return { trace, statFailed: true };
    }
  }
  const compare = (state, failure = null, size = 7) =>
    assert.deepEqual(project(describeMigration, state, failure, size),
      project(frozen.describeMigration, state, failure, size));
  compare(null);
  for (const phase of ['backup', 'scan', 'rewrite', 'compact', 'ledger', 'vacuum', 'failed', 'new-phase', 'constructor']) {
    for (const total of [undefined, null, 0, -1, '25', 16, {}, Infinity]) {
      for (const done of [undefined, -3, 0, 13, '40']) {
        compare({ phase, total, done, startedAt: at - 12, updatedAt: at - 8000, dbBytes: 80, backupPartial: '/p' });
      }
    }
  }
  for (const age of [-1, 0, 1, 8000, 40000, 3600000]) compare({ phase: 'vacuum', updatedAt: at - age });
  for (const size of ['throw', NaN, -9, 120]) compare({ phase: 'backup', dbBytes: 10, backupPartial: '/p' }, null, size);
  for (const failure of [{}, { retrying: true, message: '\ufeffcode : why' }, { error: '   :test' }, { error: '坏\ud800:磁盘' }]) {
    compare({ phase: 'failed', startedAt: '0', needBytes: 0, freeBytes: '9', error: 'older' }, failure);
    compare({ phase: 'rewrite', done: 1, total: 1 }, failure);
  }
  compare({ phase: 'failed', needBytes: 12, freeBytes: 0, error: 'disk_full: retry' });
});

test('迁移页面 Rust 所有者与冻结入口：完整响应、失败重置和通知关闭顺序一致', t => {
  const vm = require('node:vm');
  assert.equal(require('node:crypto').createHash('sha256').update(fs.readFileSync(path.join(__dirname, 'helpers/frozen-migration-page-worker.cjs'))).digest('hex'), '5e618e1aa31351c3b70eaeac28bd307e9b47976e97cf0d681397343edd654433');
  const { getNative } = require('../src/native/binding');
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-page-owner-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const progressFile = path.join(dir, 'progress.json');
  const originalNow = Date.now;
  Date.now = () => 10000;
  t.after(() => { Date.now = originalNow; });
  function harness(native, behindGateway) {
    const events = [];
    const signal = new SharedArrayBuffer(4);
    let request, message;
    const server = {
      on(name, fn) { this[name] = fn; },
      listen(port, host, ready) { events.push(['listen', port, host]); ready(); },
      close(done) { events.push('close'); this.done = done; },
      closeAllConnections() { events.push('closeAllConnections'); this.done(); },
    };
    const parentPort = { on(name, fn) { message = fn; }, close() { events.push('parentClose'); } };
    const http = { createServer(fn) { request = fn; return server; } };
    const data = { signal, port: 1234, host: '127.0.0.1', progressFile, behindGateway };
    const settle = value => { Atomics.store(new Int32Array(signal), 0, value); };
    const listenBehindGateway = (server, opts) => { events.push(['proxy', opts.port]); opts.onListening(); };
    if (native) getNative().migrationPageWorker({ data, parentPort, http, settle, listenBehindGateway, logger: {} });
    else vm.runInNewContext(fs.readFileSync(path.join(__dirname, 'helpers/frozen-migration-page-worker.cjs'), 'utf8'), {
      require(name) {
        if (name === 'node:http') return http;
        if (name === 'node:fs') return fs;
        if (name === 'node:worker_threads') return { parentPort, workerData: data };
        if (name === './frozen-migration-progress') return require('./helpers/frozen-migration-progress');
        if (name === '../native/binding') return { gatewayChild: { listenBehindGateway } };
        throw new Error(name);
      }, Int32Array, Atomics,
    });
    return {
      events, server, message: value => message(value), signal: () => Atomics.load(new Int32Array(signal), 0),
      request(method, url, accept) {
        const headers = {};
        let status, body;
        request({ method, url, headers: { accept } }, {
          setHeader(k, v) { headers[k] = v; },
          writeHead(code, h) { status = code; Object.assign(headers, h); },
          end(value) { body = value; },
        });
        return { status, headers, body };
      },
    };
  }
  for (const gateway of [false, true]) {
    const old = harness(false, gateway), native = harness(true, gateway);
    assert.equal(native.signal(), 1);
    assert.deepEqual(native.events, old.events);
    const states = [null, { phase: 'rewrite', done: 90, total: 100 }, { phase: 'scan' },
      { phase: 'backup', dbBytes: 80, backupPartial: '/not-present' },
      { phase: 'failed', error: 'disk: full', needBytes: 9000000000, freeBytes: 1 },
      { phase: 'failed', error: 'boom: failure' }, { phase: 'vacuum', updatedAt: 2000 }];
    for (const failure of [undefined, { error: 'retry: later', retrying: true }, null]) {
      if (failure !== undefined) { old.message({ type: 'failure', failure }); native.message({ type: 'failure', failure }); }
      for (const state of states) {
        fs.writeFileSync(progressFile, JSON.stringify(state));
        for (const url of ['/', '/readyz', '/healthz-more', '/api/a', '/ws', '/api', '/other']) {
          for (const method of ['GET', 'POST', 'HEAD']) {
            for (const accept of [undefined, 'text/html', 'application/json', 'TEXT/HTML']) {
              assert.deepEqual(native.request(method, url, accept), old.request(method, url, accept));
            }
          }
        }
      }
    }
    fs.writeFileSync(progressFile, '{');
    assert.deepEqual(native.request('GET', '/', 'text/html'), old.request('GET', '/', 'text/html'));
    old.server.error(); native.server.error();
    assert.equal(native.signal(), 2);
    old.message({ type: 'stop' }); native.message({ type: 'stop' });
    assert.equal(native.signal(), 3);
    assert.deepEqual(native.events, old.events);
  }
});

test('迁移页面入口已退役，生产绑定仅启动原生所有者的传输工作线程', () => {
  assert.equal(fs.existsSync(path.join(__dirname, '../src/task-shell/migration-page-worker.js')), false);
  const binding = fs.readFileSync(path.join(__dirname, '../src/native/binding.js'), 'utf8');
  assert.match(binding, /getNative\(\)\.taskMigrationPage\(\{[\s\S]*?filename: __filename/);
  const launcher = fs.readFileSync(path.join(__dirname, '../native/addon/src/migration_gate.rs'), 'utf8');
  assert.match(launcher, /fn task_migration_page[\s\S]*?ctor\.construct/);
  assert.match(binding, /getNative\(\)\.migrationPageWorker/);
  const owner = fs.readFileSync(path.join(__dirname, '../native/addon/src/migration_page_worker.rs'), 'utf8');
  assert.match(owner, /task_store_progress_api/);
  assert.match(owner, /closeAllConnections/);
  assert.match(owner, /listenBehindGateway/);
});

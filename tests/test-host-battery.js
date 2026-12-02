'use strict';

// 主机电量：pmset 解析、缓存/并发合并、路由、Web 侧栏接线。
const assert = require('node:assert');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const { parsePmset, createBatteryReader } = require('../src/native/binding').hostBattery;
const { createHostReadHost } = require('../src/native/binding').hostReadRoutes;

const BATT = `Now drawing from 'Battery Power'\n -InternalBattery-0 (id=6488163)\t7%; discharging; 0:21 remaining present: true\n\tBattery Warning: Early\n`;
const CHARGING = `Now drawing from 'AC Power'\n -InternalBattery-0 (id=1)\t83%; charging; 0:40 remaining present: true\n`;
const DESKTOP = `Now drawing from 'AC Power'\n`;

(async () => {
  assert.deepStrictEqual(parsePmset(BATT), { available: true, percent: 7, charging: false, pluggedIn: false, remainingMinutes: 21 });
  const c = parsePmset(CHARGING);
  assert.strictEqual(c.charging, true);
  assert.strictEqual(c.pluggedIn, true);
  assert.deepStrictEqual(parsePmset(DESKTOP), { available: false }, '台式机没有电池行，是「没有」不是错误');
  assert.deepStrictEqual(parsePmset(' -InternalBattery-0 (id=1)\t(no estimate) present: true'), { available: false });

  // 5 秒内多端同时问只探一次；过期后重探；探测失败降级为 unavailable 而不是抛。
  let calls = 0; let clock = 1000; let out = BATT;
  const read = createBatteryReader({ platform: 'darwin', now: () => clock, run: async () => { calls += 1; return out; } });
  const [a, b] = await Promise.all([read(), read()]);
  assert.strictEqual(a.percent, 7); assert.strictEqual(b.percent, 7); assert.strictEqual(calls, 1);
  clock += 1000; await read(); assert.strictEqual(calls, 1);
  clock += 5000; out = CHARGING; assert.strictEqual((await read()).percent, 83); assert.strictEqual(calls, 2);
  const broken = createBatteryReader({ platform: 'darwin', run: async () => { throw new Error('boom'); } });
  assert.deepStrictEqual(await broken(), { available: false });
  assert.deepStrictEqual(await createBatteryReader({ platform: 'win32' })(), { available: false });

  const linux = createBatteryReader({ platform: 'linux', readFile: async file => (file.endsWith('capacity') ? '64\n' : 'Discharging\n') });
  assert.deepStrictEqual(await linux(), { available: true, percent: 64, charging: false, pluggedIn: false, remainingMinutes: null });

  // 宿主端口：把读数原样交给 Rust 前门；异常变成错误描述而不是抛出。
  const batteryDeps = readBattery => ({
    getVapidPublicKey: () => '',
    getAccessToken: () => '',
    push: { subscriptions: new Map(), healthStats: new Map(), globalStats: {}, cfg: {}, barkHealth: {}, webhookHealth: {} },
    tunnel: { getStatus: () => ({}) },
    macosPower: { isAvailable: () => false },
    readBattery,
  });
  const answer = await createHostReadHost(batteryDeps(async () => ({ available: true, percent: 7 })))({ op: 'battery' });
  assert.deepStrictEqual(answer, { ok: true, payload: { available: true, percent: 7 } });
  const failed = await createHostReadHost(batteryDeps(async () => { throw new Error('x'); }))({ op: 'battery' });
  assert.strictEqual(failed.ok, false);
  assert.strictEqual(failed.status, 500);

  // Web：模块在 air.html 里加载，且电量行在 .side-bottom 内；低电量/充电/不可用三态。
  const html = fs.readFileSync(path.join(__dirname, '..', 'public', 'air.html'), 'utf8');
  assert.ok(html.includes('<script src="air-battery.js"></script>'));
  const line = html.slice(html.indexOf('class="side-version-line"'), html.indexOf('id="side-more"'));
  assert.ok(line.includes('id="air-battery"'), '电量角标必须挤在版本行 .side-version-line 里，不单独占一行');
  assert.ok(line.indexOf('id="air-battery"') < line.indexOf('id="air-lang-btn"'), '角标在语言按钮左边');
  const nodes = {};
  const mk = id => (nodes[id] = { id, hidden: true, textContent: '', title: '', classList: { toggle(n, on) { (this.set ||= new Set())[on ? 'add' : 'delete'](n); } } });
  ['air-battery', 'air-battery-icon', 'air-battery-text'].forEach(mk);
  const win = { document: { getElementById: id => nodes[id] }, fetch: async () => ({ ok: true, json: async () => ({ available: false }) }), setInterval: () => 0 };
  vm.runInNewContext(fs.readFileSync(path.join(__dirname, '..', 'public', 'air-battery.js'), 'utf8'), { window: win, globalThis: win });
  const mod = win.MultiCCAirBattery;
  mod.paint({ available: true, percent: 7, charging: false });
  assert.strictEqual(nodes['air-battery'].hidden, false);
  assert.strictEqual(nodes['air-battery-text'].textContent, '7%');
  assert.strictEqual(nodes['air-battery-icon'].textContent, '🪫');
  assert.ok(nodes['air-battery'].classList.set.has('low'));
  mod.paint({ available: true, percent: 7, charging: true });
  assert.strictEqual(nodes['air-battery-icon'].textContent, '⚡');
  assert.ok(!nodes['air-battery'].classList.set.has('low'), '充电中不算低电量');
  mod.paint({ available: false });
  assert.strictEqual(nodes['air-battery'].hidden, true);
  console.log('host battery: ok');
})().catch(error => { console.error(error); process.exit(1); });

const test = require('node:test');
const legacyBattery = require('./helpers/legacy-host-battery');
const battery = require('../src/native/binding').hostBattery;

test('production battery reader facade caches one object per native generation', async () => {
  const { hostBatteryCachedReader } = require('../src/native/binding').getNative();
  const unavailable = Object.freeze({ available: false });
  let starts = 0;
  let generation = 1;
  let reading = { percent: 42 };
  const read = hostBatteryCachedReader({
    unavailable,
    createReader() {
      starts++;
      return { read: async () => ({ generation, reading }) };
    },
  });
  assert.equal(starts, 0);
  const first = await read();
  reading = { percent: 51 };
  assert.strictEqual(await read(), first);
  assert.equal(starts, 1);
  generation++;
  assert.strictEqual(await read(), reading);
  generation++;
  reading = null;
  assert.strictEqual(await read(), unavailable);
});

test('pmset readings match the 49fc8188 parser and preserve the shared unavailable value', () => {
  for (const percent of ['0', '100', '101', '-1', '1000', '1.5', '５', '']) {
    for (const space of ['', '\uFEFF', '\u0085', '\t', '\u2028']) {
      for (const state of ['charging', ' Finishing Charge ', 'full', '', 'discharging']) {
        const source = "AC Power\nInternalBattery " + percent + space + '%; ' + state
          + '; 123:75 remaining\nInternalBattery 62%; full;\n';
        const actual = battery.parsePmset(source);
        const expected = legacyBattery.parsePmset(source);
        assert.deepStrictEqual(actual, expected);
        assert.strictEqual(actual === battery.UNAVAILABLE, expected === legacyBattery.UNAVAILABLE);
      }
    }
  }
  const sentinel = {};
  assert.throws(() => battery.parsePmset({ toString() { throw sentinel; } }), e => e === sentinel);
});

test('Linux probes match the 49fc8188 read order, failures and cache expiry', async () => {
  async function run(api, capacity, status) {
    const paths = [];
    let clock = 0;
    const read = api.createBatteryReader({ platform: 'linux', now: () => clock, readFile: async file => {
      paths.push(file);
      if (file.endsWith('capacity')) return file.includes('/BAT1/') ? '87' : capacity;
      if (status === null) throw new Error('missing status');
      return status;
    } });
    const [a, b] = await Promise.all([read(), read()]);
    clock = 4999;
    const cached = await read();
    clock = 5000;
    const next = await read();
    return [paths, a, next, a === b, a === cached, a === next];
  }
  for (const cap of ['', 'NaN', '-0', -4, 101, '0x10', ' 7.5 ']) {
    for (const state of [null, 'FULL', 'charging', 'discharging']) {
      assert.deepStrictEqual(await run(battery, cap, state), await run(legacyBattery, cap, state));
    }
  }
});

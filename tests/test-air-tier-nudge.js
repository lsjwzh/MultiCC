'use strict';

// 「升档 / 降档」胶囊按钮：只在智能池出现，点一下把一次性提示放进创建/保存
// 载荷，再点一次取消。DOM 用最小替身，不引入 jsdom。
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

class Button {
  constructor(doc, dir) {
    this.tagName = 'BUTTON';
    this.ownerDocument = doc;
    this.dataset = { nudge: dir };
    this.disabled = false;
    this._pressed = null;
    this.textContent = '';
    this.title = '';
    this.ariaLabel = '';
  }
  setAttribute(name, value) { if (name === 'aria-pressed') this._pressed = String(value); }
  getAttribute(name) { return name === 'aria-pressed' ? this._pressed : null; }
  closest(selector) { return selector === 'button[data-nudge]' ? this : null; }
}

class Pill {
  constructor(doc, id) {
    this.tagName = 'SPAN';
    this.ownerDocument = doc;
    this.id = id;
    this.dataset = {};
    this.hidden = true;
    this.className = '';
    this.children = [];
    this._classes = new Set();
    this._listeners = {};
    this.parentNode = null;
    this.attrs = {};
    const classes = this._classes;
    this.classList = {
      toggle(name, on) { if (on) classes.add(name); else classes.delete(name); },
      remove(name) { classes.delete(name); },
      contains(name) { return classes.has(name); },
    };
  }
  setAttribute(name, value) { this.attrs[name] = String(value); }
  replaceChildren(...nodes) {
    this.children = nodes;
    for (const node of nodes) node.parentNode = this;
  }
  addEventListener(type, fn) { (this._listeners[type] ||= []).push(fn); }
  querySelectorAll(selector) {
    return selector === 'button[data-nudge]'
      ? this.children.filter(child => child instanceof Button) : [];
  }
  fire(button) {
    for (const fn of this._listeners.click || []) fn({ target: button });
  }
  get isConnected() { return true; }
}

function createHarness() {
  const doc = {
    nodes: new Map(),
    createElement(tag) { return tag === 'button' ? new Button(doc) : new Pill(doc, ''); },
    getElementById(id) { return doc.nodes.get(id) || null; },
  };
  const quick = new Pill(doc, 'quick-tier-nudge');
  doc.nodes.set('quick-tier-nudge', quick);
  const window = { document: doc, t: key => key };
  const closes = [];
  const source = fs.readFileSync(path.join(__dirname, '../public/air-tier-nudge.js'), 'utf8');
  vm.runInNewContext(source, { window, document: doc });
  let rerendered = 0;
  const controller = window.MultiCCAirTierNudge.create({
    api: async (...args) => { closes.push(args); },
    refreshEntry: async () => {},
    rerender: () => { rerendered += 1; },
    directoryId: () => 'dir-1',
  });
  return { controller, quick, closes, rerendered: () => rerendered };
}

const SMART = {
  mode: 'auto',
  routing: { provider: 'smart', tiering: 'intelligence' },
};

test('非智能池不出现升/降档按钮', () => {
  const { controller, quick } = createHarness();
  assert.equal(quick.hidden, true);
  controller.renderQuick(SMART, false);
  assert.equal(quick.hidden, false);
  controller.renderQuick({ mode: 'auto', routing: { provider: 'jev' } }, false);
  assert.equal(quick.hidden, true);
  controller.renderQuick({ mode: 'manual' }, false);
  assert.equal(quick.hidden, true);
});

test('点升档再点取消；一次性提示进入创建载荷', () => {
  const harness = createHarness();
  const { controller, quick } = harness;
  controller.renderQuick(SMART, false);
  const [up, down] = quick.querySelectorAll('button[data-nudge]');
  assert.equal(up.textContent, '↑ 升档');
  assert.equal(down.textContent, '↓ 降档');

  quick.fire(up);
  assert.equal(harness.rerendered(), 1);
  let runtime = {};
  controller.collectQuick(runtime);
  assert.equal(runtime.smartTierNudge, 'up');

  // 再点一次同一半：取消，载荷里不带任何提示。
  quick.fire(up);
  runtime = {};
  controller.collectQuick(runtime);
  assert.equal('smartTierNudge' in runtime, false);

  quick.fire(down);
  runtime = {};
  controller.collectQuick(runtime);
  assert.equal(runtime.smartTierNudge, 'down');
  controller.resetQuick();
  runtime = {};
  controller.collectQuick(runtime);
  assert.equal('smartTierNudge' in runtime, false);
});

test('任务胶囊点一下 PATCH 一次性提示，取消时发 null', async () => {
  const harness = createHarness();
  const { controller, quick } = harness;
  const row = new Pill(quick.ownerDocument, 'row');
  const role = new Pill(quick.ownerDocument, 'air-role-pill');
  role.parentNode = row;
  role.before = node => { row.children = [node]; node.parentNode = row; };
  quick.ownerDocument.nodes.set('air-role-pill', role);
  controller.renderTask({
    doc: quick.ownerDocument, row, selection: SMART,
    record: { smartTierNudge: 'up' }, sessionId: 's1', readOnly: false,
  });
  const task = row.children.find(child => child.id === 'air-tier-nudge');
  const [up] = task.querySelectorAll('button[data-nudge]');
  assert.equal(up.getAttribute('aria-pressed'), 'true');
  task.fire(up);
  await new Promise(resolve => setImmediate(resolve));
  assert.deepEqual(JSON.parse(JSON.stringify(harness.closes[0])), ['/api/sessions/s1', { smartTierNudge: null }, 'PATCH']);
});

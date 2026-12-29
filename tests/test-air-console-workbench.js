'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const root = path.resolve(__dirname, '..');
const read = file => fs.readFileSync(path.join(root, file), 'utf8');

test('air.html loads air-console-workbench assets', () => {
  const html = read('public/air.html');
  assert.match(html, /href="air-console-workbench\.css"/);
  assert.match(html, /src="air-console-workbench\.js"/);
  assert.ok(html.indexOf('href="air-mobile.css"') < html.indexOf('href="air-console-workbench.css"'));
  assert.ok(html.indexOf('src="air.js"') < html.indexOf('src="air-console-workbench.js"'));
});

test('air-console-workbench.css obeys paint budget and hides duplicate desktop priority wall', () => {
  const css = read('public/air-console-workbench.css');
  const codeOnly = css.replace(/\/\*[\s\S]*?\*\//g, '');
  assert.equal(/backdrop-filter\s*:/i.test(codeOnly), false, 'no backdrop-filter');
  assert.equal(/@keyframes\s+/i.test(codeOnly), false, 'no keyframes');
  assert.equal(/^\s*animation\s*:/m.test(codeOnly), false, 'no always-on animation');
  assert.match(codeOnly, /body\.air-console-workbench \.console-priority\s*\{\s*display:\s*none;/);
  assert.match(codeOnly, /body\.air-console-workbench #console-task-list\[data-wb-cols="3"\]/);
  assert.match(codeOnly, /body\.air-console-workbench #console-directory-grid\[data-wb-dir-layout="table"\]/);
  assert.match(codeOnly, /body\.air-console-workbench #console-directory-grid\[data-wb-dir-layout="table"\] \.directory-card > button\s*\{[^}]*flex-direction:\s*row;/);
});

function makeConsoleDom() {
  const byId = new Map();
  class FakeClassList {
    constructor() { this.set = new Set(); }
    add(...c) { c.forEach(x => this.set.add(x)); }
    remove(...c) { c.forEach(x => this.set.delete(x)); }
    contains(c) { return this.set.has(c); }
    toggle(c, f) {
      if (f === undefined) { if (this.set.has(c)) { this.set.delete(c); return false; } this.set.add(c); return true; }
      if (f) { this.set.add(c); return true; }
      this.set.delete(c); return false;
    }
  }
  class FakeEl {
    constructor(tag, id = '', cls = '') {
      this.tagName = tag.toUpperCase();
      this._id = '';
      this.children = [];
      this.parentElement = null;
      this.hidden = false;
      this.dataset = {};
      this.attributes = new Map();
      this.events = new Map();
      this.classList = new FakeClassList();
      if (id) this.id = id;
      if (cls) this.className = cls;
    }
    get id() { return this._id; }
    set id(v) { if (this._id) byId.delete(this._id); this._id = v; if (v) byId.set(v, this); }
    get className() { return [...this.classList.set].join(' '); }
    set className(v) { this.classList.set = new Set(String(v || '').split(/\s+/).filter(Boolean)); }
    get firstChild() { return this.children[0] || null; }
    get isConnected() { let p = this; while (p.parentElement) p = p.parentElement; return p.tagName === 'HTML'; }
    setAttribute(k, v) { this.attributes.set(k, String(v)); }
    getAttribute(k) { return this.attributes.get(k) ?? null; }
    addEventListener(t, fn) { if (!this.events.has(t)) this.events.set(t, []); this.events.get(t).push(fn); }
    dispatch(t) { for (const fn of this.events.get(t) || []) fn({ target: this }); }
    _detach(n) { if (n.parentElement) { const a = n.parentElement.children; const i = a.indexOf(n); if (i >= 0) a.splice(i, 1); n.parentElement = null; } }
    remove() { this._detach(this); }
    append(...nodes) { for (const n of nodes) { this._detach(n); this.children.push(n); n.parentElement = this; } }
    insertBefore(n, ref) { this._detach(n); const i = ref ? this.children.indexOf(ref) : -1; if (i >= 0) this.children.splice(i, 0, n); else this.children.push(n); n.parentElement = this; }
    before(...nodes) { if (!this.parentElement) return; for (const n of nodes) this.parentElement.insertBefore(n, this); }
    contains(other) { return other === this || this.children.some(c => c.contains(other)); }
    _match(sel) {
      if (sel.startsWith('#')) return this.id === sel.slice(1);
      if (sel.startsWith('.')) return this.classList.contains(sel.slice(1));
      if (sel === 'button[data-cols]') return this.tagName === 'BUTTON' && 'cols' in this.dataset;
      if (sel === 'button[data-dir-layout]') return this.tagName === 'BUTTON' && 'dirLayout' in this.dataset;
      return false;
    }
    querySelectorAll(sel) {
      const parts = sel.split(/\s*>\s*|\s+/).filter(Boolean);
      const out = [];
      const walk = node => {
        for (const c of node.children) {
          if (parts.length === 1 && c._match(parts[0])) out.push(c);
          else if (parts.length === 2 && c._match(parts[1]) && node._match(parts[0])) out.push(c);
          walk(c);
        }
      };
      walk(this);
      return out;
    }
    querySelector(sel) { return this.querySelectorAll(sel)[0] || null; }
  }

  const html = new FakeEl('html');
  html.lang = 'zh-CN';
  const body = new FakeEl('body');
  html.append(body);

  const header = new FakeEl('header', 'task-header');
  const taskTools = new FakeEl('div', 'task-tools', 'task-tools');
  header.append(taskTools);

  const center = new FakeEl('section', 'console-center');
  const setup = new FakeEl('section', 'setup-card');
  setup.hidden = true;
  const content = new FakeEl('div', 'console-content');

  function buildHome() {
    const home = new FakeEl('section', 'console-home', 'console-home');
    const top = new FakeEl('div', '', 'console-home-top');
    const search = new FakeEl('input', 'console-home-search');
    top.append(search);

    const panel = new FakeEl('section', 'console-task-panel', 'admin-panel console-task-panel');
    const filters = new FakeEl('div', 'console-task-filters', 'console-task-filters');
    const controls = new FakeEl('div', '', 'admin-task-controls');
    const sort = new FakeEl('div', 'console-task-sort', 'task-sort-switch');
    controls.append(sort);
    const list = new FakeEl('div', 'console-task-list', 'admin-recent-list');
    const row = new FakeEl('div', '', 'admin-recent-row');
    const open = new FakeEl('button', '', 'task-row-open');
    const del = new FakeEl('button', '', 'task-delete');
    row.append(open, del);
    list.append(row);
    const more = new FakeEl('button', 'console-task-more');
    panel.append(filters, controls, list, more);

    const dirs = new FakeEl('section', '', 'admin-panel console-directories');
    const dirHead = new FakeEl('div', '', 'admin-panel-head');
    const dirGrid = new FakeEl('div', 'console-directory-grid');
    dirs.append(dirHead, dirGrid);

    home.append(top, panel, dirs);
    return { home, top, search, panel, filters, controls, sort, list, row, del, more, dirs, dirHead, dirGrid };
  }

  const first = buildHome();
  content.append(first.home);
  center.append(setup, content);
  body.append(header, center);

  const doc = {
    readyState: 'complete',
    documentElement: html,
    body,
    activeElement: null,
    getElementById: id => byId.get(id) || null,
    createElement: tag => new FakeEl(tag),
    querySelector: sel => body.querySelector(sel),
    querySelectorAll: sel => body.querySelectorAll(sel),
  };

  return { doc, buildHome, els: { header, taskTools, center, setup, content, ...first } };
}

test('air-console-workbench mounts, wraps scroller/actions, survives snapshot rebuild, and unmounts cleanly', () => {
  const { doc, buildHome, els } = makeConsoleDom();
  const storage = new Map();
  let desktop = true;
  const observers = [];
  const winListeners = new Map();

  const win = {
    document: doc,
    matchMedia: () => ({ matches: desktop }),
    localStorage: {
      getItem: k => (storage.has(k) ? storage.get(k) : null),
      setItem: (k, v) => storage.set(k, String(v)),
    },
    MutationObserver: class {
      constructor(cb) { this.cb = cb; observers.push(this); }
      observe(target) { this.target = target; }
      disconnect() {}
    },
    requestAnimationFrame: fn => fn(),
    addEventListener: (t, fn) => {
      if (!winListeners.has(t)) winListeners.set(t, []);
      winListeners.get(t).push(fn);
    },
  };

  vm.runInNewContext(read('public/air-console-workbench.js'), { window: win, document: doc });

  // 1. 挂载进桌面控制台
  assert.equal(doc.body.classList.contains('air-console-workbench'), true);
  assert.equal(els.top.parentElement, els.header, '.console-home-top moves into #task-header');
  assert.ok(els.panel.querySelector('.wb-console-head'), 'head wrapper created');
  const scroller = els.panel.querySelector('.wb-console-scroll');
  assert.ok(scroller, 'scroll wrapper created');
  assert.equal(els.list.parentElement, scroller);
  assert.equal(els.more.parentElement, scroller, '#console-task-more stays inside scroller for IntersectionObserver');
  assert.ok(els.row.querySelector('.wb-row-actions'), 'row actions wrapped');

  // 2. 列数与目录布局切换持久化
  doc.getElementById('console-col-switch').querySelectorAll('button[data-cols]').find(b => b.dataset.cols === '3').dispatch('click');
  assert.equal(els.list.dataset.wbCols, '3');
  assert.equal(storage.get('multicc.air.consoleCols'), '3');

  doc.getElementById('console-dir-layout-switch').querySelectorAll('button[data-dir-layout]').find(b => b.dataset.dirLayout === 'table').dispatch('click');
  assert.equal(els.dirGrid.dataset.wbDirLayout, 'table');
  assert.equal(storage.get('multicc.air.consoleDirLayout'), 'table');

  // 3. 快照重绘重建 #console-home 时，旧顶栏被替换，不会重复出现两个 .console-home-top
  const second = buildHome();
  els.content.children.length = 0;
  els.content.append(second.home);
  const contentObs = observers.find(o => o.target === els.content);
  contentObs.cb();
  assert.equal(els.header.querySelectorAll('.console-home-top').length, 1);
  assert.equal(second.top.parentElement, els.header);
  assert.equal(second.list.dataset.wbCols, '3', 'preserved column preference across rebuild');

  // 4. 缩窄到手机端时干净卸载归位
  desktop = false;
  for (const fn of winListeners.get('resize') || []) fn();
  assert.equal(doc.body.classList.contains('air-console-workbench'), false);
  assert.equal(second.top.parentElement, second.home, '.console-home-top restored into #console-home');
  assert.equal(second.list.parentElement, second.panel, 'scroller unwrapped');
});

'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const root = path.resolve(__dirname, '..');
const read = file => fs.readFileSync(path.join(root, file), 'utf8');

test('air.html wires air-directory-workbench assets in the right order', () => {
  const html = read('public/air.html');
  assert.match(html, /href="air-directory-workbench\.css"/);
  assert.match(html, /src="air-directory-workbench\.js"/);
  assert.ok(
    html.indexOf('href="air-mobile.css"') < html.indexOf('href="air-directory-workbench.css"'),
    'workbench stylesheet must follow air-mobile.css'
  );
  assert.ok(
    html.indexOf('src="air-quick-fold.js"') < html.indexOf('src="air-directory-workbench.js"'),
    'workbench script must load after air-quick-fold.js so #quick-task-expand already exists'
  );
});

test('air-directory-workbench.css respects paint budget and desktop scoping', () => {
  const css = read('public/air-directory-workbench.css');
  const codeOnly = css.replace(/\/\*[\s\S]*?\*\//g, '');
  assert.equal(/backdrop-filter\s*:/i.test(codeOnly), false, 'must not introduce backdrop-filter');
  assert.equal(/@keyframes\s+/i.test(codeOnly), false, 'must not introduce keyframes');
  assert.equal(/^\s*animation\s*:/m.test(codeOnly), false, 'must not introduce always-on animations');
  assert.match(css, /@media \(min-width: 761px\)/);
  assert.match(css, /body\.air-dir-workbench #task-header:not\(\.is-chat-header\)/);
  assert.match(css, /body\.air-dir-workbench #directory-task-list\[data-wb-cols="3"\]/);
  assert.match(css, /body\.air-dir-workbench:has\(\.task-notify-deck:not\(\[hidden\]\)\)/);
});

// 轻量 DOM 沙箱：验证节点搬动、归位、列数切换、Git 浮层与行操作打包。
function makeMiniDom() {
  const byId = new Map();
  const listeners = new Map();

  class FakeClassList {
    constructor(el) { this.el = el; this.set = new Set(); }
    add(...cls) { cls.forEach(c => this.set.add(c)); }
    remove(...cls) { cls.forEach(c => this.set.delete(c)); }
    contains(c) { return this.set.has(c); }
    toggle(c, force) {
      if (force === undefined) {
        if (this.set.has(c)) { this.set.delete(c); return false; }
        this.set.add(c); return true;
      }
      if (force) { this.set.add(c); return true; }
      this.set.delete(c); return false;
    }
  }

  class FakeElement {
    constructor(tag, id = '', className = '') {
      this.tagName = tag.toUpperCase();
      this._id = '';
      this.children = [];
      this.parentElement = null;
      this.hidden = false;
      this.value = '';
      this.title = '';
      this.textContent = '';
      this.dataset = {};
      this.attributes = new Map();
      this.events = new Map();
      this.scrollTop = 0;
      this.style = { minHeight: '', getPropertyValue: () => '', setProperty() {}, removeProperty() {} };
      this.classList = new FakeClassList(this);
      if (id) this.id = id;
      if (className) this.className = className;
    }
    get id() { return this._id; }
    set id(val) {
      if (this._id) byId.delete(this._id);
      this._id = val;
      if (val) byId.set(val, this);
    }
    get className() { return [...this.classList.set].join(' '); }
    set className(val) {
      this.classList.set = new Set(String(val || '').split(/\s+/).filter(Boolean));
    }
    get firstChild() { return this.children[0] || null; }
    get firstElementChild() { return this.children[0] || null; }
    setAttribute(k, v) { this.attributes.set(k, String(v)); }
    getAttribute(k) { return this.attributes.get(k) ?? null; }
    addEventListener(type, fn) {
      if (!this.events.has(type)) this.events.set(type, []);
      this.events.get(type).push(fn);
    }
    dispatch(type, event = {}) {
      event.target = event.target || this;
      event.stopPropagation = event.stopPropagation || (() => {});
      for (const fn of this.events.get(type) || []) fn(event);
    }
    _detach(child) {
      if (child.parentElement) {
        const arr = child.parentElement.children;
        const idx = arr.indexOf(child);
        if (idx >= 0) arr.splice(idx, 1);
      }
    }
    append(...nodes) {
      for (const n of nodes) {
        this._detach(n);
        this.children.push(n);
        n.parentElement = this;
      }
    }
    insertBefore(node, ref) {
      this._detach(node);
      const idx = ref ? this.children.indexOf(ref) : -1;
      if (idx >= 0) this.children.splice(idx, 0, node);
      else this.children.push(node);
      node.parentElement = this;
    }
    before(...nodes) {
      if (!this.parentElement) return;
      for (const n of nodes) this.parentElement.insertBefore(n, this);
    }
    contains(other) {
      if (other === this) return true;
      return this.children.some(c => c.contains(other));
    }
    _match(sel) {
      if (sel.startsWith('#')) return this.id === sel.slice(1);
      if (sel.startsWith('.')) return this.classList.contains(sel.slice(1));
      if (sel === 'button[data-cols]') return this.tagName === 'BUTTON' && 'cols' in this.dataset;
      if (sel === 'small') return this.tagName === 'SMALL';
      return false;
    }
    querySelectorAll(sel) {
      // 支持简单的父子组合如 `#a > .b` 或 `#a .b`
      const parts = sel.split(/\s*>\s*|\s+/).filter(Boolean);
      const out = [];
      const walk = node => {
        for (const c of node.children) {
          if (parts.length === 1) {
            if (c._match(parts[0])) out.push(c);
          } else if (parts.length === 2) {
            if (c._match(parts[1]) && node._match(parts[0])) out.push(c);
          }
          walk(c);
        }
      };
      walk(this);
      return out;
    }
    querySelector(sel) { return this.querySelectorAll(sel)[0] || null; }
  }

  const rootEl = new FakeElement('html');
  rootEl.lang = 'zh-CN';
  const body = new FakeElement('body');
  rootEl.append(body);

  const header = new FakeElement('header', 'task-header');
  const taskState = new FakeElement('button', 'task-state');
  taskState.textContent = '/tmp/my-project';
  const taskTools = new FakeElement('div', 'task-tools', 'task-tools');
  header.append(taskState, taskTools);

  const layout = new FakeElement('section', 'task-layout');
  const empty = new FakeElement('div', 'empty');
  const toolbar = new FakeElement('div', '', 'directory-toolbar');
  const memo = new FakeElement('button', 'directory-memo');
  const delBtn = new FakeElement('button', 'directory-delete');
  toolbar.append(memo, delBtn);

  const stats = new FakeElement('div', 'directory-stats');
  const statRun = new FakeElement('button', '', 'directory-stat green');
  const statAll = new FakeElement('button', '', 'directory-stat purple');
  const statAllSmall = new FakeElement('small');
  statAllSmall.textContent = '10 个已归档 · 2 个 WT';
  statAll.append(statAllSmall);
  stats.append(statRun, statAll);

  const panel = new FakeElement('section', 'directory-task-panel', 'directory-task-panel');
  const panelHead = new FakeElement('div', 'directory-task-panel-head', 'directory-task-panel-head');
  const realHeading = new FakeElement('div', 'directory-task-real-heading', 'section-heading');
  const headingActions = new FakeElement('div', '', 'directory-task-heading-actions');
  const sortEl = new FakeElement('div', 'directory-task-sort');
  const countEl = new FakeElement('span', 'directory-overview-count');
  headingActions.append(sortEl, countEl);
  realHeading.append(headingActions);
  const controls = new FakeElement('div', 'directory-task-controls');
  const statusSelect = new FakeElement('select', 'directory-task-status');
  statusSelect.value = 'all';
  controls.append(statusSelect);
  panelHead.append(realHeading, controls);

  const list = new FakeElement('div', 'directory-task-list');
  const row = new FakeElement('div', '', 'directory-task-row');
  const rowOpen = new FakeElement('button', '', 'task-row-open');
  const rowDel = new FakeElement('button', '', 'task-delete');
  row.append(rowOpen, rowDel);
  list.append(row);
  panel.append(panelHead, list);

  const git = new FakeElement('section', 'directory-git');
  const gitHead = new FakeElement('div', '', 'section-heading');
  const gitBrief = new FakeElement('div', 'directory-git-brief');
  const gitChip = new FakeElement('span', '', 'directory-git-chip warn');
  gitChip.textContent = '↑ 2 个提交未推送';
  gitBrief.append(gitChip);
  const wtSummary = new FakeElement('span', 'directory-worktree-summary');
  wtSummary.textContent = '3 个活跃';
  git.append(gitHead, gitBrief, wtSummary);

  const form = new FakeElement('form', 'quick-task-form', 'is-folded');
  const expand = new FakeElement('button', 'quick-task-expand');
  const aux = new FakeElement('div', '', 'mc-composer__aux');
  const input = new FakeElement('textarea', 'quick-task-input');
  form.append(expand, aux, input);

  const slot = new FakeElement('div', 'quick-task-slot');
  empty.append(toolbar, stats, panel, git, form);
  layout.append(empty);
  body.append(header, layout, slot);

  const doc = {
    readyState: 'complete',
    documentElement: rootEl,
    body,
    getElementById: id => byId.get(id) || null,
    createElement: tag => new FakeElement(tag),
    querySelector: sel => body.querySelector(sel),
    querySelectorAll: sel => body.querySelectorAll(sel),
    addEventListener: (t, fn) => {
      if (!listeners.has(t)) listeners.set(t, []);
      listeners.get(t).push(fn);
    },
    dispatchDoc: (t, ev) => {
      for (const fn of listeners.get(t) || []) fn(ev);
    },
  };

  return { doc, els: { header, taskTools, layout, empty, toolbar, memo, delBtn, stats, statRun, statAll, panel, panelHead, headingActions, sortEl, countEl, controls, statusSelect, list, row, rowOpen, rowDel, git, form, expand, input, slot } };
}

test('air-directory-workbench mounts on desktop directory home and restores cleanly when leaving', () => {
  const { doc, els } = makeMiniDom();
  const storage = new Map();
  let desktop = true;
  const winListeners = new Map();
  const win = {
    document: doc,
    t: k => ({ airNewTask: '新任务', airCodeAndWorktrees: '代码与 Worktree', close: '关闭', airGitCollapse: '收起' }[k] || k),
    matchMedia: () => ({ matches: desktop }),
    localStorage: {
      getItem: k => (storage.has(k) ? storage.get(k) : null),
      setItem: (k, v) => storage.set(k, String(v)),
    },
    MutationObserver: class {
      constructor(cb) { this.cb = cb; }
      observe() {}
    },
    requestAnimationFrame: fn => fn(),
    addEventListener: (t, fn) => {
      if (!winListeners.has(t)) winListeners.set(t, []);
      winListeners.get(t).push(fn);
    },
  };

  vm.runInNewContext(read('public/air-directory-workbench.js'), { window: win, document: doc });

  // 1. 桌面目录页自动挂载工作台
  assert.equal(doc.body.classList.contains('air-dir-workbench'), true);
  assert.equal(els.toolbar.parentElement, els.header, 'toolbar should reparent into #task-header');
  assert.equal(els.stats.parentElement, els.panelHead, '#directory-stats should reparent into panel head');
  assert.equal(els.sortEl.parentElement, els.controls, 'sort switch moves into controls row');
  assert.equal(els.countEl.parentElement, els.controls, 'count moves into controls row');
  assert.equal(els.statAll.classList.contains('is-active'), true, 'active stat tab matches status select');
  assert.equal(els.statRun.classList.contains('is-active'), false);
  assert.match(els.statAll.title, /10 个已归档/);

  // 2. 行尾按钮被包进 .wb-row-actions
  const actionBox = els.row.querySelector('.wb-row-actions');
  assert.ok(actionBox, 'row actions wrapper created');
  assert.equal(els.rowDel.parentElement, actionBox);

  // 3. Git 胶囊同步文本并可切换浮层开关
  const gitPill = doc.getElementById('directory-git-pill');
  assert.ok(gitPill);
  assert.equal(gitPill.hidden, false);
  assert.match(gitPill.textContent, /2 个提交未推送/);
  assert.match(gitPill.textContent, /3 WT/);
  assert.equal(gitPill.classList.contains('is-warn'), true);
  gitPill.dispatch('click');
  assert.equal(els.git.classList.contains('is-wb-open'), true);
  doc.dispatchDoc('keydown', { key: 'Escape' });
  assert.equal(els.git.classList.contains('is-wb-open'), false);

  // 4. 列数切换生效并持久化
  const colSwitch = doc.getElementById('directory-col-switch');
  const col3 = colSwitch.querySelectorAll('button[data-cols]').find(b => b.dataset.cols === '3');
  col3.dispatch('click');
  assert.equal(els.list.dataset.wbCols, '3');
  assert.equal(storage.get('multicc.air.dirCols'), '3');

  // 5. 切窄屏（≤760px）或离开目录页时原样归位
  desktop = false;
  for (const fn of winListeners.get('resize') || []) fn();
  assert.equal(doc.body.classList.contains('air-dir-workbench'), false);
  assert.equal(els.toolbar.parentElement, els.empty, 'toolbar restored to #empty');
  assert.equal(els.stats.parentElement, els.empty, 'stats restored to #empty');
  assert.equal(els.sortEl.parentElement, els.headingActions, 'sort restored to heading');
  assert.equal(els.countEl.parentElement, els.headingActions, 'count restored to heading');
});

test('dynamic page size adapts to list height and column count, avoids jitter, and resets on mobile', () => {
  const { doc, els } = makeMiniDom();
  els.list.clientHeight = 620;
  els.row.getBoundingClientRect = () => ({ height: 50 });

  const storage = new Map();
  let desktop = true;
  let notified = 0;
  const winListeners = new Map();
  const win = {
    document: doc,
    innerWidth: 1440,
    t: k => k,
    matchMedia: q => ({ matches: q.includes('max-width') ? !desktop : desktop }),
    localStorage: {
      getItem: k => (storage.has(k) ? storage.get(k) : null),
      setItem: (k, v) => storage.set(k, String(v)),
    },
    MutationObserver: class { observe() {} },
    requestAnimationFrame: fn => fn(),
    addEventListener: (t, fn) => {
      if (!winListeners.has(t)) winListeners.set(t, []);
      winListeners.get(t).push(fn);
    },
  };

  // 先加载真实 air-task-pager.js，再加载 air-directory-workbench.js
  vm.runInNewContext(read('public/air-task-pager.js'), { window: win, document: doc });
  win.MultiCCAirTaskPager.bind(() => { notified++; });
  vm.runInNewContext(read('public/air-directory-workbench.js'), { window: win, document: doc });

  // 默认 2 列：floor((620 - 8) / 50) = 12 行 × 2 列 = 24 条/页
  assert.equal(win.MultiCCAirTaskPager.pageSize(), 24);
  assert.equal(storage.get('multicc.air.dirPageSize'), '24');
  assert.ok(notified >= 1);

  // 小幅抖动（±10px < 18px 滞回阈值）绝不触发重算或跳行闪烁
  const beforeJitter = notified;
  els.list.clientHeight = 606; // 若无滞回会从 12 行掉到 11 行
  win.MultiCCAirDirectoryWorkbench.syncPageSize(true);
  assert.equal(win.MultiCCAirTaskPager.pageSize(), 24, 'small height jitter must not flip row count');
  assert.equal(notified, beforeJitter);

  // 切到 3 列：强制重算 → floor((606 - 8) / 50) = 11 行 × 3 列 = 33 条/页（整除 3，不缺角）
  const colSwitch = doc.getElementById('directory-col-switch');
  colSwitch.querySelectorAll('button[data-cols]').find(b => b.dataset.cols === '3').dispatch('click');
  assert.equal(win.MultiCCAirTaskPager.pageSize(), 33);

  // 超高外接屏：上限不超过后端 50，且 3 列对齐到 48（16 × 3）
  els.list.clientHeight = 1400;
  win.MultiCCAirDirectoryWorkbench.syncPageSize(true);
  assert.equal(win.MultiCCAirTaskPager.pageSize(), 48);

  // 切到 1 列：floor((1400 - 8) / 50) = 27 条/页
  colSwitch.querySelectorAll('button[data-cols]').find(b => b.dataset.cols === '1').dispatch('click');
  assert.equal(win.MultiCCAirTaskPager.pageSize(), 27);

  // 回到手机端时恢复默认每页 20 条
  desktop = false;
  for (const fn of winListeners.get('resize') || []) fn();
  assert.equal(win.MultiCCAirTaskPager.pageSize(), 20);
});

test('air-directory-workbench restores DOM nodes even if pager callback throws during unmount', () => {
  const { doc, els } = makeMiniDom();
  const winListeners = new Map();
  let desktop = true;
  let shouldThrow = false;
  const win = {
    document: doc,
    innerWidth: 1440,
    matchMedia: () => ({ matches: desktop }),
    localStorage: { getItem: () => null, setItem() {} },
    MutationObserver: class { observe() {} },
    requestAnimationFrame: fn => fn(),
    addEventListener: (t, fn) => {
      if (!winListeners.has(t)) winListeners.set(t, []);
      winListeners.get(t).push(fn);
    },
    MultiCCAirTaskPager: {
      PAGE_SIZE: 20,
      setPageSize() {
        if (shouldThrow) throw new Error('simulated render failure');
      },
    },
  };

  vm.runInNewContext(read('public/air-directory-workbench.js'), { window: win, document: doc });
  assert.equal(doc.body.classList.contains('air-dir-workbench'), true);
  assert.equal(els.toolbar.parentElement, els.header);
  assert.equal(els.stats.parentElement, els.panelHead);

  shouldThrow = true;
  desktop = false;
  assert.throws(() => {
    for (const fn of winListeners.get('resize') || []) fn();
  }, /simulated render failure/);

  assert.equal(doc.body.classList.contains('air-dir-workbench'), false);
  assert.equal(els.toolbar.parentElement, els.empty, 'toolbar must be restored before pager callback');
  assert.equal(els.stats.parentElement, els.empty, 'stats must be restored before pager callback');
  assert.equal(els.sortEl.parentElement, els.headingActions, 'sort control must be restored before pager callback');
  assert.equal(els.countEl.parentElement, els.headingActions, 'count label must be restored before pager callback');
});

test('air-sync keeps previous cached rows while fetching a resized limit on the same page', async () => {
  const airSync = require(path.join(root, 'public/air-sync.js'));
  const resolvers = [];
  const tasks24 = Array.from({ length: 24 }, (_, i) => ({ id: `t${i + 1}`, dirId: 'd1', status: 'active' }));
  const tasks36 = Array.from({ length: 36 }, (_, i) => ({ id: `t${i + 1}`, dirId: 'd1', status: 'active' }));

  const client = airSync.create({
    request: url => new Promise(resolve => resolvers.push({ url, resolve })),
    Socket: null,
  });

  // 首次 sync
  const syncP = client.sync();
  resolvers.shift().resolve({ cursor: 'g1:1', tasks: tasks24.slice(0, 10), directories: [{ id: 'd1' }] });
  await syncP;

  // 拉取 limit=24
  client.page('directory', { dirId: 'd1', status: 'all', page: 1, limit: 24 });
  assert.equal(resolvers.length, 1);
  resolvers.shift().resolve({ ok: true, cursor: 'g1:1', page: 1, pages: 4, total: 96, tasks: tasks24 });
  await new Promise(r => setImmediate(r));

  // 同一页切 limit=36：请求在途时不应闪回空列表或 loading=true
  const duringResize = client.page('directory', { dirId: 'd1', status: 'all', page: 1, limit: 36 });
  assert.equal(duringResize.loading, false);
  assert.equal(duringResize.tasks.length, 24);

  // 新页响应到达后原子更新为 36 条
  resolvers.shift().resolve({ ok: true, cursor: 'g1:1', page: 1, pages: 3, total: 96, tasks: tasks36 });
  await new Promise(r => setImmediate(r));
  const afterResize = client.page('directory', { dirId: 'd1', status: 'all', page: 1, limit: 36 });
  assert.equal(afterResize.tasks.length, 36);
  client.close();
});

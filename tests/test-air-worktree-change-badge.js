'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const ROOT = path.resolve(__dirname, '..');

function makeElement(tag) {
  const attrs = new Map();
  const el = {
    tagName: String(tag).toUpperCase(),
    className: '',
    textContent: '',
    title: '',
    dataset: {},
    style: {},
    children: [],
    childNodes: [],
    parentElement: null,
    isConnected: true,
    setAttribute(k, v) { attrs.set(k, String(v)); },
    getAttribute(k) { return attrs.has(k) ? attrs.get(k) : null; },
    removeAttribute(k) { attrs.delete(k); },
    append(...nodes) {
      for (const n of nodes) {
        if (!n) continue;
        const item = typeof n === 'string' ? { nodeType: 3, textContent: n } : n;
        item.parentElement = el;
        el.childNodes.push(item);
        if (item.tagName) el.children.push(item);
      }
    },
    replaceChildren(...nodes) {
      el.children = [];
      el.childNodes = [];
      el.append(...nodes);
    },
    querySelectorAll(selector) {
      const out = [];
      const cls = selector.startsWith('.') ? selector.slice(1) : null;
      const walk = node => {
        for (const child of node.children || []) {
          if (cls && String(child.className || '').split(/\s+/).includes(cls)) out.push(child);
          walk(child);
        }
      };
      walk(el);
      return out;
    },
    querySelector(selector) { return el.querySelectorAll(selector)[0] || null; },
  };
  return el;
}

function loadAirAdmin(locale = 'zh') {
  const store = new Map([['multicc_lang', locale]]);
  const document = {
    documentElement: { lang: locale },
    createElement: makeElement,
    createTextNode: text => ({ nodeType: 3, textContent: String(text) }),
    addEventListener() {},
    querySelectorAll() { return []; },
    getElementById() { return null; },
  };
  const ctx = {
    window: null,
    document,
    addEventListener() {},
    removeEventListener() {},
    localStorage: {
      getItem: k => (store.has(k) ? store.get(k) : null),
      setItem: (k, v) => store.set(k, String(v)),
      removeItem: k => store.delete(k),
    },
    location: { reload() {}, search: '' },
    requestAnimationFrame: fn => fn(),
    setTimeout,
    clearTimeout,
    URLSearchParams,
    Date,
    console,
  };
  ctx.window = ctx;
  vm.createContext(ctx);
  for (const file of ['public/i18n-catalog.js', 'public/i18n.js', 'public/status-presentation.js', 'public/air-admin.js']) {
    vm.runInContext(fs.readFileSync(path.join(ROOT, file), 'utf8'), ctx, { filename: file });
  }
  return ctx;
}

test('worktreeChangeBadge renders explicit unmerged / dirty pill labels in zh and en', () => {
  const zh = loadAirAdmin('zh').MultiCCAirAdmin;
  const aheadBadge = zh.worktreeChangeBadge({ id: 't1', worktreeChanges: { dirty: false, ahead: 1 } });
  assert.ok(aheadBadge);
  assert.equal(aheadBadge.className, 'worktree-change-badge');
  assert.equal(aheadBadge.textContent, '⎇ 1 未合入');
  assert.equal(aheadBadge.title, 'Worktree 有 1 个提交尚未合并');
  assert.equal(aheadBadge.getAttribute('aria-label'), 'Worktree 有 1 个提交尚未合并');

  const dirtyBadge = zh.worktreeChangeBadge({ id: 't2', worktreeChanges: { dirty: true, ahead: 0 } });
  assert.equal(dirtyBadge.textContent, '⎇ 未提交');
  assert.equal(dirtyBadge.title, 'Worktree 有未提交改动');

  const bothBadge = zh.worktreeChangeBadge({ id: 't3', worktreeChanges: { dirty: true, ahead: 3 } });
  assert.equal(bothBadge.textContent, '⎇ 未提交 · +3');
  assert.equal(bothBadge.title, 'Worktree 有未提交改动，另有 3 个提交尚未合并');

  const compactAhead = zh.worktreeChangeBadge({ id: 't4', worktreeChanges: { dirty: false, ahead: 2 } }, { compact: true });
  assert.equal(compactAhead.className, 'worktree-change-badge is-compact');
  assert.equal(compactAhead.textContent, '⎇ +2');

  const compactBoth = zh.worktreeChangeBadge({ id: 't5', worktreeChanges: { dirty: true, ahead: 2 } }, { compact: true });
  assert.equal(compactBoth.textContent, '⎇ ●+2');

  assert.equal(zh.worktreeChangeBadge({ id: 't6', worktreeChanges: { dirty: false, ahead: 0 } }), null);
  assert.equal(zh.worktreeChangeBadge({ id: 't7', worktreeChanges: null }), null);

  const en = loadAirAdmin('en').MultiCCAirAdmin;
  assert.equal(en.worktreeChangeBadge({ id: 't1', worktreeChanges: { dirty: false, ahead: 1 } }).textContent, '⎇ +1 unmerged');
  assert.equal(en.worktreeChangeBadge({ id: 't2', worktreeChanges: { dirty: true, ahead: 0 } }).textContent, '⎇ Uncommitted');
  assert.equal(en.worktreeChangeBadge({ id: 't3', worktreeChanges: { dirty: true, ahead: 2 } }).textContent, '⎇ Dirty · +2');
});

test('all web card templates include worktreeChangeBadge or pendingWorktree markers', () => {
  const airJs = fs.readFileSync(path.join(ROOT, 'public/air.js'), 'utf8');
  const airAdminJs = fs.readFileSync(path.join(ROOT, 'public/air-admin.js'), 'utf8');
  const airEmployeesJs = fs.readFileSync(path.join(ROOT, 'public/air-employees.js'), 'utf8');

  // Sidebar cards render worktree badge in .task-foot (not inside line-clamped <strong>).
  assert.match(airJs, /const foot = node\('span', null, 'task-foot'\);/);
  assert.match(airJs, /if \(worktreeBadge\) foot\.append\(worktreeBadge\);/);

  // Pinned tabs render compact badge on capsule and full badge on hover panel.
  assert.match(airJs, /worktreeChangeBadge\?\.\(task, \{ compact: true \}\)/);
  assert.match(airJs, /if \(panelWt\) panelMeta\.append\(panelWt\);/);

  // Command palette and directory library cards include unmerged markers.
  assert.match(airJs, /worktreeChanges: task\.worktreeChanges \|\| null/);
  assert.match(airJs, /airDirPendingWorktree/);

  // Console priority cards and console directory cards include unmerged markers.
  assert.match(airAdminJs, /const priorityHead = make\('div', null, 'console-priority-head'\);/);
  assert.match(airAdminJs, /directory-card-unmerged/);

  // Employee task cards include worktree badge.
  assert.match(airEmployeesJs, /worktreeChangeBadge\?\.\(tk\)/);
});

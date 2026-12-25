'use strict';

const assert = require('assert');
const fs = require('fs');
const path = require('path');
const test = require('node:test');
const vm = require('vm');

const ROOT = path.join(__dirname, '..');
const STATUS_FILE = path.join(ROOT, 'public', 'chat-worktree-status.js');
const SYNC_FILE = path.join(ROOT, 'public', 'chat-worktree-sync.js');

// Hand-rolled element: supports basic DOM tree, classList, selector lookup for
// `.worktree-force-sync-btn` / `.merge-hint-text`, and `isConnected` tracking so
// both chat-worktree-status.js and chat-worktree-sync.js run dependency-free.
function createElement(tag, elements) {
  const classes = new Set();
  const element = {
    tagName: tag,
    children: [],
    className: '',
    _id: '',
    get id() { return element._id; },
    set id(value) {
      if (elements && element._id && elements.get(element._id) === element) {
        elements.delete(element._id);
      }
      element._id = value || '';
      if (elements && element._id) elements.set(element._id, element);
    },
    textContent: '',
    title: '',
    type: '',
    hidden: false,
    disabled: false,
    onclick: null,
    parentNode: null,
    isConnected: false,
    classList: {
      add(...names) { names.forEach(name => classes.add(name)); },
      remove(...names) { names.forEach(name => classes.delete(name)); },
      contains(name) { return classes.has(name); },
      toggle(name, on) {
        const want = on === undefined ? !classes.has(name) : !!on;
        if (want) classes.add(name); else classes.delete(name);
        return want;
      },
    },
    appendChild(child) {
      child.parentNode = element;
      setConnected(child, element.isConnected);
      element.children.push(child);
      return child;
    },
    insertBefore(child, ref) {
      child.parentNode = element;
      setConnected(child, element.isConnected);
      const idx = ref ? element.children.indexOf(ref) : -1;
      if (idx >= 0) element.children.splice(idx, 0, child);
      else element.children.unshift(child);
      return child;
    },
    get nextSibling() {
      if (!element.parentNode) return null;
      const idx = element.parentNode.children.indexOf(element);
      return idx >= 0 ? element.parentNode.children[idx + 1] || null : null;
    },
    remove() {
      if (!element.parentNode) return;
      const index = element.parentNode.children.indexOf(element);
      if (index >= 0) element.parentNode.children.splice(index, 1);
      element.parentNode = null;
      setConnected(element, false);
      if (elements && element._id && elements.get(element._id) === element) {
        elements.delete(element._id);
      }
    },
    querySelector(selector) {
      const cls = selector.startsWith('.') ? selector.slice(1) : null;
      const id = selector.startsWith('#') ? selector.slice(1) : null;
      for (const child of element.children) {
        if (cls && (child.className.split(/\s+/).includes(cls) || child.classList.contains(cls))) return child;
        if (id && child.id === id) return child;
        const nested = child.querySelector(selector);
        if (nested) return nested;
      }
      return null;
    },
    querySelectorAll(selector) {
      const cls = selector.startsWith('.') ? selector.slice(1) : null;
      const id = selector.startsWith('#') ? selector.slice(1) : null;
      const results = [];
      for (const child of element.children) {
        if (cls && (child.className.split(/\s+/).includes(cls) || child.classList.contains(cls))) results.push(child);
        if (id && child.id === id) results.push(child);
        results.push(...child.querySelectorAll(selector));
      }
      return results;
    },
    set innerHTML(_value) {
      for (const child of element.children) {
        child.parentNode = null;
        setConnected(child, false);
        if (elements && child._id && elements.get(child._id) === child) elements.delete(child._id);
      }
      element.children.length = 0;
    },
    get innerHTML() { return ''; },
  };
  return element;
}

function setConnected(node, connected) {
  node.isConnected = connected;
  for (const child of node.children) setConnected(child, connected);
}

function loadHarness() {
  const elements = new Map();
  const body = createElement('body', elements);
  body.isConnected = true;
  const document = {
    body,
    createElement: tag => createElement(tag, elements),
    getElementById(id) { return elements.get(id) || null; },
    querySelectorAll(selector) { return body.querySelectorAll(selector); },
  };
  const notices = [];
  const aiRequests = [];
  const window = {
    document,
    MultiCCWorktreeStatus: null,
    MultiCCWorktreeSync: null,
    fetch: async () => { throw new Error('fetch not stubbed'); },
    crypto: { randomUUID: () => `uuid-${++uuidSeq}` },
  };
  let uuidSeq = 0;
  const context = vm.createContext({
    window,
    document,
    URL,
    console,
    setTimeout,
    clearTimeout,
    fetch: (...args) => window.fetch(...args),
  });
  vm.runInContext(fs.readFileSync(SYNC_FILE, 'utf8'), context);
  vm.runInContext(fs.readFileSync(STATUS_FILE, 'utf8'), context);

  const tt = (key, params) => (params ? `${key}(${JSON.stringify(params)})` : key);
  const notice = text => notices.push(text);
  let requestImpl = async (url, options) => {
    aiRequests.push({ url, options });
    if (url.endsWith('/chat')) return { taskId: 'tsk-1', activeSessionId: 'task-1' };
    return { ok: true, decision: 'started' };
  };
  const syncRequest = window.MultiCCWorktreeSync.create({
    document,
    getSession: () => 'task-1',
    getShell: () => 'shell-1',
    readOnly: () => false,
    translate: tt,
    request: (url, options) => requestImpl(url, options),
    notice,
  });

  const bar = document.createElement('div');
  bar.id = 'worktree-bar';
  body.appendChild(bar);

  return {
    statusApi: window.MultiCCWorktreeStatus,
    syncApi: window.MultiCCWorktreeSync,
    syncRequest,
    document,
    body,
    bar,
    notices,
    aiRequests,
    window,
    tt,
    notice,
    setRequestImpl(fn) { requestImpl = fn; },
    api_: {
      errorText: failure => (failure && failure.message) || String(failure),
      errorFromPayload: (data, { response }) => new Error((data && data.error) || `HTTP ${response.status}`),
    },
  };
}

function createStatus(host, extra = {}) {
  return host.statusApi.create({
    document: host.document,
    tt: host.tt,
    withToken: url => url,
    sessionId: () => 'task-1',
    mergeButton: null,
    mergeHint: null,
    api: host.api_,
    notice: host.notice,
    syncRequest: host.syncRequest,
    ...extra,
  });
}

test('clean worktree shows only branch label and hides the align button', () => {
  const host = loadHarness();
  const status = createStatus(host);

  status.apply({ branch: 'multicc/task-1', baseBranch: 'main', behind: 0, mergeReady: false });

  assert.equal(host.bar.classList.contains('show'), true);
  assert.equal(host.bar.classList.contains('behind'), false);
  assert.equal(host.bar.children.length, 1, 'no sync button cluttering a clean status row');
  assert.equal(host.bar.children[0].textContent, '⎇ multicc/task-1');
  assert.equal(host.document.getElementById('worktree-sync-btn'), null);
  assert.equal(host.document.getElementById('worktree-force-sync-btn'), null);
});

test('a reclaimed worktree renders one align button and skips HTTP /sync on click', async () => {
  const host = loadHarness();
  const mergeButton = host.document.createElement('button');
  const mergeHint = host.document.createElement('div');
  const hintText = host.document.createElement('span');
  hintText.className = 'merge-hint-text';
  mergeHint.appendChild(hintText);

  let httpSyncCalled = false;
  host.window.fetch = async url => {
    if (url.endsWith('/sync')) httpSyncCalled = true;
    throw new Error(`unexpected fetch: ${url}`);
  };

  const status = createStatus(host, { mergeButton, mergeHint });
  status.apply({
    branch: 'multicc/task-1', baseBranch: 'main', behind: 2, ahead: 0,
    dirty: false, mergeReady: false, worktreeMissing: true,
  });

  assert.equal(host.bar.classList.contains('show'), true);
  assert.equal(host.bar.classList.contains('behind'), false, 'reclaim is not a "behind" state');
  assert.equal(host.bar.children[0].textContent, 'worktreeReclaimed');
  assert.equal(host.document.getElementById('worktree-sync-btn'), null);
  const btn = host.document.getElementById('worktree-force-sync-btn');
  assert.ok(btn, 'single align button is rendered for reclaimed checkout');
  assert.equal(btn.textContent, 'worktreeForceSync');
  assert.equal(host.bar.children.filter(c => c.tagName === 'button').length, 1);
  assert.deepEqual(host.notices, [], 'no behind warning for a delta that cannot be acted on');
  assert.equal(mergeHint.classList.contains('show'), false);

  await btn.onclick();
  assert.equal(httpSyncCalled, false, 'reclaimed worktree skips POST /sync');
  assert.equal(host.aiRequests.filter(r => r.url.endsWith('/messages')).length, 1, 'dispatches AI rebase directly');

  // The server may name the same reclaim through `reason` alone.
  status.apply({ branch: 'multicc/task-1', baseBranch: 'main', behind: 0, reason: 'hibernated' });
  assert.equal(host.bar.children[0].textContent, 'worktreeReclaimed');
  assert.ok(host.document.getElementById('worktree-force-sync-btn'));
});

test('behind worktree renders only one button and stops after 200 OK fast sync without AI message', async () => {
  const host = loadHarness();
  const status = createStatus(host);
  const fetchCalls = [];
  host.window.fetch = async (url, options) => {
    fetchCalls.push({ url, method: (options && options.method) || 'GET' });
    if (url.endsWith('/sync')) {
      return {
        ok: true,
        status: 200,
        json: async () => ({ merged: true, baseBranch: 'main', commits: 2, committed: false }),
      };
    }
    if (url.includes('/merge-status')) {
      return {
        ok: true,
        status: 200,
        json: async () => ({ branch: 'multicc/task-1', baseBranch: 'main', behind: 0, mergeReady: false }),
      };
    }
    throw new Error(`unexpected url: ${url}`);
  };

  status.apply({ branch: 'multicc/task-1', baseBranch: 'main', behind: 2, mergeReady: false });

  assert.equal(host.bar.classList.contains('behind'), true);
  assert.equal(host.bar.children[0].textContent, 'behindLabel({"branch":"multicc/task-1","base":"main","n":2})');
  assert.equal(host.document.getElementById('worktree-sync-btn'), null, 'legacy sync button is gone');
  const buttons = host.bar.children.filter(c => c.tagName === 'button');
  assert.equal(buttons.length, 1, 'exactly one unified sync button on #worktree-bar');
  const btn = buttons[0];
  assert.equal(btn.id, 'worktree-force-sync-btn');
  assert.equal(btn.textContent, 'worktreeForceSync');
  assert.equal(host.notices.length, 1);
  assert.match(host.notices[0], /^behindBanner/);

  // A later poll that repeats the same delta must not warn again.
  status.apply({ branch: 'multicc/task-1', baseBranch: 'main', behind: 2, mergeReady: false });
  assert.equal(host.notices.length, 1);

  await host.document.getElementById('worktree-force-sync-btn').onclick();

  assert.deepEqual(fetchCalls, [
    { url: '/api/sessions/task-1/sync', method: 'POST' },
    { url: '/api/sessions/task-1/merge-status', method: 'GET' },
  ]);
  assert.equal(host.aiRequests.length, 0, '200 OK fast sync must not spend AI tokens');
  assert.match(host.notices[1], /^✓ 已从 main 同步 2 个提交/);
  // After refresh reports behind === 0, the clean status bar must hide the button
  // and the finally-render must not resurrect it.
  assert.equal(host.document.getElementById('worktree-force-sync-btn'), null);
  assert.equal(host.bar.children.length, 1);
  assert.equal(host.bar.children[0].textContent, '⎇ multicc/task-1');
});

test('behind worktree 409 conflict automatically falls back to AI rebase, blocks double-click, and preserves retry idempotency', async () => {
  const host = loadHarness();
  const status = createStatus(host);
  let releaseSync;
  const syncGate = new Promise(resolve => { releaseSync = resolve; });
  let syncCalls = 0;
  let aiFail = true;

  host.window.fetch = async url => {
    if (url.endsWith('/sync')) {
      syncCalls += 1;
      await syncGate;
      return {
        ok: false,
        status: 409,
        json: async () => ({
          ok: false,
          conflicts: ['src/app.js'],
          error: 'rebase conflict',
        }),
      };
    }
    if (url.includes('/merge-status')) {
      return {
        ok: true,
        status: 200,
        json: async () => ({ branch: 'multicc/task-1', baseBranch: 'main', behind: 2, conflict: false }),
      };
    }
    throw new Error(`unexpected url: ${url}`);
  };
  host.setRequestImpl(async (url, options) => {
    host.aiRequests.push({ url, options });
    if (url.endsWith('/chat')) return { taskId: 'tsk-1', activeSessionId: 'task-1' };
    if (aiFail) throw new Error('temporary 503');
    return { ok: true, decision: 'queued' };
  });

  status.apply({ branch: 'multicc/task-1', baseBranch: 'main', behind: 2, mergeReady: false });
  const btn = host.document.getElementById('worktree-force-sync-btn');

  // Start first click and fire an immediate double-click while Step 1 is in flight.
  const firstRun = btn.onclick();
  assert.equal(btn.disabled, true);
  assert.equal(btn.textContent, 'worktreeForceSyncSending');
  await btn.onclick();
  assert.equal(syncCalls, 1, 'double click during HTTP sync does not start a second request');

  releaseSync();
  await firstRun;

  assert.equal(syncCalls, 1);
  const firstPosts = host.aiRequests.filter(r => r.url.endsWith('/messages'));
  assert.equal(firstPosts.length, 1, '409 automatically hands off to AI rebase');
  assert.match(firstPosts[0].options.json.text, /rebase/);
  assert.match(firstPosts[0].options.json.text, /保留所有未提交/);
  assert.ok(host.notices.some(n => n.includes('src/app.js') && n.includes('AI')));

  // Because AI send failed, button enters retry mode and retrying skips /sync
  // while reusing the exact same clientMsgId.
  const retryBtn = host.document.getElementById('worktree-force-sync-btn');
  assert.equal(retryBtn.disabled, false);
  assert.equal(retryBtn.textContent, 'worktreeForceSyncRetry');

  aiFail = false;
  await retryBtn.onclick();

  assert.equal(syncCalls, 1, 'retrying a failed AI send skips POST /sync');
  const allPosts = host.aiRequests.filter(r => r.url.endsWith('/messages'));
  assert.equal(allPosts.length, 2);
  assert.equal(allPosts[0].options.json.clientMsgId, allPosts[1].options.json.clientMsgId, 'same receipt key reused');
  assert.equal(host.document.getElementById('worktree-force-sync-btn').textContent, 'worktreeForceSync');
  assert.ok(host.notices.includes('worktreeForceSyncSentQueued'));
});

test('blocked sync refusal (unmerged / dirty) automatically falls back to AI rebase even on legacy 400 status', async () => {
  const host = loadHarness();
  const status = createStatus(host);
  host.window.fetch = async url => {
    if (url.endsWith('/sync')) {
      return {
        ok: false,
        status: 400,
        json: async () => ({
          ok: false,
          skipped: true,
          blocked: true,
          reasons: ['unmerged'],
          error: 'sync/rebase refused: unmerged',
        }),
      };
    }
    if (url.includes('/merge-status')) {
      return {
        ok: true,
        status: 200,
        json: async () => ({ branch: 'multicc/task-1', baseBranch: 'main', behind: 2, ahead: 1 }),
      };
    }
    throw new Error(`unexpected url: ${url}`);
  };

  status.apply({ branch: 'multicc/task-1', baseBranch: 'main', behind: 2, ahead: 1, mergeReady: false });
  const btn = host.document.getElementById('worktree-force-sync-btn');
  await btn.onclick();

  const aiPosts = host.aiRequests.filter(r => r.url.endsWith('/messages'));
  assert.equal(aiPosts.length, 1, 'blocked sync automatically hands off to AI rebase');
  assert.match(aiPosts[0].options.json.text, /rebase/);
  assert.ok(host.notices.some(n => n.includes('unmerged') && n.includes('AI')));
});

test('non-409 sync failure reports error without sending an AI message', async () => {
  const host = loadHarness();
  const status = createStatus(host);
  host.window.fetch = async url => {
    if (url.endsWith('/sync')) {
      return {
        ok: false,
        status: 500,
        json: async () => ({ ok: false, error: 'git binary missing' }),
      };
    }
    throw new Error(`unexpected url: ${url}`);
  };

  status.apply({ branch: 'multicc/task-1', baseBranch: 'main', behind: 2, mergeReady: false });
  const btn = host.document.getElementById('worktree-force-sync-btn');
  await btn.onclick();

  assert.equal(host.aiRequests.length, 0, '500 failure must not trigger AI sync');
  assert.equal(host.notices.length, 2);
  assert.match(host.notices[1], /^✗ 同步失败：git binary missing/);
  assert.equal(btn.disabled, false);
  assert.equal(btn.textContent, 'worktreeForceSync');
});

test('conflicted worktree renders one button on status row and one on conflict banner with unique id, and skips /sync', async () => {
  const host = loadHarness();
  const status = createStatus(host);
  let httpSyncCalled = false;
  host.window.fetch = async url => {
    if (url.endsWith('/sync')) httpSyncCalled = true;
    throw new Error(`unexpected url: ${url}`);
  };

  status.apply({ branch: 'multicc/task-1', baseBranch: 'main', behind: 0, conflict: true, conflictFiles: ['a.js'] });

  assert.equal(host.document.querySelectorAll('#worktree-force-sync-btn').length, 1, 'id stays unique on #worktree-bar');
  const conflictBar = host.document.getElementById('worktree-conflict-bar');
  assert.ok(conflictBar);
  const conflictBtn = conflictBar.querySelector('.worktree-force-sync-btn');
  assert.ok(conflictBtn, 'conflict banner carries the align button');
  assert.equal(conflictBtn.id, '', 'conflict banner button does not duplicate the id');

  await conflictBtn.onclick();
  assert.equal(httpSyncCalled, false, 'already-conflicted worktree skips POST /sync');
  assert.equal(host.aiRequests.filter(r => r.url.endsWith('/messages')).length, 1);

  // Clearing conflict with behind === 0 removes both the conflict banner and the top-bar button.
  status.apply({ branch: 'multicc/task-1', baseBranch: 'main', behind: 0, conflict: false, conflictFiles: [] });
  assert.equal(host.document.getElementById('worktree-conflict-bar'), null);
  assert.equal(host.document.getElementById('worktree-force-sync-btn'), null);
});

test('fresh merge refresh bypasses the poll cache and returns the authoritative state', async () => {
  const host = loadHarness();
  const mergeButton = host.document.createElement('button');
  const calls = [];
  host.window.fetch = async url => {
    calls.push(url);
    return { ok: true, json: async () => ({ mergeReady: true, dirty: true, ahead: 0, behind: 0 }) };
  };
  const status = createStatus(host, { mergeButton });

  const state = await status.refresh({ fresh: true });
  assert.equal(calls[0], '/api/sessions/task-1/merge-status?refresh=1');
  assert.equal(state.mergeReady, true);
  assert.equal(mergeButton.classList.contains('merge-ready'), true);
});

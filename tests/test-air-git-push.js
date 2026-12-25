'use strict';

const assert = require('assert');
const fs = require('fs');
const path = require('path');
const test = require('node:test');
const vm = require('vm');

const root = path.join(__dirname, '..');

test('air.html loads air-git-push assets before air.js', () => {
  const html = fs.readFileSync(path.join(root, 'public', 'air.html'), 'utf8');
  const cssPos = html.indexOf('href="air-git-push.css"');
  const pushPos = html.indexOf('src="air-git-push.js"');
  const credPos = html.indexOf('src="air-git-credentials.js"');
  const airPos = html.indexOf('src="air.js"');
  assert.ok(cssPos > 0, 'air-git-push.css must be linked in air.html');
  assert.ok(pushPos > 0 && pushPos < airPos, 'air-git-push.js must load before air.js');
  assert.ok(credPos > 0 && credPos < airPos, 'air-git-credentials.js must load before air.js');
});

test('air-git-push.js handles multi-host protocols and structured git error codes', () => {
  const src = fs.readFileSync(path.join(root, 'public', 'air-git-push.js'), 'utf8');
  for (const code of [
    'git_auth_required',
    'git_remote_ahead',
    'git_sync_conflict',
    'git_permission_denied',
    'git_repo_not_found',
    'git_network_error',
  ]) {
    assert.ok(src.includes(code), `air-git-push.js must handle ${code}`);
  }
  assert.ok(src.includes('/api/git/credentials'), 'must save credentials via /api/git/credentials');
  assert.ok(src.includes('/push-info'), 'must fetch directory push-info');
  assert.ok(src.includes('/sync'), 'must support remote sync');
  assert.ok(src.includes('/remote'), 'must support binding/creating remote');
  assert.ok(src.includes('httpsEquivalentUrl'), 'must support SSH-to-HTTPS switch');
});

test('air-admin.js and air.js register gitauth settings panel', () => {
  const admin = fs.readFileSync(path.join(root, 'public', 'air-admin.js'), 'utf8');
  const air = fs.readFileSync(path.join(root, 'public', 'air.js'), 'utf8');
  assert.ok(admin.includes("gitauth: { module: 'MultiCCAirGitAuth' }"));
  assert.ok(admin.includes("['secrets', 'gitauth', 'storage']"));
  assert.ok(air.includes('gitauth: [t('));
});

test('air.js does not call undefined directory() helper in git push/paint handlers', () => {
  const air = fs.readFileSync(path.join(root, 'public', 'air.js'), 'utf8');
  assert.equal(/\bdirectory\s*\(\)/.test(air), false, 'air.js must not call undefined directory()');
  assert.ok(
    air.includes('data?.directories?.find(item => item.id === directoryId)?.name'),
    'paintDirectoryGit must resolve directory name from data.directories'
  );
  assert.ok(
    air.includes('data?.directories?.find(item => item.id === dirId)?.name'),
    'openPushRepoDialog must resolve directory name from data.directories'
  );
});

test('clicking Change Remote inside Push dialog opens Remote dialog despite async dialog.close()', async () => {
  function makeNode(tag) {
    const node = {
      tagName: tag.toUpperCase(),
      className: '',
      textContent: '',
      children: [],
      parentNode: null,
      open: false,
      attrs: {},
      get isConnected() {
        let cur = this;
        while (cur) {
          if (cur === doc.body) return true;
          cur = cur.parentNode;
        }
        return false;
      },
      setAttribute(k, v) { this.attrs[k] = String(v); },
      append(...items) {
        for (const item of items) {
          if (!item) continue;
          item.parentNode = this;
          this.children.push(item);
        }
      },
      replaceChildren(...items) {
        for (const c of this.children) c.parentNode = null;
        this.children = [];
        this.append(...items);
      },
      remove() {
        if (!this.parentNode) return;
        const idx = this.parentNode.children.indexOf(this);
        if (idx >= 0) this.parentNode.children.splice(idx, 1);
        this.parentNode = null;
      },
      focus() {},
      showModal() { this.open = true; },
      close() {
        // Real browsers fire HTMLDialogElement `close` asynchronously!
        this.open = false;
        setTimeout(() => { if (typeof this.onclose === 'function') this.onclose(); }, 0);
      },
      querySelectorAll(sel) {
        const out = [];
        const walk = n => {
          for (const c of n.children || []) {
            if (sel.startsWith('.') ? c.className.split(/\s+/).includes(sel.slice(1)) : c.tagName === sel.toUpperCase()) {
              out.push(c);
            }
            walk(c);
          }
        };
        walk(this);
        return out;
      },
      querySelector(sel) { return this.querySelectorAll(sel)[0] || null; },
    };
    return node;
  }

  const doc = {
    body: makeNode('body'),
    createElement: makeNode,
    querySelectorAll(sel) { return this.body.querySelectorAll(sel); },
    querySelector(sel) { return this.body.querySelector(sel); },
  };
  const win = { document: doc, open() {}, navigator: {} };
  const ctx = vm.createContext({ window: win, document: doc, navigator: win.navigator, setTimeout, clearTimeout });
  vm.runInContext(fs.readFileSync(path.join(root, 'public', 'air-git-push.js'), 'utf8'), ctx);

  const api = async url => {
    if (url.endsWith('/push-info')) {
      return {
        ok: true,
        pushState: { available: true, hasRemote: true, branch: 'main', remote: 'origin', remoteBranch: 'main', upstream: 'origin/main', ahead: 2 },
        remote: { name: 'origin', url: 'https://github.com/acme/demo.git', protocol: 'https', host: 'github.com', provider: 'github', providerLabel: 'GitHub', hasSavedCredential: false },
        creatableHosts: [],
        presets: [],
      };
    }
    return { ok: true };
  };
  const t = key => key;

  await win.MultiCCAirGitPush.openPushDialog({
    dirId: 'd1', dirName: 'Demo', status: { branch: 'main', upstream: 'origin/main', ahead: 2 },
    api, t, notice() {}, reload: async () => {},
  });

  const pushDialog = doc.querySelector('.git-push-dialog');
  assert.ok(pushDialog, 'push dialog should be open');
  const changeBtn = pushDialog.querySelectorAll('button').find(b => b.textContent === 'airGitChangeRemote');
  assert.ok(changeBtn, 'Change Remote button should exist in push dialog');

  changeBtn.onclick();
  await new Promise(resolve => setTimeout(resolve, 10));

  const remoteDialog = doc.querySelector('.git-push-dialog');
  assert.ok(remoteDialog, 'remote dialog must open immediately after clicking Change Remote');
  assert.notStrictEqual(remoteDialog, pushDialog, 'remote dialog must replace push dialog');
  const h2 = remoteDialog.querySelector('h2');
  assert.strictEqual(h2.textContent, 'airGitRemoteTitle');
  const urlInput = remoteDialog.querySelector('input');
  assert.strictEqual(urlInput.value, 'https://github.com/acme/demo.git');
});

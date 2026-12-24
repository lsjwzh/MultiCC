'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const { t } = require('./helpers/i18n-translator');

// Run the real project form with a stalled target, never a live screen or disk.
function harness() {
  class Element {
    constructor(tag) { this.tag = tag; this.children = []; this.value = ''; this.events = {}; }
    append(...nodes) { for (const n of nodes) { this.children.push(n); n.parent = this; } }
    replaceChildren(...nodes) { this.children = []; this.append(...nodes); }
    replaceWith(node) { this.parent.children.splice(this.parent.children.indexOf(this), 1, node); node.parent = this.parent; }
    after(node) { this.parent.append(node); }
    prepend(node) { this.children.unshift(node); node.parent = this; }
    closest(tag) { return this.tag === tag ? this : this.parent?.closest(tag); }
    get form() { return this.closest('form'); }
    setAttribute(k, v) { this[k] = v; }
    addEventListener(type, fn) { (this.events[type] ||= []).push(fn); }
    emit(type) { for (const fn of this.events[type] || []) fn(); }
    showModal() { this.open = true; }
    close() { this.open = false; this.emit('close'); this.onclose(); }
    remove() { this.parent.children = this.parent.children.filter(n => n !== this); }
    all() { return [this, ...this.children.flatMap(n => n.all())]; }
  }
  const body = new Element('body'), timers = new Map(), requests = [], actions = [];
  const window = {
    MultiCCMachineScope: { name: 'MacPro' },
    MultiCCRemoteInput: {},
    MultiCCRemoteScreen: { openMode: mode => actions.push(mode), close: () => actions.push('close') },
  };
  vm.runInNewContext(fs.readFileSync('public/air-task-settings.js', 'utf8'), {
    t, window, document: { body, createElement: tag => new Element(tag) }, AbortController,
    setTimeout(fn, ms) { timers.set(fn, ms); return fn; },
    clearTimeout(fn) { timers.delete(fn); },
    fetch(url, options) {
      // Even an aborted request can race a new one while decoding the body.
      return new Promise(resolve => requests.push({ url, ...options,
        reply: (data, status = 200) => resolve({ ok: status === 200, status, text: async () => JSON.stringify(data) }) }));
    },
  });
  window.MultiCCAirSettings.directory(() => actions.push('saved'));
  const get = key => body.all().find(n => n.className === key || n.textContent === t(key) || n.tag === key);
  const [name, path] = body.all().filter(n => n.tag === 'input');
  name.value = 'rushop';
  path.value = '/Users/pan/Downloads';
  return { get, path, actions, requests,
    tick: ms => { for (const [fn, delay] of timers) if (delay <= ms) { timers.delete(fn); fn(); } },
    browse: () => get('airTaskSettingsBrowseFolders').onclick(),
    submit() { const form = get('form'); form.emit('submit'); return form.onsubmit({ preventDefault() {} }); },
  };
}
const settle = () => new Promise(resolve => setImmediate(resolve));

test('slow folder offers explicit help on the chosen machine, retry ignores stale replies', async () => {
  const h = harness();
  h.browse();
  h.tick(2999);
  assert.ok(!h.get('air-folder-help'));
  h.tick(3000);
  const help = h.get('air-folder-help');
  assert.match(help.children[0].textContent, /MacPro.*\/Users\/pan\/Downloads/);
  assert.deepEqual(h.actions, []);
  h.get('airTaskSettingsFolderControl').onclick();
  assert.deepEqual(h.actions, ['control']);
  const done = h.get('airTaskSettingsRetry').onclick();
  assert.equal(h.requests[0].signal.aborted, true);
  assert.equal(h.requests[0].url, h.requests[1].url);
  h.requests[1].reply({ base: h.path.value, entries: [] });
  await done;
  h.requests[0].reply({ base: '/stale', entries: [] });
  await settle();
  h.tick(90000);
  assert.equal(h.get('air-folder-location').textContent, h.path.value);
  assert.ok(!h.get('air-folder-help'));
});

test('permission refusal shows help immediately, ordinary errors only offer retry', async () => {
  const h = harness();
  h.browse();
  h.requests[0].reply({ message: 'Operation not permitted (os error 1)' }, 400);
  await settle();
  assert.ok(h.get('airTaskSettingsFolderControl'));
  const done = h.get('airTaskSettingsRetry').onclick();
  h.requests[1].reply({ message: 'disconnected' }, 502);
  await done;
  assert.ok(!h.get('air-folder-help'));
  assert.ok(h.get('airTaskSettingsRetry'));
});

test('typing cancels the old lookup and a late result cannot overwrite a new path', async () => {
  const h = harness();
  h.browse();
  h.path.value += '/rushop';
  h.path.emit('input');
  assert.ok(h.requests[0].signal.aborted);
  h.tick(3000);
  h.requests[0].reply({ base: '/old' });
  await settle();
  assert.ok(!h.get('air-folder-help'));
  assert.ok(h.get('air-folder-picker').hidden);
  assert.ok(h.path.value.endsWith('/rushop'));
});

test('slow save offers control without resubmitting and releases before changing views', async () => {
  const h = harness();
  const saved = h.submit();
  h.tick(3000);
  assert.ok(!h.get('airTaskSettingsRetry'));
  h.get('airTaskSettingsFolderControl').onclick();
  assert.equal(h.requests.length, 1);
  assert.equal(h.requests[0].method, 'POST');
  h.requests[0].reply({ id: 'project' });
  await saved;
  assert.deepEqual(h.actions.slice(0, 3), ['control', 'close', 'saved']);
  assert.ok(!h.get('dialog'));
});

test('portable git install keeps status visible if automatic retry fails again', async () => {
  const h = harness();
  const first = h.submit();
  h.requests[0].reply({ message: 'missing git', fix: 'install-developer-tools' }, 400);
  await first;
  const button = h.get('airTaskSettingsInstallPortableGit');
  assert.ok(button);
  const installing = button.onclick();
  assert.equal(h.requests[1].url, '/api/system/developer-tools/install-git');
  h.requests[1].reply({ ok: true, status: 'already-installed', state: 'done' });
  await settle();
  assert.equal(h.requests[2].url, '/api/directories');
  h.requests[2].reply({ message: 'still missing git', fix: 'install-developer-tools' }, 400);
  await installing;
  assert.equal(h.get('air-fix-status').textContent, t('airTaskSettingsInstallPortableGitDone'));
});

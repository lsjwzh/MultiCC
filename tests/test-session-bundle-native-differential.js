'use strict';

// Batch-27 oracle is frozen independently of the live binding and gateway.
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const crypto = require('node:crypto');
const legacy = require('./helpers/frozen-batch35-chat/load.cjs')()("tests/helpers/frozen-session-bundle-batch27.js");
const binding = require('../src/native/binding');
const current = binding.sessionBundleRoutes;
const passphrase = 'batch27-bundle';
const clone = v => structuredClone(v);

function encrypt(payload) {
  const salt = Buffer.alloc(16, 1), iv = Buffer.alloc(12, 2);
  const key = crypto.pbkdf2Sync(passphrase, salt, 200000, 32, 'sha256');
  const cipher = crypto.createCipheriv('aes-256-gcm', key, iv);
  const ct = Buffer.concat([cipher.update(JSON.stringify(payload)), cipher.final()]);
  return Object.fromEntries(Object.entries({ salt, iv, ct, tag: cipher.getAuthTag() })
    .map(([k, v]) => [k, v.toString('base64')]));
}
function decrypt(enc) {
  const key = crypto.pbkdf2Sync(passphrase, Buffer.from(enc.salt, 'base64'), 200000, 32, 'sha256');
  const decipher = crypto.createDecipheriv('aes-256-gcm', key, Buffer.from(enc.iv, 'base64'));
  decipher.setAuthTag(Buffer.from(enc.tag, 'base64'));
  return JSON.parse(Buffer.concat([decipher.update(Buffer.from(enc.ct, 'base64')), decipher.final()]));
}
const carried = {
  v: 2, exportedAt: '2026-01-02T03:04:05.000Z',
  sessionMeta: { id: 'source', cli: 'claude', label: 'source', model: 'm', effort: 'high', claudeWorkflow: false, preferSubtasks: true },
  messages: [
    { id: 'collision', role: 'assistant', content: 'prefix', taskId: 't', taskName: 'old', taskShortCode: 'OLD', taskStart: true, taskSource: 'aux', taskText: 'task', auxRunId: 'a' },
    { id: 'm2', role: 'assistant', content: 'prefix and rest', _interim: true, taskId: 't' },
  ],
  memoryFiles: { 'note.md': 'ordinary memory', '.handoff-provider.json': 'secret', '../safe.md': 'flattened' },
  memoryScopes: { machine: { files: { 'shared.md': 'carried' } } },
  skills: [], assets: { files: [], skipped: [], totalBytes: 0 }, gitBundleB64: null,
  providerState: { env: { OPENAI_API_KEY: 'must not travel' } },
};
function fixture(api, root, options = {}) {
  fs.rmSync(root, { recursive: true, force: true }); fs.mkdirSync(root, { recursive: true });
  if (options.occupiedName) fs.mkdirSync(path.join(root, 'target', options.occupiedName), { recursive: true });
  const trace = [], mounted = [], routes = new Map();
  const source = { id: 'source', dirId: 'd', cli: 'claude', label: 'source' };
  const target = { id: 'target', dirId: 'd', cli: 'codex', label: 'target' };
  const dirs = new Map([['d', { id: 'd', name: 'project' }]]);
  const note = (name, ...args) => trace.push([name, ...clone(args)]);
  const memory = {
    sessionDir: s => path.join(root, s.id), sharedDir: () => path.join(root, 'shared'),
    machineDir: () => path.join(root, 'machine'), cliDir: cli => path.join(root, cli), taskDir: () => null,
  };
  const deps = {
    persistedSessions: new Map([['source', source], ['target', target]]), directories: dirs,
    asyncHandler: fn => fn, appendEvent: (...args) => note('event', ...args),
    createSessionRecord(input) {
      note('create', input);
      const result = { ok: true, session: { id: 'created', dirId: 'd', cli: input.cli } };
      return options.asyncCreate ? Promise.resolve(result) : result;
    },
    loadChatHistory: () => clone(carried.messages), getFolderMemory: () => memory,
    mergeHistory: (...args) => { note('merge', ...args); return options.rejectHistory ? Promise.reject(new Error('disk refused')) : Promise.resolve(); },
    replaceHistory: (...args) => { note('replace', ...args); return options.rejectHistory ? Promise.reject(new Error('disk refused')) : Promise.resolve(); },
    agentsSkillsDir: path.join(root, 'skills'), listInstalledSkills: () => [],
  };
  if (api === current) {
    const runtimeHistory = { replaceHistory: deps.replaceHistory, mergeHistory: deps.mergeHistory };
    const { replaceHistory, mergeHistory } = binding.getNative().hostChatHistoryPorts({ runtime: () => runtimeHistory });
    Object.assign(deps, { folderMemory: memory, replaceHistory, mergeHistory });
    delete deps.getFolderMemory;
  }
  const runtime = api.createSessionBundleRoutes(deps);
  const app = Object.fromEntries(['get', 'post'].map(method => [method, (url, ...handlers) => {
    mounted.push(method.toUpperCase() + ' ' + url); routes.set(method.toUpperCase() + ' ' + url, handlers.at(-1));
  }]));
  runtime.mountRoutes(app);
  return { trace, mounted, runtime, app, async request(method, url, body, query = {}) {
    const response = { status: 200, headers: {}, body: undefined };
    const res = {
      status(n) { response.status = n; return this; },
      json(v) { response.body = clone(v); return this; },
      set(k, v) { response.headers[k] = v; return this; },
      send(v) { response.body = Buffer.from(v); return this; },
    };
    const pending = routes.get(method + ' ' + url)({ params: { id: 'source' }, query, body }, res);
    assert.equal(typeof pending?.then, 'function', 'route remains asynchronous');
    await pending; return response;
  } };
}
function disk(root) {
  const files = {};
  function visit(dir) { for (const e of fs.readdirSync(dir, { withFileTypes: true })) {
    const file = path.join(dir, e.name);
    if (e.isDirectory()) visit(file); else files[path.relative(root, file)] = fs.readFileSync(file, 'utf8');
  } }
  visit(root); return files;
}
for (const [name, extra, options, status] of [
  ['create with synchronous record port', { dirId: 'd' }, {}, 200],
  ['create with Promise record port', { dirId: 'd', targetProviderId: 'local-provider' }, { asyncCreate: true }, 200],
  ['merge strips source ids and attribution', { targetSessionId: 'target' }, {}, 200],
  ['environment only does not create a session', { envOnly: true }, {}, 200],
  ['failed queued history retains prior memory and no import event', { targetSessionId: 'target' }, { rejectHistory: true }, 500],
  ['array content fails after the preceding memory file', { targetSessionId: 'target' }, { invalidContent: [65, 66] }, 500],
  ['JSON Buffer object is rejected as file content', { targetSessionId: 'target' }, { invalidContent: { type: 'Buffer', data: [65] } }, 500],
  ['occupied memory path preserves the open error', { targetSessionId: 'target' }, { occupiedName: 'note.md' }, 500],
  ['missing target', { targetSessionId: 'absent' }, {}, 404],
]) test('bundle frozen differential: ' + name, async () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'mcc-bundle-diff-'));
  try {
    const views = [];
    for (const api of [legacy, current]) {
      const f = fixture(api, root, options);
      const payload = 'invalidContent' in options ? {
        ...carried,
        memoryFiles: { 'before.md': 'first', 'invalid.md': options.invalidContent, 'after.md': 'last' },
      } : carried;
      const response = await f.request('POST', '/api/sessions/import', { ...encrypt(payload), passphrase, ...extra });
      assert.equal(response.status, status);
      if (status === 200 && !extra.envOnly) {
        const history = f.trace.find(row => ['merge', 'replace'].includes(row[0]));
        assert.equal(history[2][0]._handoffArchive, true);
        assert.equal('taskId' in history[2][0], false);
        if (extra.targetSessionId) assert.equal('id' in history[2][0], false);
      }
      const files = disk(root);
      if ('invalidContent' in options) {
        assert.equal(files['target/before.md'], 'first');
        assert.equal(Object.hasOwn(files, 'target/invalid.md'), false);
        assert.equal(Object.hasOwn(files, 'target/after.md'), false);
        assert.equal(f.trace.some(row => row[0] === 'merge'), false);
      }
      assert.equal(Object.keys(files).some(p => p.endsWith('.handoff-provider.json')), false);
      if (status === 500) assert.equal(f.trace.some(row => row[0] === 'event'), false);
      views.push({ response, trace: f.trace, mounted: f.mounted, files });
    }
    assert.deepEqual(views[1], views[0]);
  } finally { fs.rmSync(root, { recursive: true, force: true }); }
});

test('bundle JSON and ZIP export decrypt to the same frozen payload; binary mount is separate', async () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'mcc-bundle-export-diff-'));
  const RealDate = Date;
  // Freeze only the source clock, never ciphertext or archive correctness.
  global.Date = class extends RealDate { constructor(...args) { super(...(args.length ? args : ['2026-01-02T03:04:05.000Z'])); } static now() { return 1767323045000; } };
  try {
    const views = [];
    for (const api of [legacy, current]) {
      const f = fixture(api, root);
      const json = await f.request('GET', '/api/sessions/:id/bundle', undefined, { passphrase, git: '0' });
      assert.equal(json.status, 200);
      const payload = decrypt(json.body);
      assert.equal('providerState' in payload, false);
      const zip = await f.request('GET', '/api/sessions/:id/bundle.zip', undefined, { passphrase, git: '0' });
      assert.equal(zip.status, 200);
      const entries = binding.getNative().handoffZipRead(zip.body);
      const summary = JSON.parse(entries.find(e => e.name === 'meta.json').data);
      const zipped = decrypt(JSON.parse(entries.find(e => e.name === 'manifest.json').data));
      assert.equal(zipped.v, 3);
      assert.equal('sessionId' in summary, false);
      const imported = await f.request('POST', '/api/sessions/import-zip', zip.body, { passphrase, targetSessionId: 'target' });
      assert.equal(imported.status, 200);
      const bad = await f.request('POST', '/api/sessions/import-zip', zip.body, { passphrase: 'incorrect', targetSessionId: 'target' });
      assert.equal(bad.status, 400);
      f.mounted.length = 0; f.runtime.mountBinaryRoutes(f.app);
      assert.deepEqual(f.mounted, ['GET /api/sessions/:id/bundle.zip', 'POST /api/sessions/import-zip']);
      views.push({
        payload: JSON.stringify(payload), meta: json.body.meta, summary,
        zipped: JSON.stringify(zipped), imported, bad, trace: f.trace,
        files: disk(root), disposition: zip.headers['Content-Disposition'],
      });
    }
    assert.deepEqual(views[1], views[0]);
  } finally { global.Date = RealDate; fs.rmSync(root, { recursive: true, force: true }); }
});

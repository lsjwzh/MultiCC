'use strict';

// Isolated HTTP integration for encrypted session handoff. The test creates
// only Git commits; it never starts an AI CLI or touches the real data root.

const assert = require('assert');
const crypto = require('crypto');
const { execFile, spawn } = require('child_process');
const fs = require('fs');
const os = require('os');
const path = require('path');
const { promisify } = require('util');
const { assertTestDir } = require('../src/native/binding').appPaths;
const createLegacySession = require('./helpers/legacy-task-session');

const execFileAsync = promisify(execFile);
const ROOT = path.join(__dirname, '..');

// The session-management cluster's public routes (bundle export/import, memory,
// lifecycle, profile, create) are claimed by the Rust front door
// (native/gateway/src/app/session_routes.rs), so an isolated host has to start
// the real gateway with server.js as its child instead of bare node. The two
// binary zip transports (bundle.zip / import-zip) still run in Node and are
// relayed by the front door.
function gatewayBinary() {
  const addon = process.env.MULTICC_RUST_ADDON
    || path.join(process.env.MULTICC_RUST_PREBUILT_DIR || path.join(ROOT, 'native', 'prebuilt'),
      `${process.platform}-${process.arch}`, 'multicc_core.node');
  return path.join(path.dirname(addon),
    process.platform === 'win32' ? 'multicc-gateway.exe' : 'multicc-gateway');
}
const PORT = 41000 + Math.floor(Math.random() * 1000);
const BASE = `http://127.0.0.1:${PORT}`;
const TOKEN = 'session-bundle-api-test';
const PASSPHRASE = 'bundle-test-passphrase';
// Two distinct fake credentials: one sits on the source machine's disk (must
// not be carried), one only ever exists inside a hand-built legacy bundle (must
// not be re-planted by the import).
const RESIDUE_SECRET = 'sk-legacy-source-provider-token';
const LEGACY_SECRET = 'sk-legacy-bundle-payload-token';
const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'mcc-session-bundle-'));
const dataRoot = assertTestDir(path.join(tmpRoot, 'data'));
const project = path.join(tmpRoot, 'project');
const binDir = path.join(tmpRoot, 'bin');
fs.mkdirSync(dataRoot, { recursive: true });
fs.mkdirSync(project, { recursive: true });
fs.mkdirSync(binDir, { recursive: true });
// The handoff fixture never prompts a CLI, but session creation probes the
// executables; keep stubs on PATH so nothing outside the tmp root is touched.
for (const cli of ['claude', 'codex', 'opencode', 'zcode', 'qoderclicn']) {
  fs.writeFileSync(path.join(binDir, cli), '#!/bin/sh\nexit 0\n', { mode: 0o755 });
}

let server = null;
let stderr = '';

async function git(cwd, args) {
  const result = await execFileAsync('git', args, { cwd, encoding: 'utf8' });
  return String(result.stdout || '').trim();
}

async function api(method, route, body) {
  const response = await fetch(BASE + route, {
    method,
    headers: { 'Content-Type': 'application/json', Authorization: `Bearer ${TOKEN}` },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const text = await response.text();
  let data;
  try { data = JSON.parse(text); } catch (_) { data = text; }
  return { status: response.status, data };
}

// The bundle cipher, reimplemented here so the test can read the payload the
// server produced and hand-build legacy payloads for the compatibility cases.
function bundleKey(passphrase, saltB64) {
  return crypto.pbkdf2Sync(passphrase, Buffer.from(saltB64, 'base64'), 200000, 32, 'sha256');
}

function decryptBundle(enc, passphrase) {
  const decipher = crypto.createDecipheriv('aes-256-gcm', bundleKey(passphrase, enc.salt),
    Buffer.from(enc.iv, 'base64'));
  decipher.setAuthTag(Buffer.from(enc.tag, 'base64'));
  const plain = Buffer.concat([decipher.update(Buffer.from(enc.ct, 'base64')), decipher.final()]);
  return JSON.parse(plain.toString('utf8'));
}

function encryptBundle(payload, passphrase, ivBytes = 12) {
  const salt = crypto.randomBytes(16);
  const iv = crypto.randomBytes(ivBytes);
  const cipher = crypto.createCipheriv('aes-256-gcm', bundleKey(passphrase, salt.toString('base64')), iv);
  const ct = Buffer.concat([cipher.update(Buffer.from(JSON.stringify(payload), 'utf8')), cipher.final()]);
  return { salt: salt.toString('base64'), iv: iv.toString('base64'),
           ct: ct.toString('base64'), tag: cipher.getAuthTag().toString('base64') };
}

// Any file under `root` whose text contains `needle` — the blunt end-to-end
// check that a secret never reached the imported session's disk footprint.
function treeContaining(root, needle) {
  const hits = [];
  const walk = dir => {
    let entries = [];
    try { entries = fs.readdirSync(dir, { withFileTypes: true }); } catch (_) { return; }
    for (const entry of entries) {
      const abs = path.join(dir, entry.name);
      if (entry.isDirectory()) { walk(abs); continue; }
      let text = '';
      try { text = fs.readFileSync(abs, 'utf8'); } catch (_) { continue; }
      if (text.includes(needle)) hits.push(abs);
    }
  };
  walk(root);
  return hits;
}

// Booting a real server in this fixture is slow on a loaded machine (local ASR
// warm-up alone is ~5s), and the fixture restarts it several times, so both the
// readiness window and the shutdown grace are deliberately generous.
async function waitForServer() {
  for (let attempt = 0; attempt < 600; attempt += 1) {
    try {
      if ((await api('GET', '/api/directories')).status === 200) return;
    } catch (_) {}
    await new Promise(resolve => setTimeout(resolve, 100));
  }
  throw new Error('isolated server did not start');
}

async function startServer() {
  server = spawn(gatewayBinary(), ['serve', '--cwd', ROOT, '--node', process.execPath, 'server.js'], {
    cwd: ROOT,
    env: { ...process.env, PORT: String(PORT), ACCESS_TOKEN: TOKEN, MULTICC_DATA_DIR: dataRoot,
           MULTICC_MEMORY_ROOT: path.join(dataRoot, 'memories'),
           PATH: `${binDir}${path.delimiter}${process.env.PATH || ''}` },
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  server.stdout.on('data', chunk => { stderr += chunk.toString(); });
  server.stderr.on('data', chunk => { stderr += chunk.toString(); });
  await waitForServer();
}

async function stopServer() {
  if (!server || server.exitCode !== null) return;
  const exited = new Promise(resolve => server.once('exit', resolve));
  server.kill('SIGTERM');
  await Promise.race([exited, new Promise(resolve => setTimeout(resolve, 20000))]);
  // A surviving process would keep the port and silently starve the next boot.
  if (server.exitCode === null) {
    server.kill('SIGKILL');
    await Promise.race([exited, new Promise(resolve => setTimeout(resolve, 5000))]);
  }
  server = null;
}

(async () => {
  await startServer();

  let response = await api('POST', '/api/directories', { name: 'Bundle API', path: project });
  assert.equal(response.status, 200, JSON.stringify(response.data));
  const dirId = response.data.id;

  // Production chat creation mints a board task whose workspace only
  // materializes on the first delivery, and this fixture needs a real Git
  // worktree before any turn runs. Seed the ordinary conversation the way an
  // upgraded install holds one: written while the server is stopped, so boot
  // builds its worktree and adopts it into a board task.
  const sourceId = 'bundle-source';
  await createLegacySession({ dataDir: dataRoot, dirId, id: sourceId, cli: 'claude', stop: stopServer, start: startServer });
  response = await api('PATCH', `/api/sessions/${sourceId}`, {
    effort: 'medium', claudeWorkflow: true, preferSubtasks: true,
  });
  assert.equal(response.status, 200, JSON.stringify(response.data));
  const sourceWorktree = path.join(project, '.multicc-worktrees', sourceId);
  // Shared-scope memory + project instructions ride along in bundle v2: the
  // memory waterfall scope map and the context dependency manifest.
  const memoryRoot = path.join(dataRoot, 'memories');
  await fs.promises.mkdir(path.join(memoryRoot, dirId, '_shared'), { recursive: true });
  await fs.promises.writeFile(path.join(memoryRoot, dirId, '_shared', 'handoff-shared.md'), 'shared knowledge\n');
  await fs.promises.writeFile(path.join(sourceWorktree, 'CLAUDE.md'), '# project rules\n');
  await fs.promises.writeFile(path.join(sourceWorktree, 'session-feature.txt'), 'session feature\n');
  // A conversation-referenced upload (temp-dir multicc_* file) must travel
  // with the bundle and come back on a rewritten path. Seed it while the
  // server is stopped so the history cache cannot overwrite the fixture.
  const uploadPath = path.join(os.tmpdir(), `multicc_${process.pid}_handofftest.png`);
  await fs.promises.writeFile(uploadPath, Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x01]));
  await stopServer();
  await fs.promises.mkdir(path.join(dataRoot, 'chat_history'), { recursive: true });
  // The source transcript carries the full machine-local attribution family (a
  // real one does: taskName/taskShortCode/auxRunId ride next to taskId), plus an
  // assistant prefix pair the source kept only because both entries were
  // task-referenced. Import must drop every stamp without losing the pair.
  const firstReply = '第一段回复：这是一段足够长的前缀内容，用于命中重试去重的前缀包含判定。';
  const secondReply = `${firstReply}第二段补充说明。`;
  const sourceStamps = { taskId: 'tsk-source-machine-only', taskName: '源机器任务',
                         taskShortCode: 'Z9X8', taskStart: true, taskSource: 'aux',
                         taskText: '源机器的任务文本', auxRunId: 'aux-run-source' };
  const sourceHistory = [
    { id: 'm-asset-1', role: 'user', ts: Date.now(), ...sourceStamps, content: `看这张截图 ${uploadPath}` },
    { id: 'm-reply-1', role: 'assistant', ts: Date.now(), ...sourceStamps, content: firstReply },
    { id: 'm-reply-2', role: 'assistant', ts: Date.now(), ...sourceStamps, content: secondReply },
  ];
  await fs.promises.writeFile(path.join(dataRoot, 'chat_history', `${sourceId}.json`),
    `${sourceHistory.map(message => JSON.stringify(message)).join('\n')}\n`);
  // The source session's own memory folder: one ordinary note (must travel) and
  // a `.handoff-provider.json` left there by an older release (must NOT travel —
  // it holds the sender's credential values and no code ever reads it back).
  const sourceMemDir = path.join(memoryRoot, dirId, 'sessions', sourceId);
  await fs.promises.mkdir(sourceMemDir, { recursive: true });
  await fs.promises.writeFile(path.join(sourceMemDir, 'source-notes.md'), 'source memory content\n');
  await fs.promises.writeFile(path.join(sourceMemDir, '.handoff-provider.json'), JSON.stringify({
    sourceProviderId: null, sourceProviderName: 'Legacy Zhipu GLM',
    env: { ANTHROPIC_AUTH_TOKEN: RESIDUE_SECRET, ANTHROPIC_BASE_URL: 'https://legacy.invalid' },
    codexFiles: { 'auth.json': '{"OPENAI_API_KEY":"' + RESIDUE_SECRET + '"}' },
  }, null, 2));
  await startServer();
  await git(sourceWorktree, ['add', '-A']);
  await git(sourceWorktree, ['-c', 'user.email=test@multicc.local', '-c', 'user.name=MultiCC Test',
    'commit', '-m', 'session feature']);

  // Advance main after the source fork. Safe import must preserve this newer
  // target base while replaying the source-only commit.
  await fs.promises.writeFile(path.join(project, 'new-main.txt'), 'new main\n');
  await git(project, ['add', '-A']);
  await git(project, ['-c', 'user.email=test@multicc.local', '-c', 'user.name=MultiCC Test',
    'commit', '-m', 'new main']);

  response = await api('GET', `/api/sessions/${sourceId}/bundle?passphrase=${encodeURIComponent(PASSPHRASE)}`);
  assert.equal(response.status, 200, JSON.stringify(response.data));
  assert.equal(response.data.ok, true);
  assert.equal(response.data.meta.v, 2);
  assert.equal(response.data.meta.hasGitBundle, true);
  assert.deepEqual(response.data.meta.layers, { env: true, context: true, code: true });
  assert.ok(response.data.meta.scopes.shared >= 1, JSON.stringify(response.data.meta.scopes));

  const { salt, iv, ct, tag } = response.data;
  const exportMeta = response.data.meta;
  response = await api('POST', '/api/sessions/import', {
    salt, iv, ct, tag, passphrase: PASSPHRASE, dirId, label: 'Imported safely',
  });
  assert.equal(response.status, 200, JSON.stringify(response.data));
  assert.equal(response.data.restored.gitRestored, true, JSON.stringify(response.data.restored));
  const importedId = response.data.sessionId;
  const imported = (await api('GET', `/api/sessions/${importedId}`)).data;
  assert.deepEqual([imported.effort, imported.claudeWorkflow, imported.preferSubtasks], ['medium', true, true]);
  const importedWorktree = path.join(project, '.multicc-worktrees', importedId);
  assert.equal(await fs.promises.readFile(path.join(importedWorktree, 'session-feature.txt'), 'utf8'), 'session feature\n');
  assert.equal(await fs.promises.readFile(path.join(importedWorktree, 'new-main.txt'), 'utf8'), 'new main\n');
  assert.equal(await git(importedWorktree, ['status', '--porcelain']), '');

  // v2 environment payload. The import targets the SAME project directory, so
  // the shared scope restore is the collision path: the file already exists
  // and the local copy wins (idempotent re-import never overwrites team
  // memory). The handoff manifest still lands in the imported session's
  // private memory folder.
  assert.equal(await fs.promises.readFile(
    path.join(memoryRoot, dirId, '_shared', 'handoff-shared.md'), 'utf8'), 'shared knowledge\n');
  assert.ok(response.data.restored.memoryScopes.shared.skipped.some(
    s => s.name === 'handoff-shared.md' && s.reason === 'already exists locally'),
    JSON.stringify(response.data.restored.memoryScopes));
  const handoffDoc = await fs.promises.readFile(
    path.join(memoryRoot, dirId, 'sessions', importedId, 'HANDOFF.md'), 'utf8');
  assert.match(handoffDoc, /HANDOFF/);
  assert.match(handoffDoc, /Source repository/);
  // The upload rode along: meta counted it, the imported history points at
  // the restored copy (multicc_handoff_*), the bytes match, and the manifest
  // documents the from→to mapping.
  assert.ok(exportMeta.assets.files >= 1, JSON.stringify(exportMeta.assets));
  assert.ok(response.data.restored.assets.restored >= 1, JSON.stringify(response.data.restored));
  const importedHistory = await fs.promises.readFile(
    path.join(dataRoot, 'chat_history', `${importedId}.json`), 'utf8');
  // Source-machine task attribution must not ride along: on the target it names
  // nonexistent tasks (or, on a same-instance re-import, pins live ones).
  for (const field of ['taskId', 'taskName', 'taskShortCode', 'taskStart', 'taskSource', 'taskText', 'auxRunId']) {
    assert.ok(!importedHistory.includes(`"${field}"`), `imported messages must not carry source ${field} stamps`);
  }
  // ...and the strip must not cost a message: the source archive keeps three
  // entries, including the prefix pair that only survived locally because both
  // carried a taskId.
  const importedMessages = importedHistory.trim().split('\n').map(line => JSON.parse(line));
  assert.equal(importedMessages.length, 3, 'import must keep the whole source archive');
  assert.ok(importedMessages.some(m => m.content === firstReply), 'the prefix reply survives import');
  assert.ok(importedMessages.some(m => m.content === secondReply), 'the superset reply survives import');
  assert.ok(!importedHistory.includes(uploadPath), 'old temp path must be rewritten');
  const rewritten = importedHistory.match(/(\/[^"'\n]*multicc_handoff_[^"'\n]*\.png)/);
  assert.ok(rewritten, 'imported history references the restored asset');
  assert.deepEqual(fs.readFileSync(rewritten[1]), Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x01]));
  assert.match(handoffDoc, /multicc_handoff_/);
  assert.match(handoffDoc, new RegExp(uploadPath.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')));
  fs.rmSync(rewritten[1], { force: true });

  // ── Provider state must not travel, in either direction ──
  // Export: the payload carries no providerState and no provider env key names,
  // and the legacy dotfile in the source memory folder is not carried as a
  // memory file (ordinary memory still is).
  const exportedPayload = decryptBundle({ salt, iv, ct, tag }, PASSPHRASE);
  assert.ok(!('providerState' in exportedPayload), 'payload must not carry providerState');
  assert.ok(!('envKeys' in (exportedPayload.contextDeps || {})), 'contextDeps must not carry provider env key names');
  assert.equal(exportedPayload.memoryFiles['source-notes.md'], 'source memory content\n',
    'ordinary source memory still travels');
  assert.ok(!Object.keys(exportedPayload.memoryFiles).some(name => name.startsWith('.')),
    'dotfiles in a memory folder must not ride along: ' + Object.keys(exportedPayload.memoryFiles).join(','));
  assert.ok(!JSON.stringify(exportedPayload).includes(RESIDUE_SECRET),
    'the credential value sitting in the source memory folder must not reach the payload at all');
  // Import: nothing provider-shaped lands in the imported session's memory, and
  // the source credential never exists anywhere under the memory root on this machine.
  const importedMemDir = path.join(memoryRoot, dirId, 'sessions', importedId);
  assert.ok(fs.existsSync(path.join(importedMemDir, 'source-notes.md')), 'imported memory keeps ordinary files');
  assert.ok(!fs.existsSync(path.join(importedMemDir, '.handoff-provider.json')),
    'import must not write .handoff-provider.json');
  assert.deepEqual(treeContaining(memoryRoot, RESIDUE_SECRET), [
    path.join(sourceMemDir, '.handoff-provider.json'),
  ], 'the source credential exists only in the fixture that planted it');
  assert.ok(!handoffDoc.includes('.handoff-provider.json'), 'HANDOFF.md must not point at a provider file');
  assert.match(handoffDoc, /Providers do not travel with the bundle/, 'HANDOFF.md must state that provider state does not travel');

  // Legacy bundle (exported by a release that still carried provider state, and
  // whose memory folder held the plaintext file): it must still import, must be
  // accepted, and must leave none of it behind.
  const legacyPayload = {
    ...exportedPayload,
    providerState: { providerId: 'legacy-provider', providerName: 'Legacy Zhipu GLM',
                     env: { ANTHROPIC_AUTH_TOKEN: LEGACY_SECRET }, codexFiles: { 'auth.json': '{}' } },
    contextDeps: { ...exportedPayload.contextDeps, envKeys: ['ANTHROPIC_AUTH_TOKEN'] },
    memoryFiles: { ...exportedPayload.memoryFiles,
                   '.handoff-provider.json': JSON.stringify({ env: { ANTHROPIC_AUTH_TOKEN: LEGACY_SECRET } }) },
    gitBundleB64: null,
    gitBundleNote: 'no git payload in legacy fixture',
  };
  response = await api('POST', '/api/sessions/import',
    { ...encryptBundle(legacyPayload, PASSPHRASE), passphrase: PASSPHRASE, dirId, label: 'Legacy bundle' });
  assert.equal(response.status, 200, JSON.stringify(response.data));
  const legacyId = response.data.sessionId;
  const legacyMemDir = path.join(memoryRoot, dirId, 'sessions', legacyId);
  assert.equal(await fs.promises.readFile(path.join(legacyMemDir, 'source-notes.md'), 'utf8'),
    'source memory content\n');
  assert.ok(!fs.existsSync(path.join(legacyMemDir, '.handoff-provider.json')),
    'a legacy bundle must not re-plant the provider file');
  assert.deepEqual(treeContaining(memoryRoot, LEGACY_SECRET), [],
    'a legacy bundle must not re-plant the source provider credential');

  // The archive marker must survive a boot: every start re-runs normalize over
  // the on-disk transcript, and an unprotected pair would collapse on that read
  // even though the import itself got it right.
  await stopServer();
  await startServer();
  const afterRestart = (await api('GET', `/api/sessions/${importedId}/history`)).data;
  assert.equal((afterRestart.messages || []).length, 3, 'the source archive survives a restart read');

  // ── v3 zip transport: export real zip bytes → import-zip end-to-end ──
  const { handoffZipRead: readZip } = require('../src/native/binding').getNative();
  const zipResponse = await fetch(
    `${BASE}/api/sessions/${sourceId}/bundle.zip?passphrase=${encodeURIComponent(PASSPHRASE)}`,
    { headers: { Authorization: `Bearer ${TOKEN}` } });
  assert.equal(zipResponse.status, 200);
  assert.match(zipResponse.headers.get('content-type') || '', /zip/);
  // The download filename rides in the clear — browser download history, proxy
  // logs, a mail attachment — so it must not name the source session; the
  // container's plaintext-summary promise covers the header too.
  const disposition = zipResponse.headers.get('content-disposition') || '';
  assert.ok(!disposition.includes(sourceId),
    `zip download name must not leak the source session id: ${disposition}`);
  assert.match(disposition, /filename="multicc-handoff-\d{8}-\d{6}\.zip"/, disposition);
  const zipBuf = Buffer.from(await zipResponse.arrayBuffer());
  assert.equal(zipBuf.readUInt32LE(0), 0x04034b50, 'response body is a zip archive');
  // Standard-tool interop is covered by unit tests; here verify structure via
  // our own reader: manifest present, assets ride as real files with the
  // original bytes, and the chat text stays encrypted (never in the clear).
  const zipEntries = readZip(zipBuf);
  const zipNames = zipEntries.map(e => e.name);
  assert.ok(zipNames.includes('manifest.json'));
  const plaintextJoin = zipEntries.map(e => e.data.toString('latin1')).join('');
  assert.ok(!plaintextJoin.includes('看这张截图'), 'chat history must stay encrypted inside manifest.json');
  const metaEntry = JSON.parse(zipEntries.find(e => e.name === 'meta.json').data.toString('utf8'));
  assert.equal(metaEntry.format, 'multicc-session-handoff');
  assert.equal(metaEntry.v, 3);
  assert.ok(metaEntry.counts.messages >= 1);
  assert.deepEqual(metaEntry.layers, { env: true, context: true, code: true });
  // The v3 manifest is the same payload: no provider state, no env key names.
  const zipManifest = decryptBundle(
    JSON.parse(zipEntries.find(e => e.name === 'manifest.json').data.toString('utf8')), PASSPHRASE);
  assert.ok(!('providerState' in zipManifest), 'zip manifest must not carry providerState');
  assert.ok(!('envKeys' in (zipManifest.contextDeps || {})), 'zip manifest must not carry provider env key names');
  const assetEntries = zipEntries.filter(e => e.name.startsWith('assets/'));
  assert.ok(assetEntries.length >= 1, JSON.stringify(zipNames));
  assert.deepEqual(assetEntries[0].data, Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x01]));
  assert.ok(zipEntries.some(e => e.name === 'git.bundle'));

  let zipImport = null;
  let zipResp = await fetch(
    `${BASE}/api/sessions/import-zip?passphrase=${encodeURIComponent(PASSPHRASE)}&dirId=${dirId}&label=Zip%20Imported`,
    { method: 'POST', headers: { 'Content-Type': 'application/zip', Authorization: `Bearer ${TOKEN}` },
      body: zipBuf });
  zipImport = await zipResp.json();
  assert.equal(zipResp.status, 200, JSON.stringify(zipImport));
  assert.equal(zipImport.ok, true);
  assert.equal(zipImport.restored.gitRestored, true, JSON.stringify(zipImport.restored));
  assert.ok(zipImport.restored.assets.restored >= 1, JSON.stringify(zipImport.restored));
  const zipId = zipImport.sessionId;
  assert.ok(!fs.existsSync(path.join(memoryRoot, dirId, 'sessions', zipId, '.handoff-provider.json')),
    'zip import must not write .handoff-provider.json either');
  // The replayed commit landed in the zip-imported worktree too.
  assert.equal(await fs.promises.readFile(
    path.join(project, '.multicc-worktrees', zipId, 'session-feature.txt'), 'utf8'), 'session feature\n');
  const zipHistory = await fs.promises.readFile(
    path.join(dataRoot, 'chat_history', `${zipId}.json`), 'utf8');
  for (const field of ['taskId', 'taskName', 'taskShortCode', 'auxRunId']) {
    assert.ok(!zipHistory.includes(`"${field}"`), `zip-imported messages must not carry source ${field} stamps`);
  }
  assert.equal(zipHistory.trim().split('\n').length, 3, 'zip import keeps the whole source archive');
  assert.ok(!zipHistory.includes(uploadPath), 'old temp path must be rewritten (zip import)');
  const zipRewritten = zipHistory.match(/(\/[^"'\n]*multicc_handoff_[^"'\n]*\.png)/);
  assert.ok(zipRewritten, 'zip-imported history references the restored asset');
  assert.deepEqual(fs.readFileSync(zipRewritten[1]), Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x01]));
  fs.rmSync(zipRewritten[1], { force: true });
  // Wrong passphrase must fail closed before any session is created.
  zipResp = await fetch(`${BASE}/api/sessions/import-zip?passphrase=wrong-pass&dirId=${dirId}`,
    { method: 'POST', headers: { 'Content-Type': 'application/zip', Authorization: `Bearer ${TOKEN}` },
      body: zipBuf });
  assert.equal(zipResp.status, 400);
  assert.match(await zipResp.text(), /passphrase|corrupt/);


  // ── context layer into an EXISTING session (targetSessionId) ────────────
  // A handoff does not have to mean adopting a new room: the receiver may want
  // the transcript inside the session they are already working in.
  const beforeMerge = (await api('GET',
    `/api/sessions/${importedId}/history?limit=100`)).data.messages || [];
  response = await api('POST', '/api/sessions/import', {
    salt, iv, ct, tag, passphrase: PASSPHRASE, targetSessionId: importedId,
  });
  assert.equal(response.status, 200, JSON.stringify(response.data));
  assert.equal(response.data.mode, 'merge');
  assert.equal(response.data.sessionId, importedId, 'a merge import reports the receiving session');
  assert.equal(response.data.restored.messages, 3);
  const afterMerge = (await api('GET',
    `/api/sessions/${importedId}/history?limit=100`)).data.messages || [];
  assert.equal(afterMerge.length, beforeMerge.length + 3,
    'the imported transcript is appended to the local one, not swapped in for it');
  const mergedIds = afterMerge.map(m => m.id);
  assert.equal(new Set(mergedIds).size, mergedIds.length,
    'merged messages must get fresh local ids — source ids can collide with the target’s');
  // The same commits were already replayed into this worktree by the first
  // import, so the code layer must decline rather than duplicate them — and
  // must leave the worktree clean while doing so.
  assert.equal(response.data.restored.gitRestored, false, JSON.stringify(response.data.restored));
  assert.equal(await git(importedWorktree, ['status', '--porcelain']), '');

  // ── env layer alone (envOnly): no session, no directory ─────────────────
  // The point of a handoff is replicating an execution environment, and that
  // must not require adopting a conversation or picking a project. Machine- and
  // CLI-global memory has to land where every session on this machine reads it,
  // not inside one imported room's private folder.
  const machineDir = path.join(memoryRoot, '_machine');
  // The seeded room is a codex session (tests/helpers/legacy-task-session.js),
  // so its per-CLI scope is _cli/codex.
  const cliMemDir = path.join(memoryRoot, '_cli', 'codex');
  await fs.promises.mkdir(machineDir, { recursive: true });
  await fs.promises.mkdir(cliMemDir, { recursive: true });
  await fs.promises.writeFile(path.join(machineDir, 'handoff-machine.md'), 'machine-global knowledge\n');
  await fs.promises.writeFile(path.join(cliMemDir, 'handoff-cli.md'), 'codex-specific knowledge\n');
  const envExport = await api('GET', `/api/sessions/${sourceId}/bundle`
    + `?passphrase=${encodeURIComponent(PASSPHRASE)}&scopes=machine,cli,shared&context=0&git=0`);
  assert.equal(envExport.status, 200, JSON.stringify(envExport.data));
  assert.deepEqual(envExport.data.meta.layers, { env: true, context: false, code: false });
  assert.equal(envExport.data.meta.messages, 0, 'an environment-only export carries no conversation');
  assert.ok(envExport.data.meta.scopes.machine >= 1, JSON.stringify(envExport.data.meta.scopes));
  assert.ok(!('session' in envExport.data.meta.scopes),
    'session-private memory is context, so ?context=0 must not collect it');
  const envPayload = decryptBundle(envExport.data, PASSPHRASE);

  // OpenSSL also accepted hand-built bundles with a 16-byte IV. A valid
  // ciphertext reaches version validation; a changed tag fails before restore.
  const historicalPassphrase = '导入-🔑-handoff';
  const historical = encryptBundle({ v: 0, sessionMeta: {} }, historicalPassphrase, 16);
  const importHistorical = enc => api('POST', '/api/sessions/import', {
    ...enc, passphrase: historicalPassphrase, envOnly: true,
  });
  const versionError = await importHistorical(historical);
  assert.equal(versionError.status, 400);
  assert.equal(versionError.data.error, 'unsupported bundle version');
  const changedTag = Buffer.from(historical.tag, 'base64');
  changedTag[0] ^= 1;
  const authError = await importHistorical({ ...historical, tag: changedTag.toString('base64') });
  assert.equal(authError.status, 400);
  assert.match(authError.data.error, /^decrypt failed \(wrong passphrase or corrupt bundle\):/);
  assert.deepEqual(envPayload.messages, []);
  assert.deepEqual(envPayload.assets.files, [], 'referenced uploads belong to the context layer');
  assert.deepEqual(envPayload.memoryFiles, {});
  assert.equal(envPayload.gitBundleB64, null);
  assert.ok(envPayload.memoryScopes.machine.files['handoff-machine.md']);
  assert.ok(envPayload.memoryScopes.cli.files['handoff-cli.md']);

  // Import it the way a different machine would: the global folders are empty
  // here, and neither a dirId nor a session is offered.
  await fs.promises.rm(machineDir, { recursive: true, force: true });
  await fs.promises.rm(cliMemDir, { recursive: true, force: true });
  const envEnc = envExport.data;
  response = await api('POST', '/api/sessions/import', {
    salt: envEnc.salt, iv: envEnc.iv, ct: envEnc.ct, tag: envEnc.tag,
    passphrase: PASSPHRASE, envOnly: true,
  });
  assert.equal(response.status, 200, JSON.stringify(response.data));
  assert.equal(response.data.mode, 'env');
  assert.equal(response.data.sessionId, null, 'an environment-only import creates no session');
  assert.ok(!('session' in response.data), 'and reports no session record');
  assert.equal(response.data.restored.messages, 0);
  assert.deepEqual(response.data.restored.memoryScopes.machine.written, ['handoff-machine.md']);
  assert.deepEqual(response.data.restored.memoryScopes.cli.written, ['handoff-cli.md']);
  // No target project was named, so the project-scoped memory says so instead
  // of silently vanishing.
  assert.ok(response.data.restored.memoryScopes.shared.skipped
    .some(s => s.name === '*' && /not resolvable/.test(s.reason)),
    JSON.stringify(response.data.restored.memoryScopes.shared));
  const machineNote = await fs.promises.readFile(path.join(machineDir, 'handoff-machine.md'), 'utf8');
  assert.match(machineNote, /<!-- multicc handoff: imported into the machine memory scope/);
  assert.match(machineNote, /machine-global knowledge/);
  assert.ok(fs.existsSync(path.join(cliMemDir, 'handoff-cli.md')));
  assert.match(response.data.restored.gitNote, /environment-only/);
  // Re-importing the same environment is a no-op: local files always win.
  response = await api('POST', '/api/sessions/import', {
    salt: envEnc.salt, iv: envEnc.iv, ct: envEnc.ct, tag: envEnc.tag,
    passphrase: PASSPHRASE, envOnly: true,
  });
  assert.equal(response.status, 200, JSON.stringify(response.data));
  assert.deepEqual(response.data.restored.memoryScopes.machine.written, []);
  assert.ok(response.data.restored.memoryScopes.machine.skipped
    .some(s => s.name === 'handoff-machine.md' && s.reason === 'already exists locally'),
    JSON.stringify(response.data.restored.memoryScopes.machine));

  // ── code layer: replayed only onto the repository it came from ──────────
  // A bundle carries one project's commits. Dropping them into an unrelated
  // checkout is never what the receiver meant, so a differing origin skips the
  // replay outright; the same repo spelled over another transport still lands.
  await git(project, ['remote', 'add', 'origin', 'git@github.com:acme/target-repo.git']);
  const gatePayload = { ...exportedPayload,
    contextDeps: { ...exportedPayload.contextDeps,
                   repoRemote: 'https://github.com/acme/source-repo.git' } };
  const gateEnc = encryptBundle(gatePayload, PASSPHRASE);
  response = await api('POST', '/api/sessions/import',
    { ...gateEnc, passphrase: PASSPHRASE, dirId, label: 'Cross repo' });
  assert.equal(response.status, 200, JSON.stringify(response.data));
  assert.equal(response.data.restored.gitRestored, false);
  assert.match(response.data.restored.gitNote, /different repository/);
  assert.match(response.data.restored.gitNote, /acme\/source-repo/);
  const crossId = response.data.sessionId;
  assert.ok(!fs.existsSync(path.join(project, '.multicc-worktrees', crossId, 'session-feature.txt')),
    'a different repository must not receive the source commits');

  await git(project, ['remote', 'set-url', 'origin', 'ssh://git@github.com/acme/source-repo.git']);
  response = await api('POST', '/api/sessions/import',
    { ...gateEnc, passphrase: PASSPHRASE, dirId, label: 'Same repo other transport' });
  assert.equal(response.status, 200, JSON.stringify(response.data));
  assert.equal(response.data.restored.gitRestored, true, JSON.stringify(response.data.restored));
  const sameRepoId = response.data.sessionId;
  assert.equal(await fs.promises.readFile(path.join(project, '.multicc-worktrees', sameRepoId,
    'session-feature.txt'), 'utf8'), 'session feature\n');

  // The seeded room was adopted into a board task at boot, and task teardown
  // refuses an unmerged workspace — so release the fixture's branch first, then
  // dispose every task this fixture produced (the room and the imports, which
  // attribution adopts once they have content), then the directory.
  await git(sourceWorktree, ['reset', '--hard', await git(project, ['rev-parse', 'HEAD'])]);
  const fixtureSessionIds = new Set([sourceId, importedId, legacyId, zipId, crossId, sameRepoId]);
  // The board listing route is retired; read the live index the server owns.
  // Adoption is asynchronous — the always-on Air producer mints a card for every
  // chat record that has content, so a room's card can land after a first sweep
  // (reading task_board.json on disk misses it entirely, and misses any card the
  // producer writes between that read and the directory delete). Sweep the live
  // board until a pass finds nothing left to dispose, then delete the directory.
  async function disposeFixtureTasks() {
    const snapshot = await api('GET', '/api/air');
    assert.equal(snapshot.status, 200, JSON.stringify(snapshot.data));
    const owned = (snapshot.data.tasks || []).filter(task => fixtureSessionIds.has(task.sessionId));
    for (const task of owned) {
      // force also releases each imported chat's own unmerged fixture branch.
      response = await api('DELETE', `/api/task-board/tasks/${task.id}`, { force: true });
      assert.equal(response.status, 200, JSON.stringify(response.data));
    }
    return owned;
  }
  const adopted = await disposeFixtureTasks();
  assert.ok(adopted.some(task => task.sessionId === sourceId), 'the seeded room was adopted into a board task');
  // A card can still land after the first sweep; keep sweeping until one finds
  // nothing left to dispose.
  for (let sweep = 0; sweep < 20; sweep += 1) {
    await new Promise(resolve => setTimeout(resolve, 250));
    if ((await disposeFixtureTasks()).length === 0) break;
  }
  response = await api('DELETE', `/api/directories/${dirId}?force=1`);
  // Attribution is asynchronous, so a card adopted from the fixture's chat can
  // still land after the last empty sweep — and history disposal then refuses
  // the delete naming the task that pins it. Dispose exactly what the refusal
  // names and retry, instead of failing on a timing window.
  for (let attempt = 0; attempt < 10 && response.status !== 200; attempt += 1) {
    const named = (response.data && Array.isArray(response.data.tasks)) ? response.data.tasks : [];
    assert.ok(named.length, JSON.stringify(response.data));
    for (const task of named) {
      const removed = await api('DELETE', `/api/task-board/tasks/${task.id}`, { force: true });
      assert.equal(removed.status, 200, JSON.stringify(removed.data));
    }
    await new Promise(resolve => setTimeout(resolve, 250));
    response = await api('DELETE', `/api/directories/${dirId}?force=1`);
  }
  assert.equal(response.status, 200, JSON.stringify(response.data));
  await stopServer();
  assertTestDir(tmpRoot);
  fs.rmSync(tmpRoot, { recursive: true, force: true });
  fs.rmSync(uploadPath, { force: true });
  console.log('session bundle HTTP integration: passed');
})().catch(async error => {
  console.error(error);
  if (stderr) console.error(stderr.slice(-4000));
  await stopServer();
  try { assertTestDir(tmpRoot); fs.rmSync(tmpRoot, { recursive: true, force: true }); } catch (_) {}
  process.exitCode = 1;
});

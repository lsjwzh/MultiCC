'use strict';
// Characterization e2e for the Directory domain (fs/list + directories CRUD +
// push/commit/uncommitted). Spawns an ISOLATED server instance from this repo
// checkout (own PORT and data directory) and exercises every route's happy
// path + edge cases.
// Run BEFORE and AFTER refactoring — green on both = behavior equivalent.
const { spawn, execSync } = require('child_process');
const fs = require('fs'); const os = require('os'); const path = require('path');
const net = require('net');
const { assertTestDir } = require('../src/native/binding').appPaths;

let port;
let base;
const ROOT = path.join(__dirname, '..');

// The session-admin cluster's public routes are claimed by the Rust front door
// (native/gateway/src/app/session_admin.rs), so an isolated host has to start
// the real gateway with server.js as its child instead of bare node.
function gatewayBinary() {
  const addon = process.env.MULTICC_RUST_ADDON
    || path.join(process.env.MULTICC_RUST_PREBUILT_DIR || path.join(ROOT, 'native', 'prebuilt'),
      `${process.platform}-${process.arch}`, 'multicc_core.node');
  return path.join(path.dirname(addon),
    process.platform === 'win32' ? 'multicc-gateway.exe' : 'multicc-gateway');
}


const T = Date.now(); const log = (...a) => console.log(`[${((Date.now() - T) / 1000).toFixed(1)}s]`, ...a);
let pass = 0, fail = 0;
const ok = (c, m) => { if (c) { pass++; log('✅', m); } else { fail++; log('❌', m); } };
const H = { 'Content-Type': 'application/json' };
const api = async (m, p, b) => {
  const r = await fetch(base + p, { method: m, headers: H, body: b ? JSON.stringify(b) : undefined });
  const t = await r.text(); let j; try { j = JSON.parse(t); } catch { j = t; }
  return { status: r.status, j };
};
const sleep = ms => new Promise(r => setTimeout(r, ms));
const freePort = () => new Promise((resolve, reject) => {
  const probe = net.createServer();
  probe.unref();
  probe.on('error', reject);
  probe.listen(0, '127.0.0.1', () => {
    const selected = probe.address().port;
    probe.close(() => resolve(selected));
  });
});

let srv;
const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'mcc-dir-'));
const dataRoot = assertTestDir(path.join(tmpRoot, 'data'));
const projA = path.join(tmpRoot, 'proj-a');          // pre-created plain dir
const projB = path.join(tmpRoot, 'proj-b');          // created via create:true
fs.mkdirSync(dataRoot, { recursive: true });
fs.mkdirSync(projA, { recursive: true });

(async () => {
  port = await freePort();
  base = `http://127.0.0.1:${port}`;
  srv = spawn(gatewayBinary(), ['serve', '--cwd', ROOT, '--node', process.execPath, 'server.js'], {
    cwd: ROOT,
    env: {
      ...process.env,
      PORT: String(port),
      MULTICC_DATA_DIR: dataRoot,
      // Use an explicit account without relying on the developer machine's
      // global Git config; the host no longer invents a multicc bot identity.
      GIT_CONFIG_GLOBAL: os.devNull,
      GIT_CONFIG_SYSTEM: os.devNull,
      GIT_CONFIG_COUNT: '3',
      GIT_CONFIG_KEY_0: 'user.useConfigOnly',
      GIT_CONFIG_VALUE_0: 'true',
      GIT_CONFIG_KEY_1: 'user.name',
      GIT_CONFIG_VALUE_1: 'Fixture Account',
      GIT_CONFIG_KEY_2: 'user.email',
      GIT_CONFIG_VALUE_2: 'fixture@example.invalid',
    },
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  let serverStderr = '';
  srv.stdout.on('data', () => {});
  srv.stderr.on('data', chunk => { serverStderr += chunk; });
  srv.on('exit', code => {
    if (code && serverStderr.trim()) console.error(serverStderr.trim());
  });
  let up = false;
  for (let i = 0; i < 40; i++) {
    const r = await api('GET', '/api/directories').catch(() => ({ status: 0 }));
    if (r.status === 200) { up = true; break; }
    await sleep(500);
  }
  if (!up) { console.error('server did not come up'); process.exit(1); }
  log('isolated server up on', port);

  // ── GET /api/fs/list ──
  let r = await api('GET', '/api/fs/list');
  ok(r.status === 200 && r.j.base === os.homedir() && r.j.selectable === false && Array.isArray(r.j.entries),
    'fs/list no path → home dir listing that cannot select HOME itself');
  r = await api('GET', `/api/fs/list?path=${encodeURIComponent(tmpRoot)}`);
  ok(r.status === 200 && r.j.base === tmpRoot && r.j.selectable === true && r.j.entries.some(e => e.name === 'proj-a'),
    'fs/list exact safe dir → selectable subdirs');
  r = await api('GET', `/api/fs/list?path=${encodeURIComponent(path.join(tmpRoot, 'proj-'))}`);
  ok(r.status === 200 && r.j.base === tmpRoot && r.j.entries.length === 1 && r.j.entries[0].name === 'proj-a', 'fs/list partial → prefix completion');
  r = await api('GET', `/api/fs/list?path=${encodeURIComponent('/nonexistent-xyz/abc')}`);
  ok(r.status === 200 && r.j.selectable === false && r.j.entries.length === 0,
    'fs/list missing parent → empty unselectable result');
  r = await api('GET', `/api/fs/list?path=${encodeURIComponent('~')}`);
  ok(r.status === 200 && r.j.base === os.homedir(), 'fs/list tilde expansion');

  // ── POST /api/directories ──
  r = await api('POST', '/api/directories', { name: 'x' });
  ok(
    r.status === 400 &&
      r.j.code === 'invalid' &&
      r.j.error === 'name and path required',
    'POST missing path → 400 with stable error code',
  );
  r = await api('POST', '/api/directories', { name: 'home', path: os.homedir() });
  ok(r.status === 400 && r.j.error === '不允许选择 $HOME 或更高层目录', 'POST home dir → 400');
  r = await api('POST', '/api/directories', { name: 'nope', path: path.join(tmpRoot, 'missing') });
  ok(r.status === 400 && /path does not exist/.test(r.j.error), 'POST missing path without create → 400');
  r = await api('POST', '/api/directories', { name: 'A', path: projA });
  ok(
    r.status === 200 && r.j.id &&
      (r.j.path === fs.realpathSync(projA) || r.j.path === projA),
    'POST register existing dir → 200',
  );
  const dirA = r.j;
  r = await api('POST', '/api/directories', { name: 'A2', path: projA });
  ok(r.status === 400 && /该路径已被目录/.test(r.j.error), 'POST duplicate path → 400');
  r = await api('POST', '/api/directories', { name: 'B', path: projB, create: true });
  ok(r.status === 200 && r.j.id, 'POST create:true → mkdir + register');
  const dirB = r.j;
  ok(fs.existsSync(path.join(projB, '.git')), 'registered dir auto git-initialised');

  // ── GET /api/directories ──
  r = await api('GET', '/api/directories');
  const listA = Array.isArray(r.j) ? r.j.find(d => d.id === dirA.id) : null;
  ok(r.status === 200 && !!listA, 'GET list contains registered dir');
  ok(listA && listA.counts && typeof listA.counts.claude_chat === 'number', 'list entry has session counts');
  // Task-first: a directory owns tasks, not roles — registering one must not
  // seed a Commander (or any other role execution) into the fleet.
  ok(listA && Object.values(listA.counts).every(count => count === 0),
    'registering a directory seeds no session');
  ok(listA && listA.pushState && typeof listA.pushState === 'object', 'list entry has pushState');
  r = await api('GET', '/api/sessions');
  const seeded = Array.isArray(r.j) ? r.j.filter(session => session.dirId === dirA.id) : [];
  ok(seeded.length === 0, 'a fresh fleet has no Commander to hop through');

  // ── PATCH /api/directories/:id ──
  r = await api('PATCH', '/api/directories/no-such-id', { name: 'x' });
  ok(r.status === 404, 'PATCH unknown id → 404');
  r = await api('PATCH', `/api/directories/${dirA.id}`, { name: 'A-renamed' });
  ok(r.status === 200 && r.j.name === 'A-renamed', 'PATCH rename works');
  r = await api('PATCH', `/api/directories/${dirA.id}`, { path: path.join(tmpRoot, 'missing') });
  ok(r.status === 400 && /path does not exist/.test(r.j.error), 'PATCH to missing path → 400');
  r = await api('PATCH', `/api/directories/${dirA.id}`, { path: projB });
  ok(r.status === 400 && /该路径已被目录/.test(r.j.error), 'PATCH to duplicate path → 400');
  r = await api('PATCH', `/api/directories/${dirA.id}`, { rolePrompt: '角色X' });
  ok(r.status === 200 && r.j.rolePrompt === '角色X', 'PATCH set rolePrompt');
  r = await api('PATCH', `/api/directories/${dirA.id}`, { rolePrompt: '' });
  ok(r.status === 200 && r.j.rolePrompt === null, 'PATCH clear rolePrompt → null');

  // ── uncommitted / commit ──
  r = await api('GET', `/api/directories/${dirA.id}/uncommitted`);
  ok(r.status === 200 && Array.isArray(r.j.files) && r.j.files.length === 0, 'uncommitted on clean tree → []');
  fs.writeFileSync(path.join(projA, 'newfile.txt'), 'hello');
  r = await api('GET', `/api/directories/${dirA.id}/uncommitted`);
  ok(r.status === 200 && r.j.files.some(f => f.path === 'newfile.txt' && f.status === '??'), 'uncommitted lists new file with ?? status');
  r = await api('POST', `/api/directories/${dirA.id}/commit`, {});
  ok(r.status === 200 && r.j.ok === true && r.j.committed === true, 'commit dirty tree → committed:true');
  r = await api('POST', `/api/directories/${dirA.id}/commit`, {});
  ok(r.status === 200 && r.j.ok === true && r.j.committed === false, 'commit clean tree → committed:false');
  r = await api('GET', `/api/directories/no-such/uncommitted`);
  ok(r.status === 404, 'uncommitted unknown dir → 404');

  // ── push (no remote configured → error) ──
  r = await api('POST', `/api/directories/${dirA.id}/push`);
  ok(r.status === 400 && typeof r.j.error === 'string', 'push without remote → 400 with error');
  r = await api('POST', `/api/directories/no-such/push`);
  ok(r.status === 404, 'push unknown dir → 404');

  // ── DELETE ──
  // A hand-created session is a hidden task-bound chat room; it is what makes
  // the directory non-empty for the guards below.
  r = await api('POST', `/api/directories/${dirA.id}/sessions`, {
    cli: 'codex', kind: 'chat', label: '任务A',
  });
  ok(r.status === 200 && r.j.id && r.j.taskBoundTaskId, 'creating a session binds it to a task');
  ok(r.j.cliSessionId === null, 'a new bound session has no native identity yet');
  const boundSessionId = r.j.id;
  r = await api('GET', '/api/sessions');
  ok(!r.j.some(session => session.id === boundSessionId), 'a task-bound session stays out of the Fleet list');
  r = await api('DELETE', `/api/directories/no-such-id`);
  ok(r.status === 404, 'DELETE unknown id → 404');
  r = await api('DELETE', `/api/directories/${dirA.id}`);
  ok(r.status === 400 && /session\(s\); pass \?force=1/.test(r.j.error) && Array.isArray(r.j.sessions), 'DELETE with sessions, no force → 400 + session list');
  // The task reference outlives ?force=1 on purpose: a fleet is never deleted
  // from under a task that still points at its session/history.
  r = await api('DELETE', `/api/directories/${dirA.id}?force=1`);
  ok(r.status === 400 && r.j.code === 'TASK_HISTORY_REFERENCED' && r.j.blocked === true,
    'DELETE force does not bypass a task reference → 400 TASK_HISTORY_REFERENCED');
  r = await api('GET', '/api/directories');
  ok(r.status === 200 && !!r.j.find(d => d.id === dirA.id), 'refused delete leaves the fleet intact');
  r = await api('DELETE', `/api/directories/${dirA.id}`);
  ok(r.status === 400 && Array.isArray(r.j.sessions) && r.j.sessions.includes(boundSessionId),
    'refused delete leaves the bound session intact');
  r = await api('DELETE', `/api/directories/${dirB.id}?force=1`);
  ok(r.status === 200 && r.j.ok === true, 'cleanup dir B');

  log(`\n== directory domain: ${pass} passed, ${fail} failed ==`);
  shutdown(fail ? 1 : 0);
})().catch(e => { console.error(e); shutdown(1); });

function shutdown(code) {
  try { srv && srv.kill('SIGTERM'); } catch {}
  assertTestDir(tmpRoot);
  try { fs.rmSync(tmpRoot, { recursive: true, force: true }); } catch {}
  setTimeout(() => process.exit(code), 300);
}

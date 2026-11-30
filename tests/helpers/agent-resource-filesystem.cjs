'use strict';

// Run in a fresh Node child so that the native and JS views of the home
// directory are initialized with the same test directory.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

function write(file, text) {
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, text);
  return file;
}

async function exercise(home) {
  const binding = require('../../src/native/binding');
  const state = binding.stateContainer;
  const resources = binding.skills;
  const frozen = require('./frozen-skills-batch27.cjs');
  const project = path.join(home, 'workspace');
  const root = path.join(home, '.claude');
  const runtime = binding.agentResources.createAgentResourcesRuntime({
    fs, presetsFile: path.join(home, 'presets.json'),
    providers: { listProviders: () => [] },
    providerRouter: { getProviderSummary: () => null },
    listInstalledSkills: resources.listInstalledSkillsAsync,
    listClaudeHistory: resources.listClaudeHistoryAsync,
    removeClaudeHistorySession: resources.removeClaudeHistorySession,
  });
  const handle = binding.hostReadRoutes.createAgentResourcesHost(runtime);
  state.directories = new Map([['dir', { path: project }]]);
  state.persistedSessions = new Map([['linked', { worktreePath: project, cliSessionId: 'aa-11' }]]);

  function skill(base, name) {
    return write(path.join(base, 'SKILL.md'), '---\nname: "' + name + '"\ndescription: 説明\n---\n');
  }
  const alpha = skill(path.join(root, 'skills', 'user-one'), 'Alpha');
  fs.utimesSync(alpha, 123.45675, 123.45675);
  const beta = skill(path.join(home, '.codex', 'skills', '.system', 'system-one'), 'Beta');
  const gamma = skill(path.join(project, '.agents', 'skills', 'project-one'), 'Gamma');
  skill(path.join(root, 'skills', '.converted', 'copy'), 'Hidden');
  skill(path.join(root, 'skills', 'one', 'two', 'three', 'deep'), 'Too deep');
  const skillReply = await handle({ op: 'skills' });
  assert.equal(skillReply.ok, true);
  const found = skillReply.skills.filter(row => row.path.startsWith(home + path.sep));
  assert.deepEqual(found.map(({ provider, source, layer, name, description, path: file, updatedAt }) =>
    [provider, source, layer, name, description, file, updatedAt]), [
    ['claude', 'global', 'user', 'Alpha', '説明', alpha, fs.statSync(alpha).mtime.toISOString()],
    ['codex', 'global', 'cli', 'Beta', '説明', beta, fs.statSync(beta).mtime.toISOString()],
    ['codex', 'project', 'project', 'Gamma', '説明', gamma, fs.statSync(gamma).mtime.toISOString()],
  ]);

  assert.deepEqual(resources.listInstalledSkills(), frozen.listInstalledSkills());
  assert.deepEqual(await resources.listInstalledSkillsAsync(), frozen.listInstalledSkills());
  const repo = path.join(home, 'other-package');
  const manifest = skill(path.join(repo, 'skills', 'user-one'), 'Alpha');
  const newOwner = () => binding.getNative().skillsApi({
    repo, homedir: () => home, cwd: () => project, claudeHome: root, state,
  });
  const other = newOwner();
  const layer = rows => rows.find(row => row.path === alpha).layer;
  assert.equal(layer(await other.listInstalledSkillsAsync()), 'bundled');
  fs.unlinkSync(manifest);
  assert.equal(layer(other.listInstalledSkills()), 'bundled');
  assert.equal(layer(newOwner().listInstalledSkills()), 'user');
  // Root symlinks are traversed, entry symlinks are not; first canonical path wins.
  const shared = path.join(home, '.agents', 'skills');
  fs.mkdirSync(path.dirname(shared), { recursive: true });
  fs.symlinkSync(path.join(root, 'skills'), shared, 'dir');
  fs.symlinkSync(alpha, path.join(root, 'skills', 'SKILL.md'));
  skill(path.join(root, 'plugins', 'cache', 'vendor', 'pkg', '1', 'skills', 'plugin'), '插件');
  write(path.join(root, 'skills', 'plain', 'SKILL.md'), 'No frontmatter');
  write(path.join(root, 'skills', 'quoted', 'SKILL.md'), "---\nname: 'éclair'\ndescription: 'a description'\n---\n");
  write(path.join(root, 'skills', 'large', 'SKILL.md'), 'x'.repeat(65536) + '\n---\nname: Not visible\n---\n');
  skill(path.join(root, 'skills', 'node_modules', 'hidden'), 'Hidden module');
  skill(path.join(root, 'skills', '.git', 'hidden'), 'Hidden git');
  assert.deepEqual(resources.listInstalledSkills(), frozen.listInstalledSkills());
  assert.deepEqual(await resources.listInstalledSkillsAsync(), frozen.listInstalledSkills());
  await exerciseBundle(binding, resources, home, alpha);

  const logs = path.join(root, 'projects', 'sample');
  const events = [
    '{bad json',
    JSON.stringify({ type: 'user', cwd: project, message: { content: 'First prompt' } }),
    JSON.stringify({ type: 'last-prompt', lastPrompt: 'Most recent' }),
    JSON.stringify({ type: 'ai-title', aiTitle: 'Session title' }),
  ].join('\n');
  const keep = write(path.join(logs, 'aa-11.jsonl'), events);
  const remove = write(path.join(logs, 'bb-22.jsonl'), '{}\n');
  fs.utimesSync(remove, 120, 120);
  write(path.join(logs, 'ignore-me.jsonl'), events);
  for (const dir of [logs, path.join(root, 'tasks'), path.join(root, 'session-env')]) {
    for (const id of ['aa-11', 'bb-22']) write(path.join(dir, id, 'marker'), 'marker');
  }
  const historyReply = await handle({ op: 'claude-sessions' });
  assert.equal(historyReply.ok, true);
  const history = historyReply.sessions;
  assert.deepEqual(history.map(row => row.id), ['aa-11', 'bb-22']);
  const stat = fs.statSync(keep);
  assert.deepEqual(history[0], {
    id: 'aa-11', project: 'sample', cwd: project, title: 'Session title', preview: 'Most recent',
    size: stat.size, createdAt: stat.birthtime.toISOString(), updatedAt: stat.mtime.toISOString(), linked: true,
  });
  assert.equal(history[1].title, '(untitled)');
  assert.equal(history[1].linked, false);
  assert.deepEqual(resources.listClaudeHistory(), frozen.listClaudeHistory());
  assert.deepEqual(await resources.listClaudeHistoryAsync(), frozen.listClaudeHistory());
  for (const [projectName, id] of [['sample', 'aa-11'], ['.', 'ff'], ['..', 'ff'], ['a/b', 'ff'], ['a\\b', 'ff'], ['', 'ff'], ['sample', 'nope'], ['sample', '']]) {
    assert.equal(resources.claudeHistoryFile(projectName, id), frozen.claudeHistoryFile(projectName, id));
  }
  // Preserve UTF-16 slicing, uppercase extension basename, head/tail bounds,
  // non-string title values, and state registry replacement at call time.
  write(path.join(logs, 'cc-33.jsonl'), JSON.stringify({ type: 'user', message: { content: 'x'.repeat(159) + '😀' + 'z'.repeat(79) + '😀' } }));
  write(path.join(logs, 'DD-44.JSONL'), JSON.stringify({ type: 'ai-title', aiTitle: { title: 'opaque' } }));
  write(path.join(logs, 'ee-55.jsonl'), events + '\n' + 'x'.repeat(400 * 1024) + '\n' + JSON.stringify({ type: 'last-prompt', lastPrompt: 'tail' }));
  assert.deepEqual(await resources.listClaudeHistoryAsync(), frozen.listClaudeHistory());
  const records = state.persistedSessions;
  state.persistedSessions = new Map([['new', { cli: 'codex', cliSessionId: 'aa-11' }]]);
  assert.deepEqual(resources.listClaudeHistory(), frozen.listClaudeHistory());
  state.persistedSessions = records;
  // Unlink failure must leave the file/directory and sidecars in place.
  const occupied = path.join(logs, 'ff-66.jsonl');
  fs.mkdirSync(occupied);
  const extra = write(path.join(root, 'tasks', 'ff-66', 'keep'), 'keep');
  const failure = api => {
    try { api.removeClaudeHistorySession('sample', 'ff-66'); assert.fail('unlink directory must fail'); }
    catch (e) { return { message: e.message, code: e.code, errno: e.errno, syscall: e.syscall, path: e.path }; }
  };
  assert.deepEqual(failure(resources), failure(frozen));
  assert.equal(fs.readFileSync(extra, 'utf8'), 'keep');
  assert.deepEqual(resources.removeClaudeHistorySession('sample', 'aa-11'), frozen.removeClaudeHistorySession('sample', 'aa-11'));
  assert.deepEqual(await handle({ op: 'claude-session-delete', project: 'sample', id: 'aa-11' }),
    { ok: false, error: 'Session is linked to MultiCC and is protected' });
  assert.equal(fs.readFileSync(keep, 'utf8'), events);
  assert.deepEqual(await handle({ op: 'claude-session-delete', project: 'sample', id: 'bb-22' }),
    { ok: true, freed: Buffer.byteLength('{}\n') });
  assert.deepEqual(await handle({ op: 'claude-session-delete', project: 'sample', id: 'bb-22' }),
    { ok: false, error: 'Claude session not found' });
  assert.equal(fs.existsSync(remove), false);
  for (const dir of [logs, path.join(root, 'tasks'), path.join(root, 'session-env')]) {
    assert.equal(fs.existsSync(path.join(dir, 'aa-11', 'marker')), true);
    assert.equal(fs.existsSync(path.join(dir, 'bb-22')), false);
  }
}

// A real bundle route must receive an array after both asynchronous scans.
async function exerciseBundle(binding, resources, home, alpha) {
  const crypto = require('node:crypto');
  const routes = new Map();
  const runtime = binding.sessionBundleRoutes.createSessionBundleRoutes({
    persistedSessions: new Map([['source', { id: 'source', dirId: 'dir', cli: 'claude' }]]),
    directories: new Map([['dir', { id: 'dir' }]]),
    asyncHandler: fn => fn, appendEvent() {}, createSessionRecord() {},
    loadChatHistory: () => [{ role: 'user', content: 'Use Alpha' }],
    replaceHistory() {}, mergeHistory() {},
    getFolderMemory: () => ({ sessionDir: () => path.join(home, 'memory') }),
    listInstalledSkills: resources.listInstalledSkillsAsync,
  });
  runtime.mountJsonRoutes({
    get: (url, fn) => routes.set(url, fn), post() {},
  });
  for (const query of [{ skillsMode: 'explicit', skills: 'Alpha' }, { skillsMode: 'auto' }]) {
    let body;
    await routes.get('/api/sessions/:id/bundle')({ params: { id: 'source' }, query: {
      passphrase: 'fixture-passphrase', git: '0', scopes: 'session', ...query,
    } }, { status(n) { assert.equal(n, 200); return this; }, json(v) { body = v; return this; } });
    assert.equal(body.ok, true);
    const key = crypto.pbkdf2Sync('fixture-passphrase', Buffer.from(body.salt, 'base64'), 200000, 32, 'sha256');
    const decipher = crypto.createDecipheriv('aes-256-gcm', key, Buffer.from(body.iv, 'base64'));
    decipher.setAuthTag(Buffer.from(body.tag, 'base64'));
    const payload = JSON.parse(Buffer.concat([decipher.update(Buffer.from(body.ct, 'base64')), decipher.final()]));
    assert.equal(payload.skills.length, 1);
    assert.equal(payload.skills[0].name, 'Alpha');
    assert.equal(payload.skills[0].files.find(f => f.rel === 'SKILL.md').content, fs.readFileSync(alpha, 'utf8'));
  }
}

async function main() {
  const home = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-resource-files-')));
  process.env.HOME = home;
  process.env.USERPROFILE = home;
  process.env.MULTICC_DATA_DIR = path.join(home, 'data');
  process.env.MULTICC_ENV_FILE = write(path.join(home, 'test.env'), '');
  try {
    assert.equal(os.homedir(), home);
    await exercise(home);
  } finally {
    fs.rmSync(home, { recursive: true, force: true });
  }
}

main().catch(error => { console.error(error); process.exitCode = 1; });

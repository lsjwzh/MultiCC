'use strict';

// Unit tests for the session execution-environment handoff helpers
// (src/session/handoff-env.js) — the collect/restore layer behind session
// bundle v2. Everything runs inside a temp dir with injected paths; the real
// skills root and memory store are never touched.

const test = require('node:test');
const assert = require('assert');
const fs = require('fs');
const os = require('os');
const path = require('path');

const { createHandoffEnvService } = require("../src/native/binding").handoffEnv;

function tempRoot() {
  return fs.mkdtempSync(path.join(os.tmpdir(), 'mcc-handoff-'));
}

function writeTree(dir, entries) {
  fs.mkdirSync(dir, { recursive: true });
  for (const [rel, content] of Object.entries(entries)) {
    const target = path.join(dir, rel);
    fs.mkdirSync(path.dirname(target), { recursive: true });
    fs.writeFileSync(target, content);
  }
}

test('collectMemoryScopes reads each scope dir, reports oversized files, skips dotfiles', async () => {
  const root = tempRoot();
  writeTree(path.join(root, 'own'), { 'CLAUDE.md': 'private notes', 'big.md': 'x'.repeat(2048),
    '.handoff-provider.json': '{"env":{"ANTHROPIC_AUTH_TOKEN":"sk-should-not-travel"}}',
    '.DS_Store': 'junk' });
  writeTree(path.join(root, 'shared'), { 'MEMORY.md': 'shared facts' });
  const folderMemory = {
    sessionDir: () => path.join(root, 'own'),
    sharedDir: () => path.join(root, 'shared'),
    taskDir: () => path.join(root, 'task'),
    cliDir: () => path.join(root, 'cli'),
    machineDir: () => path.join(root, 'machine'),
  };
  const service = createHandoffEnvService({ maxFileBytes: 1024 });
  const scopes = await service.collectMemoryScopes(folderMemory, { dirId: 'd1', id: 's1', cli: 'claude' }, ['session', 'shared']);
  assert.equal(scopes.session.files['CLAUDE.md'], 'private notes');
  assert.ok(scopes.session.skipped.some(s => s.name === 'big.md'));
  assert.equal(scopes.shared.files['MEMORY.md'], 'shared facts');
  // A dotfile in a memory folder is machine bookkeeping, not memory: an older
  // release wrote a plaintext provider file next to the memory files, and the
  // export must never pick it up (nor represent it as a dropped memory).
  assert.ok(!Object.keys(scopes.session.files).some(name => name.startsWith('.')),
    'dotfiles in a memory folder must not be collected');
  assert.ok(!scopes.session.skipped.some(s => s.name.startsWith('.')),
    'dotfiles are not candidates at all, so they must not appear as skipped memories');
  assert.ok(!JSON.stringify(scopes).includes('sk-should-not-travel'));
  fs.rmSync(root, { recursive: true, force: true });
});

test('scopeDirFor resolves the task scope from taskBoundTaskId or taskState', async () => {
  const root = tempRoot();
  const service = createHandoffEnvService({ agentsSkillsDir: path.join(root, 'skills') });
  const seen = [];
  const folderMemory = {
    sessionDir: () => path.join(root, 'own'),
    sharedDir: () => path.join(root, 'shared'),
    taskDir: (dirId, taskId) => { seen.push([dirId, taskId]); return path.join(root, 'tasks', taskId); },
    cliDir: () => path.join(root, 'cli'),
    machineDir: () => path.join(root, 'machine'),
  };
  service.scopeDirFor(folderMemory, { dirId: 'd1', cli: 'claude', taskBoundTaskId: 'tsk_bound' }, 'task');
  service.scopeDirFor(folderMemory, { dirId: 'd1', cli: 'claude', taskState: { taskId: 'tsk_state' } }, 'task');
  service.scopeDirFor(folderMemory, { dirId: 'd1', cli: 'claude' }, 'task');
  assert.deepEqual(seen, [['d1', 'tsk_bound'], ['d1', 'tsk_state']]);
  fs.rmSync(root, { recursive: true, force: true });
});

test('detectSkillReferences matches whole names in memories and messages, not substrings', async () => {
  const root = tempRoot();
  const { DOCS_REGISTRY_RULE } = require('../src/native/binding').builtinMemoryRules;
  const service = createHandoffEnvService({ agentsSkillsDir: path.join(root, 'skills'),
                                            builtinRuleText: DOCS_REGISTRY_RULE });
  const installed = [
    { name: 'skill-maker', path: '/x/skill-maker/SKILL.md' },
    { name: 'media-gif-search', path: '/x/media-gif-search/SKILL.md' },
    { name: 'ab', path: '/x/ab/SKILL.md' }, // too short — never matched
    { name: 'bad/name', path: '/x/bad/SKILL.md' }, // unsafe — ignored
  ];
  const corpus = '用了 skill-maker 技能处理；avoid skill-makers (plural) and xabx';
  assert.deepEqual(service.detectSkillReferences(corpus, installed), ['skill-maker']);
  const withMessages = service.detectionCorpus(
    { shared: { files: { 'MEMORY.md': 'media-gif-search很好用' } } },
    [{ role: 'user', content: '请用 skill-maker' }],
  );
  assert.deepEqual(service.detectSkillReferences(withMessages, installed), ['media-gif-search', 'skill-maker']);
  // The builtin shared rule mentions multicc-artifact but is stripped from the
  // corpus — it ships with every install and is not a session skill reference.
  assert.ok(DOCS_REGISTRY_RULE.includes('multicc-artifact'));
  const seeded = service.detectionCorpus(
    { shared: { files: { 'MEMORY.md': DOCS_REGISTRY_RULE } } }, []);
  assert.deepEqual(service.detectSkillReferences(seeded,
    [{ name: 'multicc-artifact', path: '/x/multicc-artifact/SKILL.md' }]), []);
  fs.rmSync(root, { recursive: true, force: true });
});

test('collectSkillFolder snapshots utf8 and binary files, skips noise, honours caps', async () => {
  const root = tempRoot();
  const skillDir = path.join(root, 'skills', 'demo-skill');
  writeTree(skillDir, {
    'SKILL.md': '---\nname: demo-skill\n---\nbody',
    'scripts/run.js': 'console.log(1)',
    'assets/logo.png': Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x00, 0x0d]),
    'node_modules/junk/x.js': 'junk',
    '.DS_Store': 'junk',
  });
  const full = createHandoffEnvService({ agentsSkillsDir: path.join(root, 'skills') });
  const collected = await full.collectSkillFolder(skillDir);
  const rels = collected.files.map(f => f.rel).sort();
  assert.deepEqual(rels, ['SKILL.md', 'assets/logo.png', 'scripts/run.js']);
  assert.equal(collected.files.find(f => f.rel === 'assets/logo.png').encoding, 'base64');
  assert.equal(collected.files.find(f => f.rel === 'scripts/run.js').encoding, 'utf8');
  assert.equal(collected.truncated, false);

  // Cap between the SKILL.md (28B) and SKILL.md+run.js (42B): the script is
  // dropped and the truncation flag reports it.
  const capped = createHandoffEnvService({ agentsSkillsDir: path.join(root, 'skills'), maxSkillBytes: 30 });
  const trimmed = await capped.collectSkillFolder(skillDir);
  assert.deepEqual(trimmed.files.map(f => f.rel), ['SKILL.md']);
  assert.equal(trimmed.truncated, true);
  fs.rmSync(root, { recursive: true, force: true });
});

test('restoreSkillFolders installs fresh, skips identical, renames on conflict, rejects unsafe input', async () => {
  const root = tempRoot();
  const skillsDir = path.join(root, 'skills');
  const service = createHandoffEnvService({ agentsSkillsDir: skillsDir });
  const filesA = [{ rel: 'SKILL.md', encoding: 'utf8', content: '---\nname: team-skill\n---\nv1' }];
  const filesB = [{ rel: 'SKILL.md', encoding: 'utf8', content: '---\nname: team-skill\n---\nv2' }];

  let results = await service.restoreSkillFolders([{ name: 'team-skill', files: filesA }], skillsDir);
  assert.equal(results[0].status, 'installed');
  assert.equal(fs.readFileSync(path.join(skillsDir, 'team-skill', 'SKILL.md'), 'utf8'), filesA[0].content);

  // Identical payload → no-op.
  results = await service.restoreSkillFolders([{ name: 'team-skill', files: [...filesA] }], skillsDir);
  assert.equal(results[0].status, 'identical');

  // Differing payload with the same name → renamed, never clobbers.
  results = await service.restoreSkillFolders([{ name: 'team-skill', files: filesB }], skillsDir);
  assert.equal(results[0].status, 'renamed');
  assert.match(results[0].dir, /team-skill-imported/);
  assert.equal(fs.readFileSync(path.join(skillsDir, 'team-skill', 'SKILL.md'), 'utf8'), filesA[0].content);

  // Rejected: unsafe name, missing SKILL.md, path traversal inside the folder.
  results = await service.restoreSkillFolders([
    { name: '../evil', files: filesA },
    { name: 'no-skill-md', files: [{ rel: 'docs.md', encoding: 'utf8', content: 'x' }] },
    { name: 'traversal', files: [{ rel: '../escape.md', encoding: 'utf8', content: 'x' }, { rel: 'SKILL.md', encoding: 'utf8', content: 'y' }] },
  ], skillsDir);
  assert.equal(results[0].status, 'rejected');
  assert.equal(results[1].status, 'rejected');
  assert.equal(results[2].status, 'rejected');
  assert.ok(!fs.existsSync(path.join(root, 'escape.md')));
  fs.rmSync(root, { recursive: true, force: true });
});

test('restoreMemoryScopes puts every scope back where it came from', async () => {
  const root = tempRoot();
  const service = createHandoffEnvService({ agentsSkillsDir: path.join(root, 'skills') });
  const sessionDir = path.join(root, 'own');
  const sharedDir = path.join(root, 'shared');
  const machineDir = path.join(root, 'machine');
  const cliDir = path.join(root, 'cli-claude');
  const folderMemory = { machineDir: () => machineDir, cliDir: () => cliDir,
                         sharedDir: () => sharedDir, sessionDir: () => sessionDir };
  writeTree(sessionDir, { 'CLAUDE.md': 'seed' });
  writeTree(sharedDir, { 'MEMORY.md': 'local wins' });
  const provenance = { sessionId: 's1', label: '源会话', cli: 'claude',
                       exportedAt: '2026-09-19T00:00:00Z' };
  const report = await service.restoreMemoryScopes({
    session: { files: { 'notes.md': 'private' } },
    shared: { files: { 'MEMORY.md': 'incoming', 'team-facts.md': 'facts',
      '.handoff-provider.json': '{"env":{"ANTHROPIC_AUTH_TOKEN":"sk-legacy-scope-token"}}' } },
    machine: { files: { 'global-rules.md': 'machine knowledge' } },
    cli: { files: { 'claude-tips.md': 'cli knowledge' } },
    task: { files: { 'MEMORY.md': 'task memory' } },
  }, { folderMemory, cli: 'claude', sessionDir, sharedDir, provenance });
  // The session scope is the v1 memoryFiles payload's job — not written here.
  assert.ok(report.session.note);
  assert.ok(!fs.existsSync(path.join(sessionDir, 'notes.md')));
  // Narrow scopes fold into the receiving session, prefixed so readMemoryFolder
  // still surfaces them next to its own notes.
  assert.equal(fs.readFileSync(path.join(sessionDir, 'task-MEMORY.md'), 'utf8'), 'task memory');
  // Global scopes go back to their own folders — this is the whole point of the
  // handoff: machine-wide knowledge must not be demoted into one session's
  // private folder where no other session can ever see it.
  assert.match(fs.readFileSync(path.join(machineDir, 'global-rules.md'), 'utf8'),
    /^<!-- multicc handoff: imported into the machine memory scope[\s\S]*-->\nmachine knowledge$/);
  assert.match(fs.readFileSync(path.join(cliDir, 'claude-tips.md'), 'utf8'),
    /^<!-- multicc handoff: imported into the cli memory scope[\s\S]*-->\ncli knowledge$/);
  assert.ok(!fs.existsSync(path.join(sessionDir, 'machine-global-rules.md')));
  assert.ok(!fs.existsSync(path.join(sessionDir, 'cli-claude-tips.md')));
  // Shared: the local file wins (idempotent re-import never clobbers team
  // memory), the incoming one is written.
  assert.equal(fs.readFileSync(path.join(sharedDir, 'MEMORY.md'), 'utf8'), 'local wins');
  assert.ok(report.shared.skipped.some(s => s.name === 'MEMORY.md'));
  assert.ok(report.shared.written.includes('team-facts.md'));
  // What lands in a globally-injected scope says where it came from: memory text
  // is trusted instructions, and a file from another machine must not be
  // indistinguishable from one this machine wrote.
  const facts = fs.readFileSync(path.join(sharedDir, 'team-facts.md'), 'utf8');
  assert.match(facts, /^<!-- multicc handoff: imported into the shared memory scope from source session "源会话" \(claude\), exported 2026-09-19T00:00:00Z\./);
  assert.ok(facts.endsWith('facts'));
  // A bundle exported by an older release can still carry the plaintext
  // provider file inside a memory scope. `shared` is the worst case: its
  // prefix is empty, so the dotfile would land bare in the project-level
  // shared folder. It must be refused by name — on disk and in the report.
  assert.ok(!fs.existsSync(path.join(sharedDir, '.handoff-provider.json')));
  assert.ok(report.shared.skipped.some(s => s.name === '.handoff-provider.json'
    && s.reason === 'unsafe file name'), JSON.stringify(report.shared));
  fs.rmSync(root, { recursive: true, force: true });
});

test('restoreMemoryScopes reports an unresolvable scope instead of dropping it silently', async () => {
  const root = tempRoot();
  const service = createHandoffEnvService({ agentsSkillsDir: path.join(root, 'skills') });
  // Environment-only import: no receiving session, no target project. The
  // machine scope still resolves; everything that needed a session or a
  // project says so in the report.
  const machineDir = path.join(root, 'machine');
  const report = await service.restoreMemoryScopes({
    machine: { files: { 'global-rules.md': 'machine knowledge' } },
    shared: { files: { 'team-facts.md': 'facts' } },
    task: { files: { 'MEMORY.md': 'task memory' } },
  }, { folderMemory: { machineDir: () => machineDir } });
  assert.deepEqual(report.machine.written, ['global-rules.md']);
  // No provenance → no header: the machine folder is this install's own.
  assert.equal(fs.readFileSync(path.join(machineDir, 'global-rules.md'), 'utf8'), 'machine knowledge');
  assert.ok(report.shared.skipped.some(s => s.name === '*'
    && /not resolvable/.test(s.reason)), JSON.stringify(report.shared));
  assert.ok(report.task.skipped.some(s => s.name === '*'
    && /no session/.test(s.reason)), JSON.stringify(report.task));
  fs.rmSync(root, { recursive: true, force: true });
});

test('sameRepository recognizes one repo across transports and refuses to guess', async () => {
  const root = tempRoot();
  const service = createHandoffEnvService({ agentsSkillsDir: path.join(root, 'skills') });
  const scp = 'git@github.com:acme/widgets.git';
  const ssh = 'ssh://git@github.com/acme/widgets.git';
  const https = 'https://github.com/acme/widgets.git';
  assert.equal(service.normalizeRepoRemote(scp), 'github.com/acme/widgets');
  assert.equal(service.normalizeRepoRemote(ssh), service.normalizeRepoRemote(scp));
  assert.equal(service.normalizeRepoRemote(https), service.normalizeRepoRemote(scp));
  assert.equal(service.sameRepository(scp, https), true);
  assert.equal(service.sameRepository(scp, 'git@gitlab.com:acme/widgets.git'), false);
  assert.equal(service.sameRepository(scp, 'git@github.com:acme/other.git'), false);
  // No origin on either side is "cannot tell", never "different" — the caller
  // still attempts the replay and lets git arbitrate.
  assert.equal(service.sameRepository(scp, null), null);
  assert.equal(service.sameRepository(null, null), null);
  assert.equal(service.normalizeRepoRemote('/srv/git/widgets.git'), null);
  assert.equal(service.normalizeRepoRemote('../relative/widgets'), null);
  assert.equal(service.normalizeRepoRemote(''), null);
  fs.rmSync(root, { recursive: true, force: true });
});

test('collectMessageAssets carries uploads and image refs, skips the rest', async () => {
  const root = tempRoot();
  const tmpDir = path.join(root, 'tmp');
  const service = createHandoffEnvService({ agentsSkillsDir: path.join(root, 'skills') });
  fs.mkdirSync(tmpDir, { recursive: true });
  const upload = path.join(tmpDir, 'multicc_1234_abcd12.png');
  fs.writeFileSync(upload, Buffer.from([0x89, 0x50, 0x4e, 0x47]));
  const chart = path.join(root, 'chart.png');
  fs.writeFileSync(chart, 'fakepng');
  const doc = path.join(root, 'notes.txt');
  fs.writeFileSync(doc, 'text');
  const messages = [
    { role: 'user', content: `看这张图 ${upload}` },
    { role: 'assistant', content: `图表：![chart](${chart}) 和 ![](https://remote/x.png) 与 data:image/png;base64,xxx` },
    { role: 'assistant', content: `非图片本地引用 ![](${doc}) 和已消失 ${path.join(tmpDir, 'multicc_99_gone.jpg')}` },
  ];
  const collected = await service.collectMessageAssets(messages, { tmpDir });
  const carried = collected.files.map(f => f.path);
  assert.ok(carried.includes(upload));
  assert.ok(carried.includes(chart));
  assert.ok(!carried.includes(doc)); // markdown-referenced but not an image
  assert.ok(collected.skipped.some(s => s.path === doc && /non-image/.test(s.reason)));
  assert.ok(collected.skipped.some(s => /multicc_99_gone/.test(s.path)));
  assert.ok(collected.files.every(f => f.encoding === 'base64'));

  // Per-file cap: default service would carry it, so use a tiny cap variant.
  const capped = createHandoffEnvService({ agentsSkillsDir: path.join(root, 'skills'), maxAssetFileBytes: 2 });
  const tiny = await capped.collectMessageAssets(messages, { tmpDir });
  assert.ok(tiny.files.length === 0 || tiny.files.every(f => f.size <= 2));
  assert.ok(tiny.skipped.length >= 2);
  fs.rmSync(root, { recursive: true, force: true });
});

test('restoreMessageAssets rewrites paths so imported conversations render', async () => {
  const root = tempRoot();
  const srcDir = path.join(root, 'src-tmp');
  const dstDir = path.join(root, 'dst-tmp');
  fs.mkdirSync(srcDir, { recursive: true });
  fs.mkdirSync(dstDir, { recursive: true });
  const service = createHandoffEnvService({ agentsSkillsDir: path.join(root, 'skills') });
  const oldPath = path.join(srcDir, 'multicc_1_ab.png');
  const bytes = Buffer.from([1, 2, 3, 4]);
  const assets = { files: [{ path: oldPath, name: 'multicc_1_ab.png', size: 4,
                             encoding: 'base64', content: bytes.toString('base64') }] };
  const mapping = await service.restoreMessageAssets(assets, { tmpDir: dstDir });
  assert.equal(mapping.length, 1);
  assert.notEqual(mapping[0].to, oldPath);
  assert.match(mapping[0].to, /multicc_handoff_/);
  assert.deepEqual(fs.readFileSync(mapping[0].to), bytes);
  const rewritten = service.rewriteAssetPaths(`看 ${oldPath} 这张图`, mapping);
  assert.equal(rewritten, `看 ${mapping[0].to} 这张图`);
  // Missing / unsafe assets are dropped, never thrown.
  assert.deepEqual(await service.restoreMessageAssets({ files: [{ path: '/x', name: '../up', content: '' }] }, { tmpDir: dstDir }), []);
  fs.rmSync(root, { recursive: true, force: true });
});

test('renderHandoffDoc mentions repo, model/provider policy, memory and skills sections', async () => {
  const root = tempRoot();
  const service = createHandoffEnvService({ agentsSkillsDir: path.join(root, 'skills') });
  const doc = service.renderHandoffDoc({
    payload: {
      v: 2, exportedAt: '2026-09-19T00:00:00Z',
      sessionMeta: { id: 's1', label: '源会话', cli: 'claude', model: 'glm-5.3', branch: 'multicc/s1' },
      contextDeps: { dirName: 'proj', repoRemote: 'git@example:proj.git', baseBranch: 'main',
                     projectDocs: { 'CLAUDE.md': 'x' } },
    },
    memoryReport: { shared: { written: ['team-facts.md'], skipped: [] } },
    skillResults: [{ name: 'team-skill', status: 'installed' }],
    gitNote: '2 unique commits',
  });
  assert.match(doc, /git@example:proj\.git/);
  assert.match(doc, /multicc\/s1/);
  // The source model is carried, the provider is not: the doc must say so and
  // must never point at a provider-credential file that no longer exists.
  assert.match(doc, /Source model: glm-5\.3/);
  assert.match(doc, /Providers do not travel with the bundle/);
  assert.doesNotMatch(doc, /handoff-provider|ANTHROPIC_|OPENAI_API_KEY/,
    'no provider env key name or credential file may appear in the manifest');
  assert.match(doc, /team-facts\.md/);
  assert.match(doc, /team-skill: installed/);
  assert.match(doc, /HANDOFF/);
  fs.rmSync(root, { recursive: true, force: true });
});

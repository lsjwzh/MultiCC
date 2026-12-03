'use strict';

const assert = require('node:assert/strict');
const test = require('node:test');
const { EventEmitter } = require('node:events');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

const { NEVER_SYNCED_STATUS, RETIRED_BUNDLED_SKILLS, createSkillSyncRuntime } = require('../src/native/binding').skillSyncRuntime;
const { mountSkillSyncRoutes } = require('../src/native/binding').hostOpsHost;

function createApp() {
  const routes = new Map();
  const register = method => (route, handler) => routes.set(`${method} ${route}`, handler);
  return { routes, get: register('GET'), post: register('POST') };
}

function invoke(app, method, route, request = {}) {
  const handler = app.routes.get(`${method} ${route}`);
  assert.equal(typeof handler, 'function', `missing ${method} ${route}`);
  const response = {
    statusCode: 200,
    body: undefined,
    status(code) { this.statusCode = code; return this; },
    json(body) { this.body = body; return this; },
  };
  handler({ body: {}, ...request }, response);
  return response;
}

function makeSkill(directory, name, version) {
  const skillDir = path.join(directory, name);
  fs.mkdirSync(skillDir, { recursive: true });
  fs.writeFileSync(path.join(skillDir, 'SKILL.md'), `---\nname: ${name}\ndescription: test\n---\n`);
  if (version !== undefined) fs.writeFileSync(path.join(skillDir, '.skill-version'), version);
  return skillDir;
}

function createHarness(t, options = {}) {
  const tempDir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-skill-sync-'));
  t.after(() => fs.rmSync(tempDir, { recursive: true, force: true }));
  const rootDir = path.join(tempDir, 'app');
  const agentsSkillsDir = path.join(tempDir, 'agents');
  const providerRoot = path.join(tempDir, 'providers');
  fs.mkdirSync(path.join(rootDir, 'skills'), { recursive: true });
  fs.mkdirSync(agentsSkillsDir, { recursive: true });

  const providers = ['claude', 'codex', 'hermes'].map(name => ({
    name,
    dir: path.join(providerRoot, name),
    protectedSubdirs: name === 'codex' ? ['.system'] : [],
  }));
  const state = {
    aiCallback: null,
    conversionCalls: [],
    converted: new Set(),
    reverseImports: options.reverseImports || [],
    converterStops: 0,
    detached: [],
    warnings: [],
    logs: [],
    timers: [],
    clearedTimers: [],
    watchers: [],
  };

  class FakeWatcher extends EventEmitter {
    constructor() {
      super();
      this.closeCalls = 0;
    }
    async close() { this.closeCalls++; }
  }

  const skillConverter = {
    AGENTS_ROOT: agentsSkillsDir,
    ensureSkillConverted(name) {
      state.conversionCalls.push(name);
      if (state.converted.has(name)) return { mechanical: [], queuedAi: [] };
      state.converted.add(name);
      return { mechanical: ['codex', 'hermes'], queuedAi: ['codex', 'hermes'] };
    },
    getLinkTarget(name) { return path.join(agentsSkillsDir, name); },
    importAllProviderSkills() { return state.reverseImports; },
    getAiQueueStatus() {
      return { queueLength: 1, items: [{ skillName: 'queued', provider: 'codex' }], timerActive: true };
    },
    onAiConvertNeeded(callback) { state.aiCallback = callback; },
    buildAiConvertPrompt(skillName, provider) {
      return {
        prompt: `rewrite '${skillName}' with $(unsafe) for ${provider}`,
        outputDir: path.join(tempDir, 'converted output', provider),
      };
    },
    stop() { state.converterStops++; },
    ...(options.skillConverter || {}),
  };
  const chokidar = {
    watch() {
      const watcher = new FakeWatcher();
      state.watchers.push(watcher);
      return watcher;
    },
  };
  const persistedSessions = options.persistedSessions || new Map([
    ['aux', { id: '__aux__', cli: 'claude' }],
    ['codex', { id: 'codex-host', cli: 'codex' }],
    ['claude', { id: 'claude-host', cli: 'claude', cwd: tempDir }],
  ]);
  const crypto = options.crypto || { randomBytes: () => Buffer.from('0102030405060708', 'hex') };

  const runtime = createSkillSyncRuntime({
    fs,
    path,
    os: { homedir: () => tempDir, tmpdir: () => tempDir },
    crypto,
    chokidar,
    skillConverter,
    persistedSessions,
    cwdForSession: session => session.cwd || tempDir,
    startDetached: options.startDetached || (async request => { state.detached.push(request); }),
    rootDir,
    // The real one starts a long-lived process in the user's home directory.
    cdpdProvisioner: options.cdpdProvisioner !== undefined ? options.cdpdProvisioner : null,
    claudeCommand: "/opt/Claude's/bin/claude",
    auxSessionId: '__aux__',
    agentsSkillsDir,
    providers,
    syncIntervalMs: 1234,
    setInterval(callback, delay) {
      const timer = { callback, delay, unrefCalled: false, unref() { this.unrefCalled = true; } };
      state.timers.push(timer);
      return timer;
    },
    clearInterval(timer) { state.clearedTimers.push(timer); },
    logger: {
      log(message) { state.logs.push(message); },
      warn(message) { state.warnings.push(message); },
    },
  });

  return {
    runtime,
    state,
    skillConverter,
    rootDir,
    agentsSkillsDir,
    providers,
    tempDir,
  };
}

test('bundled artifact rule installs and upgrades with its relative references intact', t => {
  const h = createHarness(t);
  const source = path.join(__dirname, '../skills/multicc-artifact');
  fs.cpSync(source, path.join(h.rootDir, 'skills/multicc-artifact'), { recursive: true });
  const rule = fs.readFileSync(path.join(source, 'references/registration-rule.md'), 'utf8');
  assert.equal(h.runtime.installBundledSkills(), 1);
  const destination = path.join(h.agentsSkillsDir, 'multicc-artifact');
  assert.equal(fs.readFileSync(path.join(destination, 'references/registration-rule.md'), 'utf8'), rule);
  assert.match(fs.readFileSync(path.join(destination, 'SKILL.md'), 'utf8'), /references\/registration-rule.md/);
  fs.writeFileSync(path.join(destination, '.skill-version'), '1');
  fs.rmSync(path.join(destination, 'references'), { recursive: true });
  assert.equal(h.runtime.installBundledSkills(), 1, 'version bump repairs old installations');
  assert.equal(h.runtime.installBundledSkills(), 0, 'same version does not reinstall');
  h.runtime.syncSharedSkills();
  for (const provider of h.providers) {
    assert.equal(fs.readFileSync(path.join(provider.dir, 'multicc-artifact/references/registration-rule.md'), 'utf8'), rule);
  }
});

test('bundled browser skill keeps its adapters and local launcher after sync', t => {
  const h = createHarness(t);
  const source = path.join(__dirname, '../skills/multicc-browser');
  fs.cpSync(source, path.join(h.rootDir, 'skills/multicc-browser'), { recursive: true });
  assert.equal(h.runtime.installBundledSkills(), 1);
  h.runtime.syncSharedSkills();
  // SKILL.md routes the model to the mbrowser reference first; a rename that
  // skips the sync would leave the installed skill with a dead link.
  assert.match(fs.readFileSync(path.join(source, 'SKILL.md'), 'utf8'), /references\/mbrowser.md/);
  for (const provider of h.providers) {
    const installed = path.join(provider.dir, 'multicc-browser');
    for (const relative of [
      'references/openclaw.md',
      'references/hermes.md',
      'references/browser-use-local.md',
      'references/macos-tiers.md',
      'references/mbrowser.md',
      'scripts/local_browser_use.py',
      'scripts/browser_probe.py',
    ]) {
      assert.equal(fs.readFileSync(path.join(installed, relative), 'utf8'),
        fs.readFileSync(path.join(source, relative), 'utf8'));
    }
  }
});

// SKILL.md tells the model to run `scripts/mcu.sh` itself, so the installed
// copy must carry an executable bit even though git stores these files 100644
// and cpSync copies that mode over verbatim.
test('bundled install makes shebang scripts under scripts/ executable', t => {
  const h = createHarness(t);
  const source = makeSkill(path.join(h.rootDir, 'skills'), 'scripted-skill', 'v1');
  fs.mkdirSync(path.join(source, 'scripts'));
  for (const [name, content] of [
    ['run.sh', '#!/bin/bash\necho run\n'],
    ['data.txt', 'plain data, no shebang\n'],
  ]) {
    fs.writeFileSync(path.join(source, 'scripts', name), content);
    fs.chmodSync(path.join(source, 'scripts', name), 0o644);
  }
  assert.equal(h.runtime.installBundledSkills(), 1);
  const destination = path.join(h.agentsSkillsDir, 'scripted-skill', 'scripts');
  // eslint-disable-next-line no-bitwise
  assert.notEqual(fs.statSync(path.join(destination, 'run.sh')).mode & 0o111, 0,
    'a shebang script must land executable');
  // eslint-disable-next-line no-bitwise
  assert.equal(fs.statSync(path.join(destination, 'data.txt')).mode & 0o111, 0,
    'a data file must keep its own mode');
});

test('bundled install never clobbers a same-named user skill without a version marker', t => {
  const h = createHarness(t);
  const source = path.join(__dirname, '../skills/multicc-artifact');
  fs.cpSync(source, path.join(h.rootDir, 'skills/multicc-artifact'), { recursive: true });
  const destination = path.join(h.agentsSkillsDir, 'multicc-artifact');
  fs.mkdirSync(destination, { recursive: true });
  fs.writeFileSync(path.join(destination, 'SKILL.md'), '---\nname: multicc-artifact\ndescription: user version\n---\nuser content');
  assert.equal(h.runtime.installBundledSkills(), 0, 'unmarked destination is skipped');
  assert.match(fs.readFileSync(path.join(destination, 'SKILL.md'), 'utf8'), /user content/);
  assert.ok(h.state.warnings.some(w => w.includes('user content not overwritten')),
    'the conflict is surfaced as a warning');
});

test('a renamed bundled skill is retired only where this installer owns it', t => {
  const h = createHarness(t);
  const [claude, codex, hermes] = h.providers;
  for (const p of h.providers) fs.mkdirSync(p.dir, { recursive: true });
  const shared = makeSkill(h.agentsSkillsDir, 'computer-use', '1');
  fs.mkdirSync(path.join(shared, '.converted/codex'), { recursive: true });
  fs.symlinkSync(path.join(shared, '.converted/codex'), path.join(codex.dir, 'computer-use'));
  fs.symlinkSync(shared, path.join(hermes.dir, 'computer-use'));
  // A hand-cloned upstream under the same name, and an unrelated link: never touched.
  makeSkill(claude.dir, 'computer-use');
  const elsewhere = makeSkill(h.tempDir, 'elsewhere');
  fs.mkdirSync(path.join(h.tempDir, 'other'));
  fs.symlinkSync(elsewhere, path.join(h.tempDir, 'other', 'computer-use'));

  assert.equal(h.runtime.retireBundledSkills(), 1);
  assert.ok(!fs.existsSync(shared));
  assert.throws(() => fs.lstatSync(path.join(codex.dir, 'computer-use')), /ENOENT/);
  assert.throws(() => fs.lstatSync(path.join(hermes.dir, 'computer-use')), /ENOENT/);
  assert.ok(fs.existsSync(path.join(claude.dir, 'computer-use/SKILL.md')), 'user clone survives');
  assert.equal(h.runtime.retireBundledSkills(), 0, 'idempotent');
});

test('an unmarked user skill under a retired name is kept', t => {
  const h = createHarness(t);
  makeSkill(h.agentsSkillsDir, 'computer-use');
  assert.equal(h.runtime.retireBundledSkills(), 0);
  assert.ok(fs.existsSync(path.join(h.agentsSkillsDir, 'computer-use/SKILL.md')));
});

test('no bundled skill ships under a retired name', () => {
  const bundled = fs.readdirSync(path.join(__dirname, '../skills'));
  for (const name of RETIRED_BUNDLED_SKILLS) assert.ok(!bundled.includes(name), name);
  assert.ok(bundled.includes('multicc-computer-use'));
});

test('real Codex and Hermes conversion copies the shared registration rule', t => {
  const h = createHarness(t);
  // Isolate the converter's OS-owned canonical directory without touching HOME.
  const converter = require('../src/native/binding').createSkillConverter(h.tempDir);
  t.after(() => converter.stop());
  const source = path.join(__dirname, '../skills/multicc-artifact');
  fs.cpSync(source, path.join(converter.AGENTS_ROOT, 'multicc-artifact'), { recursive: true });
  const result = converter.ensureSkillConverted('multicc-artifact');
  assert.deepEqual(result.mechanical.sort(), ['codex', 'hermes']);
  const rule = fs.readFileSync(path.join(source, 'references/registration-rule.md'), 'utf8');
  for (const provider of ['codex', 'hermes']) {
    assert.equal(fs.readFileSync(path.join(converter.getLinkTarget('multicc-artifact', provider),
      'references/registration-rule.md'), 'utf8'), rule);
  }
});

test('fresh provider conversions carry native crop scripts with executable permissions', t => {
  const h = createHarness(t);
  const converter = require('../src/native/binding').createSkillConverter(h.tempDir);
  t.after(() => converter.stop());
  const source = path.join(__dirname, '../skills/multicc-computer-use');
  const installed = path.join(converter.AGENTS_ROOT, 'multicc-computer-use');
  fs.cpSync(source, installed, { recursive: true });
  fs.chmodSync(path.join(installed, 'scripts/mcu.sh'), 0o644);
  converter.ensureSkillConverted('multicc-computer-use');
  for (const provider of ['codex', 'hermes']) {
    const script = path.join(converter.getLinkTarget('multicc-computer-use', provider), 'scripts/mcu.sh');
    assert.equal(fs.readFileSync(script, 'utf8'), fs.readFileSync(path.join(source, 'scripts/mcu.sh'), 'utf8'));
    assert.match(fs.readFileSync(script, 'utf8'), /snap-hires\)/);
    assert.equal(fs.statSync(script).mode & 0o777, 0o755);
  }
});

test('converted browser executors include their runtime modules and run offline', t => {
  const h = createHarness(t);
  const converter = require('../src/native/binding').createSkillConverter(h.tempDir);
  t.after(() => converter.stop());
  const source = path.join(__dirname, '../skills/multicc-browser');
  fs.cpSync(source, path.join(converter.AGENTS_ROOT, 'multicc-browser'), { recursive: true });
  converter.ensureSkillConverted('multicc-browser');
  for (const provider of ['codex', 'hermes']) {
    const installed = converter.getLinkTarget('multicc-browser', provider);
    const { spawnSync } = require('node:child_process');
    const result = spawnSync(process.execPath, [path.join(installed, 'bin/mbrowser'), '--help'], {
      encoding: 'utf8', timeout: 10000,
    });
    assert.equal(result.status, 0, result.stderr);
    assert.match(result.stdout, /usage: mbrowser/);
    assert.equal(fs.readFileSync(path.join(installed, 'lib/daemon.js'), 'utf8'),
      fs.readFileSync(path.join(source, 'lib/daemon.js'), 'utf8'));
  }
});

test('status and route DTOs preserve the never-synced contract', t => {
  const { runtime } = createHarness(t);
  const app = createApp();
  mountSkillSyncRoutes(app, runtime);

  assert.deepEqual([...app.routes.keys()], [
    'GET /api/skill-sync/status',
    'POST /api/skill-sync/run',
  ]);
  const response = invoke(app, 'GET', '/api/skill-sync/status');
  assert.equal(response.statusCode, 200);
  assert.deepEqual(response.body, NEVER_SYNCED_STATUS);
  assert.deepEqual(response.body, {
    ts: 0,
    status: 'never-synced',
    providers: null,
    linkCount: 0,
    skipCount: 0,
    convCount: 0,
    reverseImportCount: 0,
    bundledInstallCount: 0,
    sharedSkillCount: 0,
    sharedSkillNames: [],
    aiQueue: { queueLength: 0, items: [], timerActive: false },
    error: null,
  });
});

test('manual sync preserves bundled import, provider links and per-provider counts', t => {
  const harness = createHarness(t, { reverseImports: [{ name: 'one' }, { name: 'two' }] });
  makeSkill(path.join(harness.rootDir, 'skills'), 'bundled-skill', 'v1');
  makeSkill(harness.agentsSkillsDir, 'user-skill');

  const codexUserDir = makeSkill(harness.providers[1].dir, 'user-skill');
  const app = createApp();
  mountSkillSyncRoutes(app, harness.runtime);
  const response = invoke(app, 'POST', '/api/skill-sync/run');

  assert.equal(response.statusCode, 200);
  assert.equal(response.body.ok, true);
  assert.equal(response.body.result.bundledInstallCount, 1);
  assert.equal(response.body.result.reverseImportCount, 2);
  assert.equal(response.body.result.linkCount, 5);
  assert.equal(response.body.result.skipCount, 0);
  assert.equal(response.body.result.convCount, 2);
  assert.deepEqual(response.body.result.sharedSkillNames, ['bundled-skill', 'user-skill']);
  assert.deepEqual(response.body.result.providers, {
    claude: { linked: 2, skipped: 0, converted: 0 },
    codex: { linked: 1, skipped: 0, converted: 2 },
    hermes: { linked: 2, skipped: 0, converted: 0 },
  });
  assert.equal(fs.lstatSync(path.join(harness.providers[0].dir, 'bundled-skill')).isSymbolicLink(), true);
  assert.equal(fs.realpathSync(path.join(harness.providers[2].dir, 'user-skill')),
    fs.realpathSync(path.join(harness.agentsSkillsDir, 'user-skill')));
  assert.equal(fs.lstatSync(codexUserDir).isSymbolicLink(), false,
    'an unversioned provider-owned directory is never replaced');

  const second = invoke(app, 'POST', '/api/skill-sync/run');
  assert.equal(second.body.result.bundledInstallCount, 0);
  assert.equal(second.body.result.linkCount, 0);
  assert.equal(second.body.result.error, null);
});

test('failed manual sync records the failure, returns 500 and releases the running guard', t => {
  let calls = 0;
  const harness = createHarness(t, {
    skillConverter: {
      importAllProviderSkills() {
        calls++;
        if (calls === 1) throw new Error('reverse import failed');
        return [];
      },
    },
  });
  const app = createApp();
  mountSkillSyncRoutes(app, harness.runtime);

  const failed = invoke(app, 'POST', '/api/skill-sync/run');
  assert.equal(failed.statusCode, 500);
  assert.deepEqual(failed.body, { ok: false, error: 'reverse import failed' });
  assert.equal(harness.runtime.getStatus().error, 'reverse import failed');
  assert.equal(harness.runtime.isRunning(), false);

  const recovered = invoke(app, 'POST', '/api/skill-sync/run');
  assert.equal(recovered.statusCode, 200);
  assert.equal(recovered.body.result.error, null);
  assert.equal(harness.runtime.isRunning(), false);
});

test('manual and background failures redact secrets and do not escape timer or watcher callbacks', t => {
  let calls = 0;
  const harness = createHarness(t, {
    skillConverter: {
      importAllProviderSkills() {
        calls++;
        throw new Error('/Users/alice/.agents/skills/private token=skill-secret');
      },
      ensureSkillConverted() {
        throw new Error('/Users/alice/provider-dir Authorization: Bearer skill-secret');
      },
    },
  });
  const app = createApp();
  mountSkillSyncRoutes(app, harness.runtime);

  const manual = invoke(app, 'POST', '/api/skill-sync/run');
  assert.equal(manual.statusCode, 500);
  assert.deepEqual(manual.body, { ok: false, error: 'skill sync failed' });
  assert.equal(harness.runtime.getStatus().error, 'skill sync failed');

  assert.doesNotThrow(() => harness.runtime.start());
  assert.equal(harness.state.timers.length, 1);
  assert.doesNotThrow(() => harness.state.timers[0].callback());
  assert.equal(harness.runtime.getStatus().error, 'skill sync failed');
  assert.doesNotThrow(() => harness.state.watchers[0].emit(
    'error',
    new Error('/Users/alice/watcher token=skill-secret'),
  ));

  makeSkill(harness.agentsSkillsDir, 'watch-me');
  assert.doesNotThrow(() => harness.state.watchers[0].emit('addDir'));
  assert.equal(harness.runtime.getStatus().error, 'skill sync failed');
  assert.doesNotMatch(JSON.stringify({
    status: harness.runtime.getStatus(),
    warnings: harness.state.warnings,
  }), /skill-secret|\/Users\/alice/);
});

test('stop blocks new AI batches and drains a conversion already being submitted', async t => {
  let releaseSubmission;
  let submissionStarted;
  const started = new Promise(resolve => { submissionStarted = resolve; });
  const release = new Promise(resolve => { releaseSubmission = resolve; });
  const { hostSkillSyncDetached } = require('../src/native/binding').getNative();
  let orchestration;
  const harness = createHarness(t, {
    startDetached: hostSkillSyncDetached(() => orchestration),
  });
  orchestration = {
    async startDetached(request) {
      assert.equal(this, orchestration);
      harness.state.detached.push(request);
      submissionStarted();
      await release;
    },
  };
  harness.runtime.start();
  harness.state.aiCallback([{ skillName: 'queued', provider: 'codex' }]);
  await started;

  let stopped = false;
  const stopping = harness.runtime.stop().then(() => { stopped = true; });
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(stopped, false, 'stop waits for the in-flight detached submission');

  harness.state.aiCallback([{ skillName: 'ignored-after-stop', provider: 'codex' }]);
  releaseSubmission();
  await stopping;
  assert.equal(stopped, true);
  assert.equal(harness.state.detached.length, 1, 'no new conversion is accepted after stop begins');
});

test('a re-entrant manual request receives the legacy 409 without disturbing the active run', t => {
  const harness = createHarness(t);
  const app = createApp();
  mountSkillSyncRoutes(app, harness.runtime);
  let nestedResponse;
  harness.skillConverter.importAllProviderSkills = () => {
    nestedResponse = invoke(app, 'POST', '/api/skill-sync/run');
    return [];
  };

  const outerResponse = invoke(app, 'POST', '/api/skill-sync/run');
  assert.equal(nestedResponse.statusCode, 409);
  assert.deepEqual(nestedResponse.body, { ok: false, error: 'sync already running' });
  assert.equal(outerResponse.statusCode, 200);
  assert.equal(harness.runtime.isRunning(), false);
});

test('AI conversion materializes prompts and cleans them after detached submission failure', async t => {
  let promptSequence = 0;
  let submitted;
  const harness = createHarness(t, {
    crypto: {
      randomBytes() {
        promptSequence++;
        return Buffer.from(String(promptSequence).padStart(16, '0'), 'hex');
      },
    },
    async startDetached(request) {
      submitted = request;
      throw new Error('detached unavailable');
    },
  });

  harness.runtime.start();
  await harness.runtime.queueAiSkillConversions([{ skillName: "unsafe'$(touch nope)", provider: 'codex' }]);
  assert.equal(submitted.sessionId, 'claude-host');
  assert.equal(submitted.spec.cwd, harness.tempDir);
  assert.equal(submitted.spec.daemon, false);
  assert.equal(submitted.spec.intervalSec, 10);
  assert.equal(submitted.spec.maxChecks, 360);
  assert.match(submitted.spec.command, /^PROMPT_FILE='/);
  assert.match(submitted.spec.command, /trap 'rm -f -- "\$PROMPT_FILE"' EXIT/);
  assert.equal(submitted.spec.command.includes('$(touch nope)'), false,
    'prompt content never enters shell syntax');
  const promptFile = submitted.spec.command.match(/^PROMPT_FILE='([^']+)'/)[1];
  assert.equal(fs.existsSync(promptFile), false);
  assert.match(harness.state.warnings.at(-1), /AI conversion submit failed/);
  await harness.runtime.stop();
});

test('start and stop own one watcher and periodic timer and can restart cleanly', async t => {
  const harness = createHarness(t, { reverseImports: [{ name: 'startup' }] });
  makeSkill(harness.agentsSkillsDir, 'one');

  const first = harness.runtime.start();
  const duplicate = harness.runtime.start();
  assert.equal(duplicate, first);
  assert.equal(harness.state.watchers.length, 1);
  assert.equal(harness.state.timers.length, 1);
  assert.equal(harness.state.timers[0].delay, 1234);
  assert.equal(harness.state.timers[0].unrefCalled, true);

  harness.state.reverseImports = [{ name: 'periodic-a' }, { name: 'periodic-b' }];
  harness.state.timers[0].callback();
  assert.equal(harness.runtime.getStatus().reverseImportCount, 2);

  await harness.runtime.stop();
  await harness.runtime.stop();
  assert.deepEqual(harness.state.clearedTimers, [harness.state.timers[0]]);
  assert.equal(harness.state.watchers[0].closeCalls, 1);
  assert.ok(harness.state.converterStops >= 1);

  harness.runtime.start();
  assert.equal(harness.state.watchers.length, 2);
  assert.equal(harness.state.timers.length, 2);
  await harness.runtime.stop();
});

test('every bundled skill in the repo carries a .skill-version marker', () => {
  const root = path.join(__dirname, '..', 'skills');
  const missing = fs.readdirSync(root, { withFileTypes: true })
    .filter(entry => entry.isDirectory() && fs.existsSync(path.join(root, entry.name, 'SKILL.md')))
    .filter((entry) => {
      try { return !/^\d+$/.test(fs.readFileSync(path.join(root, entry.name, '.skill-version'), 'utf8').trim()); }
      catch (_) { return true; }
    })
    .map(entry => entry.name);
  assert.deepEqual(missing, [], 'skills without a numeric .skill-version are never distributed by installBundledSkills');
});

test('start makes sure the CDP gateway runs, and a failure there does not stop startup', async (t) => {
  const calls = [];
  const harness = createHarness(t, {
    cdpdProvisioner: { ensure: () => { calls.push('ensure'); return Promise.reject(new Error('no binary')); } },
  });
  assert.doesNotThrow(() => harness.runtime.start());
  await new Promise(resolve => setImmediate(resolve));
  assert.deepEqual(calls, ['ensure']);
  await harness.runtime.stop();
});

test('技能同步与冻结处理器对照原始结果、并发冲突和公开错误', () => {
  const frozen = require('./helpers/frozen-file-batch9/skill-sync');
  function exercise(mount) {
    const app = createApp(), answers = [];
    let error;
    mount(app, { getStatus() { return { running: false }; }, runNow() { if (error !== undefined) throw error; return null; } });
    for (error of [undefined, null, 'offline', new Error('failure'), { code: 'SKILL_SYNC_RUNNING' }]) {
      const res = invoke(app, 'POST', '/api/skill-sync/run');
      answers.push([res.statusCode, res.body]);
    }
    answers.push(invoke(app, 'GET', '/api/skill-sync/status').body);
    return answers;
  }
  assert.deepEqual(exercise(mountSkillSyncRoutes), exercise(frozen.mountSkillSyncRoutes));
});

test('default skill sync distributes native skills to agy (~/.gemini/config/skills)', t => {
  const tempDir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-skill-sync-agy-'));
  t.after(() => fs.rmSync(tempDir, { recursive: true, force: true }));
  const rootDir = path.join(tempDir, 'app');
  fs.mkdirSync(path.join(rootDir, 'skills'), { recursive: true });
  const converter = require('../src/native/binding').createSkillConverter(tempDir);
  t.after(() => converter.stop());

  assert.equal(converter.PROVIDERS.agy.dir, path.join(tempDir, '.gemini/config/skills'));
  makeSkill(converter.AGENTS_ROOT, 'demo-agy-skill', '1');
  assert.equal(converter.conversionStatus('demo-agy-skill').agy, 'native');
  assert.equal(
    converter.getLinkTarget('demo-agy-skill', 'agy'),
    path.join(converter.AGENTS_ROOT, 'demo-agy-skill'),
  );

  const runtime = createSkillSyncRuntime({
    fs,
    path,
    os: { homedir: () => tempDir, tmpdir: () => tempDir },
    crypto: { randomBytes: () => Buffer.from('0102030405060708', 'hex') },
    chokidar: { watch() { return { on() { return this; }, async close() {} }; } },
    skillConverter: converter,
    persistedSessions: new Map(),
    cwdForSession: () => tempDir,
    startDetached: async () => {},
    rootDir,
    cdpdProvisioner: null,
    desktopAgentProvisioner: null,
    claudeCommand: '/bin/true',
    auxSessionId: '__aux__',
    logger: { log() {}, warn() {} },
  });
  const result = runtime.syncSharedSkills();
  assert.equal(result.providers.agy.linked, 1);
  assert.equal(result.providers.agy.converted, 0);
  const agySkillLink = path.join(tempDir, '.gemini/config/skills/demo-agy-skill');
  assert.equal(fs.lstatSync(agySkillLink).isSymbolicLink(), true);
  assert.equal(
    fs.realpathSync(agySkillLink),
    fs.realpathSync(path.join(converter.AGENTS_ROOT, 'demo-agy-skill')),
  );
});

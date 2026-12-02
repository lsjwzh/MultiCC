'use strict';

const assert = require('node:assert/strict');
const test = require('node:test');
const fs = require('node:fs');
const path = require('node:path');
const { spawn } = require('node:child_process');
const { randomUUID } = require('node:crypto');
const prepareTurn = require('./helpers/claude-turn');
const { processSpawnArgs } = require('../src/native/binding');

test('Claude SDK config reads settings and cleans the private temporary directory', t => {
  const os = require('node:os');
  const binding = require('../src/native/binding');
  const native = binding.getNative();
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-sdk-config-test-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const settingsFile = path.join(root, 'settings.json');
  const settings = { env: { HOME: root }, defaultMode: 'default' };
  fs.writeFileSync(settingsFile, JSON.stringify(settings));
  const cfg = { cwd: root, env: {}, sdkOptions: { model: 'test' }, sessionId: 'test-session', settingsFile };
  const expected = native.claudeSdkFingerprint(cfg, null, JSON.parse(JSON.stringify(settings)));
  assert.equal(binding.claudeSdkConfig.fingerprint(cfg), expected);
  const lane = binding.claudeSdkConfig.laneOptions(cfg, true, {});
  t.after(() => lane.dispose());
  const dir = path.dirname(lane.config.settingsPath);
  assert.equal(fs.existsSync(dir), true);
  if (process.platform !== 'win32') assert.equal(fs.statSync(dir).mode & 0o777, 0o700);
  assert.equal(lane.config.resume, true);
  assert.deepEqual(lane.config.settings, settings);
  lane.dispose();
  assert.equal(fs.existsSync(dir), false);

  const fault = new Error('chmod failed');
  const actions = [];
  assert.throws(() => native.claudeSdkPrepareLane({ ...cfg, settingsFile: null }, false, {}, {
    path, tmpdir: () => root,
    fs: {
      mkdtempSync: prefix => prefix + 'fixture',
      chmodSync() { throw fault; },
      rmSync: (file, options) => actions.push([file, options]),
    },
  }), error => error === fault);
  assert.deepEqual(actions, [[path.join(root, 'multicc-sdk-fixture'), { recursive: true, force: true }]]);
});

function sdkProcess(invocation, cwd, env) {
  return new Promise((resolve, reject) => {
    const child = spawn(invocation.cmd, processSpawnArgs(invocation), {
      cwd, env, stdio: ['ignore', 'pipe', 'pipe'], detached: process.platform !== 'win32',
    });
    let stdout = '', stderr = '';
    const timer = setTimeout(() => {
      try { process.kill(process.platform === 'win32' ? child.pid : -child.pid, 'SIGKILL'); } catch (_) {}
      reject(new Error(`SDK process timed out: ${stderr.slice(-1000)}`));
    }, 40000);
    child.stdout.on('data', data => { stdout += data; });
    child.stderr.on('data', data => { stderr += data; });
    child.once('error', error => { clearTimeout(timer); reject(error); });
    child.once('close', code => {
      clearTimeout(timer);
      try { resolve({ code, stderr, events: stdout.trim().split('\n').filter(Boolean).map(JSON.parse) }); }
      catch (error) { reject(error); }
    });
  });
}

const sdkFixture = require('./helpers/claude-sdk-fixture');

test('real Agent SDK creates a fresh target after 34 source replies, then resumes across processes', { timeout: 110000 }, async t => {
  const { cwd, configDir, env, requests } = await sdkFixture(t);
  const id = randomUUID();
  const record = { id: 'sdk-handoff', kind: 'chat', cli: 'claude-exp', cliSessionId: id,
    model: 'claude-sonnet-4-6', pendingCliHandoff: { status: 'pending', toCli: 'claude-exp', reusedTarget: false } };
  const history = Array.from({ length: 34 }, () => ({ role: 'assistant', content: 'source Claude reply' }));
  const first = await prepareTurn({ record, cwd, history, connected: true, text: 'remember SDK_FIRST_MARKER' });
  assert.equal(first.envelope.historyHandle.isFirstTurn, true);
  assert.ok(first.invocation.args.includes('--session-id'), first.invocation.args.join(' '));

  // Reproduce the production symptom with the real SDK before testing recovery.
  const bad = { ...first.invocation, args: first.invocation.args.map(a => a === '--session-id' ? '--resume' : a) };
  const missing = await sdkProcess(bad, cwd, env);
  assert.equal(missing.code, 1);
  assert.match(JSON.stringify(missing.events), /No conversation found with session ID/);
  assert.equal(requests.length, 0, 'missing native history fails before any model request');

  const created = await sdkProcess(first.invocation, cwd, env);
  assert.equal(created.code, 0, created.stderr);
  assert.ok(created.events.some(e => e.type === 'result' && e.subtype === 'success'));
  assert.ok(created.events.some(e => e.type === 'system' && e.subtype === 'init' && e.session_id === id));
  assert.ok(fs.readdirSync(path.join(configDir, 'projects'), { recursive: true }).some(file => file.endsWith(`${id}.jsonl`)));

  // Even a still-pending handoff must resume when an earlier attempt wrote history.
  const second = await prepareTurn({ record: JSON.parse(JSON.stringify(record)), cwd, history, connected: false, text: 'second turn' });
  assert.equal(second.envelope.historyHandle.isFirstTurn, false);
  assert.ok(second.invocation.args.includes('--resume'), second.invocation.args.join(' '));
  const resumed = await sdkProcess(second.invocation, cwd, env);
  assert.equal(resumed.code, 0, resumed.stderr);
  assert.ok(resumed.events.some(e => e.type === 'result' && e.subtype === 'success'));
  assert.ok(requests.some(r => JSON.stringify(r.messages).includes('SDK_FIRST_MARKER')
    && JSON.stringify(r.messages).includes('second turn')), 'resumed request contains first-turn history');
});

test('real Agent SDK resumes after first-run max_turns with zero successful host replies', { timeout: 110000 }, async t => {
  const toolId = 'toolu_interrupted_read';
  const { cwd, configDir, env, requests } = await sdkFixture(t, ({ index, cwd }) => index === 1
    ? { type: 'tool_use', id: toolId, name: 'Read', input: { file_path: path.join(cwd, 'fixture.txt') } }
    : null);
  fs.writeFileSync(path.join(cwd, 'fixture.txt'), 'SDK_TOOL_HISTORY_MARKER\n');
  const record = { id: 'sdk-interrupted', kind: 'chat', cli: 'claude-exp', cliSessionId: null,
    model: 'claude-sonnet-4-6' };
  const first = await prepareTurn({ record, cwd, connected: true, text: 'read SDK_INTERRUPTED_MARKER' });
  assert.ok(first.invocation.args.includes('--session-id'), first.invocation.args.join(' '));
  // The retired Goal budget no longer reaches the envelope (maxTurns is 0), so
  // cap the run at the CLI layer to reproduce an interrupted first run. The
  // adapter ends its args with `--`; flags must go before it. This test pins
  // SDK resume, not the retired goal-limit plumbing.
  const args = [...first.invocation.args];
  const separator = args.lastIndexOf('--');
  args.splice(separator >= 0 ? separator : args.length, 0, '--max-turns', '1');
  const capped = { ...first.invocation, args };
  const id = record.cliSessionId;
  const interrupted = await sdkProcess(capped, cwd, env);
  assert.equal(interrupted.code, 1, interrupted.stderr);
  assert.ok(interrupted.events.some(e => e.type === 'result' && e.subtype === 'error_max_turns'), JSON.stringify(interrupted.events));
  assert.ok(interrupted.events.some(e => e.type === 'user'
    && e.message.content.some(block => block.type === 'tool_result' && block.tool_use_id === toolId)), 'real tool ran before the unsuccessful result');
  assert.ok(fs.readdirSync(path.join(configDir, 'projects'), { recursive: true }).some(file => file.endsWith(`${id}.jsonl`)));
  assert.equal(requests.length, 1);

  // Replay the old host choice to reproduce the exact reported startup failure.
  const collision = await sdkProcess(capped, cwd, env);
  assert.equal(collision.code, 1);
  assert.match(JSON.stringify(collision.events), /Session ID .* is already in use/);
  assert.equal(requests.length, 1, 'native collision never reaches the model API');

  // No final assistant reply was persisted; both the live host and a restarted
  // host must still resume the native history produced by the failed turn.
  const history = [{ role: 'user', content: 'read SDK_INTERRUPTED_MARKER' }];
  for (const connected of [true, false]) {
    const recovered = await prepareTurn({ record: { ...record }, cwd, history, connected, text: 'finish recovery' });
    assert.equal(recovered.envelope.historyHandle.isFirstTurn, false, `connected=${connected}`);
    const resumeAt = recovered.invocation.args.indexOf('--resume');
    assert.ok(resumeAt > 0, recovered.invocation.args.join(' '));
    assert.equal(recovered.invocation.args[resumeAt + 1], id);
  }
  const recovery = await prepareTurn({ record, cwd, history, text: 'finish recovery' });
  const resumed = await sdkProcess(recovery.invocation, cwd, env);
  assert.equal(resumed.code, 0, resumed.stderr);
  assert.ok(resumed.events.some(e => e.type === 'result' && e.subtype === 'success' && e.session_id === id));
  const resumedMessages = JSON.stringify(requests.at(-1).messages);
  assert.match(resumedMessages, /SDK_INTERRUPTED_MARKER/);
  assert.match(resumedMessages, /SDK_TOOL_HISTORY_MARKER/);
  assert.match(resumedMessages, /toolu_interrupted_read/);
  assert.match(resumedMessages, /finish recovery/);
});

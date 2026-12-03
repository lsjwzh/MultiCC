'use strict';

const assert = require('assert');
const fs = require('fs');
const os = require('os');
const path = require('path');
const binding = require('../src/native/binding');
const { createBackgroundTaskRuntime } = binding.backgroundTaskRuntime;

function makeClock() {
  let time = 0;
  let sequence = 0;
  const timers = [];
  let unrefCount = 0;
  function setTimer(fn, delay) {
    const timer = {
      id: ++sequence,
      at: time + delay,
      fn,
      cleared: false,
      unref() { unrefCount += 1; },
    };
    timers.push(timer);
    return timer;
  }
  function clearTimer(timer) {
    if (timer) timer.cleared = true;
  }
  function advance(ms) {
    time += ms;
    for (;;) {
      const timer = timers
        .filter(item => !item.cleared && item.at <= time)
        .sort((a, b) => a.at - b.at || a.id - b.id)[0];
      if (!timer) break;
      timer.cleared = true;
      timer.fn();
    }
  }
  return { now: () => time, setTimer, clearTimer, advance, get unrefCount() { return unrefCount; } };
}

function makeHarness(overrides = {}) {
  const clock = makeClock();
  const broadcasts = [];
  const observations = [];
  const notes = [];
  const injections = [];
  const files = new Map();
  const logs = [];
  const orchestration = {
    observeTask(observation) { observations.push(observation); },
  };
  const dependencies = {
    broadcast: (sessionName, event) => broadcasts.push({ sessionName, event }),
    ...binding.getNative().hostBackgroundRuntimePorts({
      getOrchestrationRuntime: () => orchestration,
      waitInjector: { noteBgResultInjected: sessionName => notes.push(sessionName) },
      delivery: {
        deliverSystem(sessionName, text, origin) { injections.push({ sessionName, text, origin }); },
      },
      process: { getuid: () => 501 },
    }),
    readFile: file => {
      if (!files.has(file)) throw new Error('ENOENT');
      return files.get(file);
    },
    realpath: value => value === '/tmp' ? '/private/tmp' : `/real${value}`,
    setTimer: clock.setTimer,
    clearTimer: clock.clearTimer,
    now: clock.now,
    logger: {
      warn: message => logs.push({ level: 'warn', message }),
      info: message => logs.push({ level: 'info', message }),
    },
    completionWindowMs: 100,
    // Hermetic by default: no durable nudge ledger unless a case names one, so
    // the suite never writes into the real data root.
    settledNudgeFile: null,
    ...overrides,
  };
  const runtime = createBackgroundTaskRuntime(dependencies);
  return { runtime, clock, broadcasts, observations, notes, injections, files, logs, dependencies };
}

// The writer shadow no longer spawns `tail`; it polls the output file through
// readFile on a 500ms clock (see native/addon/src/background_tasks.rs).
const SHADOW_POLL_MS = 500;
function shadowFile(taskId, sessionId = 'native') {
  return `/private/tmp/claude-501/-real-repo/${sessionId}/tasks/${taskId}.output`;
}

let passed = 0;
async function test(name, fn) {
  try {
    await fn();
    passed += 1;
    console.log('  ✓', name);
  } catch (error) {
    console.error('  ✗', name);
    throw error;
  }
}

(async () => {
  await test('constructor fails closed when a required host dependency is missing', () => {
    assert.throws(() => createBackgroundTaskRuntime({}), /broadcast is required/);
    const harness = makeHarness();
    const missing = { ...harness.dependencies };
    delete missing.observeTask;
    assert.throws(() => createBackgroundTaskRuntime(missing), /observeTask is required/);
  });

  await test('public API is narrow and frozen', () => {
    const { runtime } = makeHarness();
    assert.deepStrictEqual(Object.keys(runtime).sort(), [
      'backgroundSilenceMs', 'handleEvent', 'hasLiveBackgroundTasks', 'hasProcessBackgroundTasks', 'listActiveBackgroundTasks',
      'markTaskOutputAwaiting', 'reapSessionShadows', 'recordMainToolUseId',
      'stopAll', 'stopForInsert', 'stopSession', 'takeStoppedNote',
    ]);
    assert.strictEqual(Object.isFrozen(runtime), true);
  });

  await test('production host delegates events, dedup marks, teardown and shutdown', () => {
    const root = path.join(__dirname, '..');
    const server = fs.readFileSync(path.join(root, 'server.js'), 'utf8');
    const source = fs.readFileSync(path.join(root, 'native/addon/src/host_bridge_ports/runtime.rs'), 'utf8');
    const turnEngine = fs.readFileSync(path.join(root, 'native/addon/src/host_bridge_ports/turn_engine.rs'), 'utf8');
    const lifecycle = fs.readFileSync(path.join(root, 'native/addon/src/lifecycle/close.rs'), 'utf8');
    const cascade = fs.readFileSync(path.join(root, 'native/addon/src/session_lifecycle/cascade.rs'), 'utf8');
    assert.match(server, /createBackgroundTaskRuntime\s*\(\s*\{/);
    const stream = fs.readFileSync(path.join(root, 'native/addon/src/turn_engine/streaming/backend.rs'), 'utf8');
    assert.match(stream, /c"getBackgroundTaskRuntime"[\s\S]{0,200}c"handleEvent"/);
    assert.match(turnEngine, /c"getBackgroundTaskRuntime"[\s\S]{0,120}c"markTaskOutputAwaiting"/);
    assert.match(cascade, /call\(background, c"stopSession", &\[id\(p\)\?\]\)/);
    assert.match(lifecycle, /let background = runtime\(s, c"backgroundTaskRuntime"\)[\s\S]*call\(background, c"stopAll"/);
    // SDK 0.3.289 control channel: the host must keep wiring both so a lane that
    // has it gets the authoritative output / precise stop, and every other lane
    // still falls back (the runtime treats them as optional by design).
    assert.match(server, /fetchTaskOutput:\s*chatStream\.getTaskOutput/);
    assert.match(server, /stopTask:\s*chatStream\.stopTask/);
    assert.match(source, /c"fetchTaskOutput"/);
    assert.match(source, /c"stopTask"/);
    assert.doesNotMatch(server, /function\s+(?:handleBackgroundTaskEvent|startMonitorShadow|stopMonitorShadow)\b/);
    assert.doesNotMatch(source, /require\(['"](?:fs|child_process|(?:\.\.\/)+server)/);
  });

  await test('task_started classifies foreground Bash and sub-agent tasks and records ledger facts', () => {
    const h = makeHarness();
    const foreground = h.runtime.handleEvent('s1', {
      cwd: '/repo',
      _activeTurn: { turnId: 'turn-fg' },
      currentToolCalls: [{ id: 'tool-fg', name: 'Bash', input: { command: 'echo hi' } }],
    }, {
      subtype: 'task_started', task_id: 'task-fg', tool_use_id: 'tool-fg',
      session_id: 'native', description: 'foreground',
    });
    const sidechain = h.runtime.handleEvent('s1', { cwd: '/repo', currentToolCalls: [] }, {
      subtype: 'task_started', task_id: 'task-agent', tool_use_id: 'agent-tool',
      session_id: 'native', description: 'agent work',
    });
    assert.strictEqual(foreground.kind, 'sync-bash');
    assert.strictEqual(sidechain.kind, 'agent-task');
    assert.deepStrictEqual(h.observations.map(item => item.detail.kind), ['sync-bash', 'agent-task']);
    assert.strictEqual(h.observations[0].detail.originTurnId, 'turn-fg');
    assert.strictEqual(h.observations[1].detail.originTurnId, null);
    assert.strictEqual(h.broadcasts[0].event.background, false);
    assert.strictEqual(h.broadcasts[0].event.command, 'echo hi');
    assert.strictEqual(h.broadcasts[1].event.background, true);
    // A non-Monitor task gets a polling writer shadow on its output file.
    h.broadcasts.length = 0;
    h.files.set(shadowFile('task-fg'), 'hello from the shadow\n');
    h.clock.advance(SHADOW_POLL_MS);
    assert.deepStrictEqual(h.broadcasts.map(item => item.event.type), ['monitor_progress']);
    assert.strictEqual(h.broadcasts[0].event.description, 'foreground');
  });

  await test('live-task tracking distinguishes background work from foreground sync Bash', () => {
    const h = makeHarness();
    // Foreground sync Bash: tagged as sync-bash, must NOT count as live background.
    h.runtime.handleEvent('s1', {
      cwd: '/repo',
      currentToolCalls: [{ id: 'tool-fg', name: 'Bash', input: { command: 'echo hi' } }],
    }, { subtype: 'task_started', task_id: 'task-fg', tool_use_id: 'tool-fg', session_id: 'native', description: 'fg' });
    assert.strictEqual(h.runtime.hasLiveBackgroundTasks('s1'), false, 'sync bash is not background');
    assert.deepStrictEqual(h.runtime.listActiveBackgroundTasks('s1'), []);
    // A real background task (run_in_background) does count.
    h.runtime.handleEvent('s1', {
      cwd: '/repo',
      currentToolCalls: [{ id: 'tool-bg', name: 'Bash', input: { run_in_background: true } }],
    }, { subtype: 'task_started', task_id: 'task-bg', tool_use_id: 'tool-bg', session_id: 'native', description: 'long build' });
    assert.strictEqual(h.runtime.hasLiveBackgroundTasks('s1'), true);
    const snapshot = h.runtime.listActiveBackgroundTasks('s1');
    assert.deepStrictEqual(snapshot, [{ id: 'task-bg', task_id: 'task-bg', description: 'long build' }]);
    assert.strictEqual(h.runtime.hasLiveBackgroundTasks('other-session'), false);
  });

  await test('background silence tracks the quietest gap a tail reports, and never invents one', () => {
    const h = makeHarness();
    assert.strictEqual(h.runtime.backgroundSilenceMs('s1'), 0, 'no background work at all is not silence');
    h.runtime.handleEvent('s1', {
      cwd: '/repo',
      currentToolCalls: [{ id: 'tool-bg', name: 'Bash', input: { run_in_background: true } }],
    }, { subtype: 'task_started', task_id: 'task-bg', tool_use_id: 'tool-bg', session_id: 'native', description: 'long build' });
    // A task that has never printed a line is indistinguishable from one that
    // died mid-line, so it reports unbounded silence rather than a young age.
    assert.strictEqual(h.runtime.backgroundSilenceMs('s1'), Infinity);
    h.clock.advance(6000);
    h.files.set(shadowFile('task-bg'), 'still building\n');
    h.clock.advance(SHADOW_POLL_MS); // the poll that sees the first line starts the gap
    assert.strictEqual(h.runtime.backgroundSilenceMs('s1'), 0,
      'a poll that just consumed the line reports zero gap');
    h.clock.advance(2000);
    assert.strictEqual(h.runtime.backgroundSilenceMs('s1'), 2000, 'the last progress poll starts the gap');
    assert.strictEqual(h.runtime.backgroundSilenceMs('other-session'), 0);
    // A persistent Monitor runs without a tail shadow: it cannot report progress,
    // so it must not be read as silent background work either.
    h.runtime.recordMainToolUseId('s2', 'persistent-mon-tool');
    h.runtime.handleEvent('s2', {
      cwd: '/repo',
      currentToolCalls: [{ id: 'persistent-mon-tool', name: 'Monitor', input: { pattern: 'DONE', persistent: true } }],
    }, { subtype: 'task_started', task_id: 'mon-task', tool_use_id: 'persistent-mon-tool', session_id: 'native', description: 'persistent progress' });
    h.clock.advance(600000);
    assert.strictEqual(h.runtime.backgroundSilenceMs('s2'), 0, 'no shadow means no silence signal');
  });

  await test('reapSessionShadows settles orphaned tasks with interrupted ledger + monitor_done, and is idempotent', () => {
    const h = makeHarness();
    h.runtime.handleEvent('s1', {
      cwd: '/repo',
      currentToolCalls: [{ id: 'tool-bg', name: 'Bash', input: { run_in_background: true } }],
    }, { subtype: 'task_started', task_id: 'task-bg', tool_use_id: 'tool-bg', session_id: 'native', description: 'long build' });
    h.broadcasts.length = 0;
    h.observations.length = 0;
    const reaped = h.runtime.reapSessionShadows('s1', { reason: 'stream_exit' });
    assert.strictEqual(reaped, 1);
    const done = h.broadcasts.find(b => b.event.type === 'monitor_done');
    assert.ok(done, 'a synthetic monitor_done is broadcast');
    assert.strictEqual(done.event.status, 'interrupted');
    assert.strictEqual(done.event.task_id, 'task-bg');
    assert.strictEqual(done.event.background, true);
    const ledger = h.observations.find(o => o.taskId === 'task-bg');
    assert.strictEqual(ledger.status, 'interrupted');
    // No live tasks remain, and a second reap is a no-op.
    assert.strictEqual(h.runtime.hasLiveBackgroundTasks('s1'), false);
    assert.strictEqual(h.runtime.reapSessionShadows('s1', { reason: 'stream_exit' }), 0);
  });

  await test('shadow polling emits only a safe throttled progress description, never the raw line', () => {
    const h = makeHarness();
    h.runtime.handleEvent('s1', {
      cwd: '/repo',
      currentToolCalls: [{ id: 'tool-bg', name: 'Bash', input: { run_in_background: true } }],
    }, {
      subtype: 'task_started', task_id: 'task-bg', tool_use_id: 'tool-bg',
      session_id: 'native', description: 'build\nstep',
    });
    h.broadcasts.length = 0;
    const file = shadowFile('task-bg');
    h.files.set(file, 'SECRET RAW OUTPUT\n');
    h.clock.advance(SHADOW_POLL_MS);
    h.files.set(file, 'SECRET RAW OUTPUT\nSECOND SECRET\n');
    h.clock.advance(5000); // the per-shadow throttle is 5000ms
    // The comparison is `<`, so a poll exactly one window after the last signal
    // still broadcasts; only a strictly smaller gap is throttled.
    assert.strictEqual(h.broadcasts.length, 2, 'a poll exactly at the throttle boundary emits');
    h.files.set(file, 'SECRET RAW OUTPUT\nSECOND SECRET\nTHIRD SECRET\n');
    h.clock.advance(SHADOW_POLL_MS);
    assert.strictEqual(h.broadcasts.length, 2, 'first signal and one after the throttle window');
    assert.deepStrictEqual(h.broadcasts.map(item => item.event.description), ['build step', 'build step']);
    assert.ok(!JSON.stringify(h.broadcasts).includes('SECRET'), 'raw output bytes never leave the runtime');
    assert.ok(h.broadcasts.every(item => item.event.type === 'monitor_progress'));
  });

  await test('shadow polling reads a real output file through the host readFile port', () => {
    const root = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-bg-shadow-'));
    try {
      const uid = typeof process.getuid === 'function' ? process.getuid() : 501;
      const realRoot = fs.realpathSync(root);
      const encoded = realRoot.replace(/[/.]/g, '-');
      const outputDir = path.join(realRoot, `claude-${uid}`, encoded, 'native', 'tasks');
      fs.mkdirSync(outputDir, { recursive: true });
      const outputFile = path.join(outputDir, 'task-real.output');
      const h = makeHarness({
        readFile: fs.readFileSync,
        realpath: fs.realpathSync,
        tmpdir: () => root,
        getuid: () => uid,
      });
      h.runtime.handleEvent('s1', {
        cwd: realRoot,
        currentToolCalls: [{ id: 'tool-real', name: 'Bash', input: { run_in_background: true } }],
      }, {
        subtype: 'task_started', task_id: 'task-real', tool_use_id: 'tool-real',
        session_id: 'native', description: 'real file',
      });
      h.broadcasts.length = 0;
      fs.writeFileSync(outputFile, 'real output line\n');
      h.clock.advance(SHADOW_POLL_MS);
      const progress = h.broadcasts.filter(item => item.event.type === 'monitor_progress');
      assert.strictEqual(progress.length, 1, 'the real file must surface as one progress frame');
      assert.strictEqual(progress[0].event.description, 'real file');
    } finally {
      fs.rmSync(root, { recursive: true, force: true });
    }
  });

  await test('task progress normalizes ledger status and keeps raw output out of the UI DTO', () => {
    const h = makeHarness();
    const cases = [
      ['completed', 'completed'], ['error', 'failed'], ['cancelled', 'interrupted'], ['busy', 'running'],
    ];
    for (const [raw, expected] of cases) {
      const result = h.runtime.handleEvent('s1', {}, {
        subtype: 'task_progress', task_id: `t-${raw}`, status: raw,
        description: 'still running', output: `private-${raw}`,
      });
      assert.strictEqual(result.status, expected);
    }
    assert.deepStrictEqual(h.observations.map(item => item.status), cases.map(item => item[1]));
    assert.ok(h.observations[1].detail.lastOutput.includes('private-error'), 'ledger retains the observed fact');
    assert.ok(!JSON.stringify(h.broadcasts).includes('private-'), 'progress DTO contains no raw output');
    assert.ok(h.broadcasts.every(item => item.event.description === 'still running'));
  });

  await test('completion suppression preserves TaskOutput then sync Bash then sidechain behavior', () => {
    const h = makeHarness();
    h.runtime.markTaskOutputAwaiting('s1', { block: true, task_id: 'pulled' });
    let result = h.runtime.handleEvent('s1', {}, {
      subtype: 'task_notification', task_id: 'pulled', status: 'completed',
    });
    assert.strictEqual(result.decision, 'taskoutput');

    h.runtime.handleEvent('s1', {
      cwd: '/repo', currentToolCalls: [{ id: 'fg', name: 'Bash', input: {} }],
    }, { subtype: 'task_started', task_id: 'sync', tool_use_id: 'fg', session_id: 'native' });
    result = h.runtime.handleEvent('s1', {}, {
      subtype: 'task_notification', task_id: 'sync', tool_use_id: 'fg', status: 'completed',
    });
    assert.strictEqual(result.decision, 'sync-bash');

    h.runtime.handleEvent('s1', { cwd: '/repo', currentToolCalls: [] }, {
      subtype: 'task_started', task_id: 'agent', tool_use_id: 'agent-tool', session_id: 'native',
    });
    result = h.runtime.handleEvent('s1', {}, {
      subtype: 'task_notification', task_id: 'agent', tool_use_id: 'agent-tool', status: 'completed',
    });
    assert.strictEqual(result.decision, 'sidechain');
    h.clock.advance(100);
    assert.strictEqual(h.notes.length, 0);
    assert.strictEqual(h.injections.length, 0);
  });

  await test('Monitor notifications use hook admission and never pin a writer shadow', () => {
    const h = makeHarness();
    h.files.set('/out/monitor', 'DONE\n');
    h.runtime.recordMainToolUseId('s1', 'mon-tool');
    const started = h.runtime.handleEvent('s1', {
      cwd: '/repo',
      currentToolCalls: [{ id: 'mon-tool', name: 'Monitor', input: { pattern: 'DONE', persistent: false } }],
    }, {
      subtype: 'task_started', task_id: 'mon-task', tool_use_id: 'mon-tool',
      session_id: 'native', description: '1688 image extraction pass progress',
    });
    assert.strictEqual(started.kind, 'monitor');
    assert.strictEqual(h.runtime.hasProcessBackgroundTasks('s1'), true);
    h.broadcasts.length = 0;
    h.observations.length = 0;
    const result = h.runtime.handleEvent('s1', {}, {
      subtype: 'task_notification', task_id: 'mon-task', tool_use_id: 'mon-tool',
      output_file: '/out/monitor', status: 'completed', summary: 'stream ended',
    });
    assert.strictEqual(result.decision, 'monitor');
    assert.strictEqual(h.runtime.listActiveBackgroundTasks('s1').length, 0, 'completion retires the watch');
    const done = h.broadcasts.find(item => item.event.type === 'monitor_done');
    assert.ok(done, 'Monitor completion still closes the UI spinner');
    assert.strictEqual(done.event.task_id, 'mon-task');
    assert.strictEqual(done.event.output, 'DONE\n');
    assert.strictEqual(h.observations[0].status, 'completed');
    h.clock.advance(100);
    assert.strictEqual(h.notes.length, 1);
    assert.strictEqual(h.injections.length, 1);
    assert.match(h.injections[0].text, /DONE/);
    h.clock.advance(5000);
    assert.strictEqual(h.runtime.hasProcessBackgroundTasks('s1'), false);
  });

  await test('persistent Monitor retains the process and its hook owns notification delivery', () => {
    const h = makeHarness();
    h.files.set('/out/persistent-monitor', 'DONE\n');
    h.runtime.recordMainToolUseId('s1', 'persistent-mon-tool');
    const started = h.runtime.handleEvent('s1', {
      cwd: '/repo',
      currentToolCalls: [{ id: 'persistent-mon-tool', name: 'Monitor', input: { pattern: 'DONE', persistent: true } }],
    }, {
      subtype: 'task_started', task_id: 'persistent-mon-task', tool_use_id: 'persistent-mon-tool',
      session_id: 'native', description: 'persistent progress',
    });
    assert.strictEqual(started.kind, 'monitor-persistent');
    assert.strictEqual(h.runtime.hasLiveBackgroundTasks('s1'), false);
    h.broadcasts.length = 0;
    h.observations.length = 0;
    const result = h.runtime.handleEvent('s1', {}, {
      subtype: 'task_notification', task_id: 'persistent-mon-task', tool_use_id: 'persistent-mon-tool',
      output_file: '/out/persistent-monitor', status: 'completed', summary: 'stream ended',
    });
    assert.strictEqual(result.decision, 'monitor');
    const done = h.broadcasts.find(item => item.event.type === 'monitor_done');
    assert.ok(done, 'persistent Monitor still emits monitor_done for any visible row');
    assert.strictEqual(done.event.output, 'DONE\n');
    assert.strictEqual(h.observations[0].status, 'completed');
    h.clock.advance(100);
    assert.strictEqual(h.notes.length, 1);
    assert.strictEqual(h.injections.length, 1);
    assert.match(h.injections[0].text, /DONE/);
    h.clock.advance(5000);
    assert.strictEqual(h.runtime.hasProcessBackgroundTasks('s1'), false);
  });

  await test('Monitor hooks absorb progress events, deliver the terminal bookend once and respect session ownership', () => {
    const h = makeHarness();
    const state = { cwd: '/repo', currentToolCalls: [{ id: 'tool', name: 'Monitor', input: { persistent: true } }] };
    h.runtime.recordMainToolUseId('s1', 'tool');
    h.runtime.handleEvent('s1', state, { subtype: 'task_started', task_id: 'watch', tool_use_id: 'tool', session_id: 'native', description: 'watch the build' });
    h.clock.advance(25 * 60 * 60 * 1000);
    assert.strictEqual(h.runtime.hasProcessBackgroundTasks('s1'), true, 'even day-long silence cannot kill a live Monitor');
    const event = { subtype: 'monitor_prompt', task_id: 'watch', event_id: 'event-1', output: 'first' };
    assert.strictEqual(h.runtime.handleEvent('s2', {}, event).handled, false);
    assert.strictEqual(h.runtime.handleEvent('s1', {}, { ...event, probe: true }).monitorOwned, true, 'the native self-wake is blocked');
    const progress = h.runtime.handleEvent('s1', {}, event);
    assert.deepStrictEqual([progress.monitorOwned, progress.decision], [true, 'progress']);
    h.runtime.handleEvent('s1', {}, { ...event, event_id: 'event-2', output: 'second' });
    h.clock.advance(100);
    assert.strictEqual(h.injections.length, 0, 'progress stays inside the resident session: no queued 🔇 turn');
    const inTurn = { ...event, event_id: 'event-3', output: 'noise\nthird\n', probe: true };
    assert.strictEqual(h.runtime.handleEvent('s1', { isStreaming: true }, inTurn).handled, false, 'in-turn progress stays native');
    assert.deepStrictEqual(h.broadcasts.filter(b => b.event.type === 'monitor_progress').map(b => b.event.description),
      ['watch the build · first', 'watch the build · second', 'watch the build · third'], 'each event is shown once on the page');
    h.files.set('/out/terminal', 'final');
    const completion = { subtype: 'task_notification', task_id: 'watch', status: 'completed', output_file: '/out/terminal' };
    h.runtime.handleEvent('s1', {}, completion);
    h.runtime.handleEvent('s1', {}, completion);
    h.runtime.handleEvent('s1', {}, { ...event, event_id: 'terminal', status: 'completed' });
    h.clock.advance(100);
    assert.strictEqual(h.injections.length, 1, 'terminal bookend and native hook produce only one delivery');
    assert.match(h.injections[0].text, /final/);
    assert.strictEqual(h.runtime.hasProcessBackgroundTasks('s1'), false);
    h.runtime.stopSession('s1');
    assert.strictEqual(h.runtime.handleEvent('s1', {}, event).handled, false);
  });

  await test('a Monitor that ends during a live turn is left to that turn, with the idle hook as fallback', () => {
    const h = makeHarness();
    const live = { cwd: '/repo', isStreaming: true, currentToolCalls: [{ id: 'tool', name: 'Monitor', input: { persistent: true } }] };
    h.runtime.recordMainToolUseId('s1', 'tool');
    h.runtime.handleEvent('s1', live, { subtype: 'task_started', task_id: 'watch', tool_use_id: 'tool', session_id: 'native' });
    // The model stops its own Monitor with TaskStop mid-turn.
    h.runtime.handleEvent('s1', live, { subtype: 'task_notification', task_id: 'watch', status: 'stopped' });
    const terminal = { subtype: 'monitor_prompt', task_id: 'watch', event_id: 'end', status: 'stopped', output: 'last' };
    assert.strictEqual(h.runtime.handleEvent('s1', live, { ...terminal, probe: true }).handled, false, 'in-turn terminal stays native');
    h.clock.advance(100);
    assert.strictEqual(h.injections.length, 0, 'no 🔇 for what the running turn already knows');
    // Had the CLI not handed it over in-turn, its idle hook reports it once.
    live.isStreaming = false;
    assert.strictEqual(h.runtime.handleEvent('s1', live, terminal).decision, 'inject');
    assert.strictEqual(h.runtime.handleEvent('s1', live, { ...terminal, event_id: 'again' }).decision, 'duplicate');
    live.isStreaming = true;
    assert.strictEqual(h.runtime.handleEvent('s1', live, { ...terminal, probe: true }).monitorOwned, true,
      'a native repeat inside the delivering turn stays blocked');
    h.clock.advance(100);
    assert.strictEqual(h.injections.length, 1);
  });

  await test('a process exit retires and reports active Monitor watches without leaking tails', () => {
    const h = makeHarness();
    h.runtime.handleEvent('s1', { currentToolCalls: [{ id: 'tool', name: 'Monitor', input: { persistent: true } }] },
      { subtype: 'task_started', task_id: 'watch', tool_use_id: 'tool', session_id: 'native' });
    assert.strictEqual(h.runtime.reapSessionShadows('s1'), 1);
    assert.strictEqual(h.runtime.hasProcessBackgroundTasks('s1'), false);
    assert.strictEqual(h.runtime.reapSessionShadows('s1'), 0);
    assert.strictEqual(h.observations.at(-1).status, 'interrupted');
  });

  await test('unconsumed completions coalesce once with output tails and full origin metadata', () => {
    const h = makeHarness({ outputCap: 8 });
    h.files.set('/out/a', 'prefix-OUTPUT-A');
    h.files.set('/out/b', 'prefix-OUTPUT-B');
    h.runtime.recordMainToolUseId('s1', 'tool-a');
    h.runtime.recordMainToolUseId('s1', 'tool-b');
    for (const [task, tool, file] of [['task-a', 'tool-a', '/out/a'], ['task-b', 'tool-b', '/out/b']]) {
      const result = h.runtime.handleEvent('s1', {}, {
        subtype: 'task_notification', task_id: task, tool_use_id: tool,
        output_file: file, description: task, status: 'completed',
      });
      assert.strictEqual(result.decision, 'inject');
    }
    assert.deepStrictEqual(h.notes, ['s1', 's1']);
    assert.strictEqual(h.injections.length, 0, 'fixed window has not flushed yet');
    assert.ok(h.clock.unrefCount >= 1, 'the single wait timer is unrefed');
    h.clock.advance(100);
    assert.strictEqual(h.injections.length, 1);
    assert.deepStrictEqual(h.injections[0].origin, {
      bgTaskIds: ['task-a', 'task-b'],
      bgToolUseIds: ['tool-a', 'tool-b'],
    });
    assert.ok(h.injections[0].text.includes('OUTPUT-A'));
    assert.ok(h.injections[0].text.includes('OUTPUT-B'));
  });

  await test('completion ledger and monitor_done preserve the bounded final result DTO', () => {
    const h = makeHarness({ outputCap: 5 });
    h.files.set('/out/fail', '0123456789');
    h.runtime.recordMainToolUseId('s1', 'main-tool');
    h.runtime.handleEvent('s1', {}, {
      subtype: 'task_notification', task_id: 'failed-task', tool_use_id: 'main-tool',
      output_file: '/out/fail', status: 'failed', summary: 'compile failed',
    });
    const ledger = h.observations[0];
    const done = h.broadcasts.find(item => item.event.type === 'monitor_done').event;
    assert.strictEqual(ledger.status, 'failed');
    assert.strictEqual(ledger.detail.lastOutput, '56789');
    assert.strictEqual(ledger.detail.error, 'compile failed');
    assert.strictEqual(done.output, '56789');
    assert.strictEqual(done.background, true);
  });

  await test('background progress, output files, ledger and wake-up nudges scrub route capabilities', () => {
    const h = makeHarness();
    const capability = 'pr1.c2Vzc2lvbi0x.cHJveHktcm91dGUtc2VjcmV0';
    h.runtime.handleEvent('s1', {}, {
      subtype: 'task_progress', task_id: 'secret-task', status: 'running',
      output: `env ${capability}`,
    });
    h.files.set('/out/secret', `result ${capability}`);
    h.runtime.recordMainToolUseId('s1', 'main-secret-tool');
    const result = h.runtime.handleEvent('s1', {}, {
      subtype: 'task_notification', task_id: 'secret-task',
      tool_use_id: 'main-secret-tool', output_file: '/out/secret', status: 'completed',
    });
    assert.strictEqual(result.decision, 'inject');
    h.clock.advance(100);
    const publicState = JSON.stringify({
      observations: h.observations, broadcasts: h.broadcasts, injections: h.injections,
    });
    assert.doesNotMatch(publicState, /pr1\./);
    assert.match(publicState, /REDACTED_PROVIDER_ROUTE/);
  });

  await test('background_tasks_changed preserves its established DTO', () => {
    const h = makeHarness();
    const tasks = [{ id: 'a', status: 'running' }];
    assert.deepStrictEqual(h.runtime.handleEvent('s1', {}, {
      subtype: 'background_tasks_changed', tasks,
    }), { handled: true });
    assert.deepStrictEqual(h.broadcasts[0], {
      sessionName: 's1', event: { type: 'background_tasks', tasks },
    });
    assert.deepStrictEqual(h.runtime.handleEvent('s1', {}, { subtype: 'unknown' }), { handled: false });
  });

  await test('子任务信息贯穿生命周期、任务记录和重连快照', () => {
    const h = makeHarness();
    h.runtime.handleEvent('s1', { cwd: '/repo', currentToolCalls: [] }, {
      subtype: 'task_started', task_id: 'parent', description: '检查接口',
      subagent_type: 'Plan', run_id: '001', task_type: 'local_agent',
    });
    const metadata = { parent_task_id: 'parent', parent_description: '检查接口',
      subagent_type: 'Explore', run_id: '002', task_type: 'local_agent' };
    h.runtime.handleEvent('s1', { cwd: '/repo', currentToolCalls: [] }, {
      subtype: 'task_started', task_id: 'child', description: '查找接口定义', ...metadata,
    });
    for (const [key, value] of Object.entries(metadata)) {
      assert.strictEqual(h.broadcasts.at(-1).event[key], value);
      assert.strictEqual(h.observations.at(-1).detail[key], value);
    }
    h.runtime.handleEvent('s1', {}, { subtype: 'task_progress', task_id: 'child', description: '已找到定义' });
    const snapshot = h.runtime.listActiveBackgroundTasks('s1').find(task => task.task_id === 'child');
    for (const [key, value] of Object.entries(metadata)) {
      assert.strictEqual(h.broadcasts.at(-1).event[key], value);
      assert.strictEqual(snapshot[key], value);
    }
    h.runtime.handleEvent('s1', null, { subtype: 'task_notification', task_id: 'child', status: 'completed' });
    assert.strictEqual(h.broadcasts.at(-1).event.parent_description, '检查接口');
    assert.strictEqual(h.broadcasts.at(-1).event.run_id, '002');
    assert.ok(!h.runtime.listActiveBackgroundTasks('s1').some(task => task.task_id === 'child'));
  });

  await test('仅快照也能恢复任务信息，父任务晚到仍显示名称，退出后清空', () => {
    const h = makeHarness();
    h.runtime.handleEvent('s1', {}, { subtype: 'background_tasks_changed', tasks: [
      { task_id: 'child', description: '检查实现', parent_task_id: 'parent', subagent_type: 'Explore', run_id: '002' },
      { task_id: 'parent', description: '检查接口', run_id: '001' },
    ] });
    assert.strictEqual(h.broadcasts.at(-1).event.tasks[0].parent_description, '检查接口');
    assert.strictEqual(h.runtime.listActiveBackgroundTasks('s1')[0].subagent_type, 'Explore');
    assert.deepStrictEqual(h.runtime.listActiveBackgroundTasks('s2'), []);
    h.runtime.reapSessionShadows('s1');
    assert.strictEqual(h.broadcasts.at(-1).event.status, 'interrupted');
    assert.deepStrictEqual(h.runtime.listActiveBackgroundTasks('s1'), []);
  });

  await test('恢复任务忽略旧运行的迟到事件，允许新运行先到进度', () => {
    const h = makeHarness();
    const state = { cwd: '/repo', currentToolCalls: [] };
    for (const run of ['001', '002']) h.runtime.handleEvent('s1', state, {
      subtype: 'task_started', task_id: 'child', run_id: run, description: '检查实现',
    });
    const before = h.broadcasts.length;
    for (const subtype of ['task_started', 'task_progress', 'task_updated', 'task_notification']) {
      assert.strictEqual(h.runtime.handleEvent('s1', state, {
        subtype, task_id: 'child', run_id: '001', status: 'completed',
      }).decision, 'stale-run');
    }
    assert.strictEqual(h.broadcasts.length, before);
    assert.strictEqual(h.runtime.listActiveBackgroundTasks('s1')[0].run_id, '002');
    h.runtime.handleEvent('s1', state, {
      subtype: 'task_progress', task_id: 'child', run_id: '003', description: '继续检查',
    });
    assert.strictEqual(h.broadcasts.at(-1).event.run_id, '003');
    h.runtime.stopSession('s1');
    h.runtime.handleEvent('s1', state, { subtype: 'task_started', task_id: 'child', description: '旧版任务' });
    assert.strictEqual(h.broadcasts.at(-1).event.run_id, undefined);
  });

  await test('十进制 run_id 按数值比较：10 晚于 9 被接受，9 晚于 10 被拒绝，非数字仍按字符串', () => {
    const h = makeHarness();
    const state = { cwd: '/repo', currentToolCalls: [] };
    h.runtime.handleEvent('s1', state, {
      subtype: 'task_started', task_id: 't', run_id: '9', description: 'run9',
    });
    // 数值比较："10" 晚于 "9"，迟到的 "10" 应被接受。
    h.runtime.handleEvent('s1', state, {
      subtype: 'task_progress', task_id: 't', run_id: '10', description: 'run10',
    });
    assert.strictEqual(h.runtime.listActiveBackgroundTasks('s1')[0].run_id, '10');
    assert.strictEqual(h.runtime.listActiveBackgroundTasks('s1')[0].description, 'run10');
    // 数值比较："9" 早于 "10"，迟到的 "9" 被判定为旧运行。
    assert.strictEqual(h.runtime.handleEvent('s1', state, {
      subtype: 'task_progress', task_id: 't', run_id: '9', description: 'stale',
    }).decision, 'stale-run');
    assert.strictEqual(h.runtime.listActiveBackgroundTasks('s1')[0].run_id, '10');
    assert.strictEqual(h.runtime.listActiveBackgroundTasks('s1')[0].description, 'run10');
    // 非数字 run_id 保持旧字符串比较："x-10" < "x-9"，故被拒绝。
    const h2 = makeHarness();
    h2.runtime.handleEvent('s1', state, { subtype: 'task_started', task_id: 't', run_id: 'x-9' });
    assert.strictEqual(h2.runtime.handleEvent('s1', state, {
      subtype: 'task_progress', task_id: 't', run_id: 'x-10',
    }).decision, 'stale-run');
    assert.strictEqual(h2.runtime.listActiveBackgroundTasks('s1')[0].run_id, 'x-9');
  });

  await test('stopSession and stopAll kill tails, cancel coalescing, and clear dedup ledgers', () => {
    const h = makeHarness();
    function start(sessionName, taskId, toolId) {
      h.runtime.handleEvent(sessionName, {
        cwd: '/repo', currentToolCalls: [{ id: toolId, name: 'Bash', input: { run_in_background: true } }],
      }, { subtype: 'task_started', task_id: taskId, tool_use_id: toolId, session_id: 'native' });
    }
    start('s1', 'tail-1', 'tool-1');
    start('s2', 'tail-2', 'tool-2');
    h.runtime.recordMainToolUseId('s1', 'done-tool');
    h.runtime.handleEvent('s1', {}, {
      subtype: 'task_notification', task_id: 'done', tool_use_id: 'done-tool', status: 'completed',
    });
    h.runtime.markTaskOutputAwaiting('s1', { block: true, task_id: 'old-await' });
    assert.strictEqual(h.runtime.stopSession('s1'), 1);
    assert.strictEqual(h.runtime.stopAll(), 1);
    h.clock.advance(100);
    assert.strictEqual(h.injections.length, 0, 'shutdown canceled the buffered completion');

    // If the awaiting ledger leaked across stopSession this would suppress.
    const result = h.runtime.handleEvent('s1', {}, {
      subtype: 'task_notification', task_id: 'old-await', status: 'completed',
    });
    assert.strictEqual(result.decision, 'inject');
    h.clock.advance(100);
    assert.strictEqual(h.injections.length, 1);
  });

  await test('long sync Bash keeps its sync classification past the dedup TTL', () => {
    const h = makeHarness();
    h.runtime.handleEvent('s1', {
      cwd: '/repo',
      currentToolCalls: [{ id: 'fg-long', name: 'Bash', input: { command: 'sleep 320', timeout: 600000 } }],
    }, { subtype: 'task_started', task_id: 'long-sync', tool_use_id: 'fg-long', session_id: 'native' });
    h.clock.advance(10 * 60 * 1000);
    const result = h.runtime.handleEvent('s1', { cwd: '/repo', currentToolCalls: [] }, {
      subtype: 'task_notification', task_id: 'long-sync', tool_use_id: 'fg-long', status: 'completed',
    });
    assert.strictEqual(result.decision, 'sync-bash');
    h.clock.advance(100);
    assert.strictEqual(h.notes.length, 0);
    assert.strictEqual(h.injections.length, 0, 'a ten-minute sync command must not inject a silent nudge');
  });

  await test('completion whose tool result the turn already consumed is suppressed as turn-result', () => {
    const h = makeHarness();
    h.runtime.recordMainToolUseId('s1', 'done-tool');
    const result = h.runtime.handleEvent('s1', {
      cwd: '/repo',
      currentToolCalls: [{ id: 'done-tool', name: 'Bash', input: { command: 'make build' }, result: 'ok', is_error: false }],
    }, { subtype: 'task_notification', task_id: 'late-notice', tool_use_id: 'done-tool', status: 'completed' });
    assert.strictEqual(result.decision, 'turn-result');
    h.clock.advance(100);
    assert.strictEqual(h.notes.length, 0);
    assert.strictEqual(h.injections.length, 0);
  });

  await test('run_in_background completion is suppressed when its origin turn already consumed the tool result', () => {
    const h = makeHarness();
    h.runtime.recordMainToolUseId('s1', 'bg-tool');
    const state = {
      cwd: '/repo',
      isStreaming: true,
      _activeTurn: { turnId: 'turn-bg' },
      currentToolCalls: [{
        id: 'bg-tool', name: 'Bash',
        input: { command: 'npm test', run_in_background: true },
        result: 'Command running in background with ID: bg-task.',
      }],
    };
    h.runtime.handleEvent('s1', state, {
      subtype: 'task_started', task_id: 'bg-task', tool_use_id: 'bg-tool', session_id: 'native',
    });
    const result = h.runtime.handleEvent('s1', state, {
      subtype: 'task_notification', task_id: 'bg-task', tool_use_id: 'bg-tool', status: 'completed',
    });
    assert.strictEqual(result.decision, 'turn-result');
    h.clock.advance(100);
    assert.strictEqual(h.injections.length, 0, 'same-turn completion must not create a redundant wake-up');
    assert.strictEqual(h.observations[0].detail.originTurnId, 'turn-bg');
    assert.strictEqual(h.observations[1].detail.originTurnId, 'turn-bg');
  });

  await test('run_in_background completion after its origin turn still injects a wake-up', () => {
    const h = makeHarness();
    h.runtime.recordMainToolUseId('s1', 'bg-tool');
    const originState = {
      cwd: '/repo', isStreaming: true, _activeTurn: { turnId: 'turn-bg' },
      currentToolCalls: [{
        id: 'bg-tool', name: 'Bash', input: { run_in_background: true },
        result: 'Command running in background with ID: bg-task.',
      }],
    };
    h.runtime.handleEvent('s1', originState, {
      subtype: 'task_started', task_id: 'bg-task', tool_use_id: 'bg-tool', session_id: 'native',
    });
    const result = h.runtime.handleEvent('s1', {
      ...originState, isStreaming: false,
    }, {
      subtype: 'task_notification', task_id: 'bg-task', tool_use_id: 'bg-tool', status: 'completed',
    });
    assert.strictEqual(result.decision, 'inject');
    h.clock.advance(100);
    assert.strictEqual(h.injections.length, 1, 'post-turn completion must still wake the session');
  });

  for (const tool of [
    { name: 'Bash', result: 'Command running in background with ID: bg-task.' },
    { name: 'Agent', result: 'Async agent launched successfully.' },
  ]) await test(`background ${tool.name} finishing in a newer live turn is left to that turn, idle hook as fallback`, () => {
    const h = makeHarness();
    h.runtime.recordMainToolUseId('s1', 'bg-tool');
    const originState = {
      cwd: '/repo', isStreaming: true, _activeTurn: { turnId: 'turn-old' },
      currentToolCalls: [{ id: 'bg-tool', name: tool.name, input: { run_in_background: true }, result: tool.result }],
    };
    h.runtime.handleEvent('s1', originState, {
      subtype: 'task_started', task_id: 'bg-task', tool_use_id: 'bg-tool', session_id: 'native',
    });
    const newer = { ...originState, _activeTurn: { turnId: 'turn-new' } };
    const completion = { subtype: 'task_notification', task_id: 'bg-task', tool_use_id: 'bg-tool', status: 'completed' };
    const prompt = { subtype: 'monitor_prompt', task_id: 'bg-task', tool_use_id: 'bg-tool', status: 'completed', summary: 'done' };
    // The launch stub is not the result: after the launching turn it never counts as consumed.
    const after = h.runtime.handleEvent('s1', { ...originState, isStreaming: false, _activeTurn: null }, completion);
    assert.strictEqual(after.decision, 'inject');
    const h2 = makeHarness();
    h2.runtime.recordMainToolUseId('s1', 'bg-tool');
    h2.runtime.handleEvent('s1', originState, { subtype: 'task_started', task_id: 'bg-task', tool_use_id: 'bg-tool', session_id: 'native' });
    assert.strictEqual(h2.runtime.handleEvent('s1', newer, completion).decision, 'live-turn');
    assert.strictEqual(h2.runtime.handleEvent('s1', newer, { ...prompt, probe: true }).handled, false);
    h2.clock.advance(100);
    assert.strictEqual(h2.injections.length, 0, 'the live turn receives it natively');
    // The turn ended before the CLI attached it: its idle hook reports it once.
    const idle = { ...newer, isStreaming: false };
    assert.strictEqual(h2.runtime.handleEvent('s1', idle, { ...prompt, probe: true }).monitorOwned, true);
    assert.strictEqual(h2.runtime.handleEvent('s1', idle, prompt).decision, 'inject');
    assert.strictEqual(h2.runtime.handleEvent('s1', idle, prompt).decision, 'duplicate');
    h2.clock.advance(100);
    assert.strictEqual(h2.injections.length, 1);
  });

  await test('TaskOutput awaiting mark still expires on the short dedup TTL', () => {
    const h = makeHarness();
    h.runtime.markTaskOutputAwaiting('s1', { block: true, task_id: 'stale-pull' });
    h.clock.advance(5 * 60 * 1000 + 1);
    const result = h.runtime.handleEvent('s1', {}, {
      subtype: 'task_notification', task_id: 'stale-pull', status: 'completed',
    });
    assert.strictEqual(result.decision, 'inject');
  });

  await test('a native notification for a main-thread background task never doubles the host delivery', () => {
    const bgState = turnId => ({ cwd: '/repo', isStreaming: false, _activeTurn: turnId ? { turnId } : null,
      currentToolCalls: [{ id: 'bg-tool', name: 'Bash', input: { command: 'sleep 8', run_in_background: true } }] });
    const prompt = { subtype: 'monitor_prompt', task_id: 'bg', tool_use_id: 'bg-tool', status: 'completed',
      summary: 'Background command completed', output_file: '/out/bg' };
    const completion = { subtype: 'task_notification', task_id: 'bg', tool_use_id: 'bg-tool', status: 'completed', output_file: '/out/bg' };

    // Completion first (the order a resident CLI emits): host queues, hook swallows the native query.
    let h = makeHarness();
    h.files.set('/out/bg', 'BGDONE');
    h.runtime.recordMainToolUseId('s1', 'bg-tool');
    h.runtime.handleEvent('s1', bgState('turn-1'), { subtype: 'task_started', task_id: 'bg', tool_use_id: 'bg-tool', session_id: 'native' });
    assert.strictEqual(h.runtime.handleEvent('s1', bgState(), completion).decision, 'inject');
    assert.strictEqual(h.runtime.handleEvent('s1', bgState(), { ...prompt, probe: true }).monitorOwned, true);
    assert.strictEqual(h.runtime.handleEvent('s1', bgState(), prompt).decision, 'duplicate');
    h.clock.advance(100);
    assert.strictEqual(h.injections.length, 1);
    assert.match(h.injections[0].text, /BGDONE/);

    // Hook first: the host delivers from the hook and the later bookend does not repeat it.
    h = makeHarness();
    h.files.set('/out/bg', 'BGDONE');
    h.runtime.recordMainToolUseId('s1', 'bg-tool');
    h.runtime.handleEvent('s1', bgState('turn-1'), { subtype: 'task_started', task_id: 'bg', tool_use_id: 'bg-tool', session_id: 'native' });
    assert.strictEqual(h.runtime.handleEvent('s1', bgState(), prompt).decision, 'inject');
    assert.strictEqual(h.runtime.handleEvent('s1', bgState(), completion).decision, 'native-prompt');
    h.clock.advance(100);
    assert.strictEqual(h.injections.length, 1);
    assert.match(h.injections[0].text, /BGDONE/);

    // The originating turn is still streaming: the CLI hands the result over in-turn.
    h = makeHarness();
    h.runtime.recordMainToolUseId('s1', 'bg-tool');
    h.runtime.handleEvent('s1', bgState('turn-1'), { subtype: 'task_started', task_id: 'bg', tool_use_id: 'bg-tool', session_id: 'native' });
    const live = { ...bgState('turn-1'), isStreaming: true };
    assert.strictEqual(h.runtime.handleEvent('s1', live, { ...prompt, probe: true }).handled, false);

    // Tasks the host never saw started (sub-agent side chains, other sessions) pass through.
    assert.strictEqual(h.runtime.handleEvent('s1', bgState(), { ...prompt, task_id: 'unknown', probe: true }).handled, false);
    assert.strictEqual(h.runtime.handleEvent('s2', bgState(), { ...prompt, probe: true }).handled, false);
  });

  await test('a background Agent reports its description and final text, never transcript records', () => {
    const transcript = [
      { isSidechain: true, type: 'user', message: { role: 'user', content: 'research it' } },
      { isSidechain: true, type: 'assistant', message: { content: [{ type: 'tool_use', name: 'Read' }] } },
      { isSidechain: true, type: 'assistant', message: { content: [{ type: 'text', text: 'FINAL REPORT' }] } },
    ].map(entry => JSON.stringify(entry)).join('\n');
    const agentState = { cwd: '/repo', isStreaming: false, _activeTurn: { turnId: 'turn-1' },
      currentToolCalls: [{ id: 'ag-tool', name: 'Agent', input: { run_in_background: true } }] };
    const start = { subtype: 'task_started', task_id: 'ag', tool_use_id: 'ag-tool', session_id: 'native',
      description: 'Research data layout' };
    for (const viaHook of [false, true]) {
      const h = makeHarness();
      h.files.set('/out/ag', transcript);
      h.runtime.recordMainToolUseId('s1', 'ag-tool');
      h.runtime.handleEvent('s1', agentState, start);
      const result = h.runtime.handleEvent('s1', { ...agentState, _activeTurn: null }, viaHook
        ? { subtype: 'monitor_prompt', task_id: 'ag', tool_use_id: 'ag-tool', status: 'completed',
          summary: 'Agent "Research data layout" finished', result: 'FINAL REPORT', output_file: '/out/ag' }
        : { subtype: 'task_notification', task_id: 'ag', tool_use_id: 'ag-tool', status: 'completed',
          summary: 'FINAL REPORT', output_file: '/out/ag' });
      assert.strictEqual(result.decision, 'inject');
      h.clock.advance(100);
      assert.strictEqual(h.injections.length, 1);
      assert.match(h.injections[0].text, /后台任务（Research data layout）/);
      assert.match(h.injections[0].text, /\nFINAL REPORT/);
      assert.doesNotMatch(h.injections[0].text, /isSidechain|tool_use/);
    }
    // The stream event can beat the transcript's last record; a long report
    // keeps its opening instead of a mid-word tail.
    const unfinished = transcript.split('\n').slice(0, 2).join('\n');
    const long = `REPORT_HEAD ${'detail '.repeat(3000)}`;
    for (const viaHook of [false, true]) {
      const h = makeHarness();
      h.files.set('/out/ag', unfinished);
      h.runtime.recordMainToolUseId('s1', 'ag-tool');
      h.runtime.handleEvent('s1', agentState, start);
      h.runtime.handleEvent('s1', { ...agentState, _activeTurn: null }, viaHook
        ? { subtype: 'monitor_prompt', task_id: 'ag', tool_use_id: 'ag-tool', status: 'completed',
          summary: 'Agent "Research data layout" finished', result: long, output_file: '/out/ag' }
        : { subtype: 'task_notification', task_id: 'ag', tool_use_id: 'ag-tool', status: 'completed',
          summary: long, output_file: '/out/ag' });
      h.clock.advance(100);
      assert.strictEqual(h.injections.length, 1);
      assert.match(h.injections[0].text, /\nREPORT_HEAD detail[\s\S]*…（报告已截断）/);
    }
  });

  await test('insert-now drops pending completions and leaves a one-shot note for the next turn', () => {
    const h = makeHarness();
    const state = { cwd: '/repo', _activeTurn: { turnId: 'turn-1' },
      currentToolCalls: [
        { id: 'a-tool', name: 'Bash', input: { command: 'sleep 60', run_in_background: true } },
        { id: 'b-tool', name: 'Bash', input: { command: 'sleep 1', run_in_background: true } },
      ] };
    h.runtime.recordMainToolUseId('s1', 'a-tool');
    h.runtime.recordMainToolUseId('s1', 'b-tool');
    h.runtime.handleEvent('s1', state, { subtype: 'task_started', task_id: 'a', tool_use_id: 'a-tool', description: 'long build', session_id: 'native' });
    h.runtime.handleEvent('s1', state, { subtype: 'task_started', task_id: 'b', tool_use_id: 'b-tool', session_id: 'native' });
    h.runtime.handleEvent('s1', { ...state, _activeTurn: null }, { subtype: 'task_notification', task_id: 'b', tool_use_id: 'b-tool', status: 'completed' });
    assert.strictEqual(h.runtime.stopForInsert('s1'), 1);
    h.clock.advance(100);
    assert.strictEqual(h.injections.length, 0, 'a buffered completion must not wake the session behind the inserted turn');
    assert.strictEqual(h.runtime.handleEvent('s1', {}, { subtype: 'monitor_prompt', task_id: 'a', status: 'killed' }).decision, 'duplicate');
    const note = h.runtime.takeStoppedNote('s1');
    assert.match(note, /a: long build/);
    assert.strictEqual(h.runtime.takeStoppedNote('s1'), '');
    assert.strictEqual(h.runtime.stopForInsert('idle'), 0);
    assert.strictEqual(h.runtime.takeStoppedNote('idle'), '');
  });

  await test('control-channel task output replaces the file-read snippet before the nudge flushes', async () => {
    const fetched = [];
    const h = makeHarness({
      fetchTaskOutput: async (sessionName, taskId) => {
        fetched.push({ sessionName, taskId });
        return { output: `AUTHORITATIVE ${taskId} TAIL`, total_bytes: 9001, truncated: true };
      },
    });
    const state = { cwd: '/repo', currentToolCalls: [{ id: 'bg-tool', name: 'Bash', input: { command: 'build', run_in_background: true } }] };
    h.runtime.recordMainToolUseId('s1', 'bg-tool');
    h.runtime.handleEvent('s1', state, { subtype: 'task_started', task_id: 'bg-1', tool_use_id: 'bg-tool', session_id: 'native', description: 'long build' });
    const decision = h.runtime.handleEvent('s1', { ...state, _activeTurn: null },
      { subtype: 'task_notification', task_id: 'bg-1', tool_use_id: 'bg-tool', status: 'completed' });
    assert.strictEqual(decision.decision, 'inject');
    // The file read missed (no output file): fallback snippet is empty.
    assert.strictEqual(h.broadcasts.find(b => b.event.type === 'monitor_done').event.output, '');
    await new Promise(resolve => setImmediate(resolve));
    assert.deepStrictEqual(fetched, [{ sessionName: 's1', taskId: 'bg-1' }]);
    h.clock.advance(100);
    assert.strictEqual(h.injections.length, 1);
    assert.match(h.injections[0].text, /前面输出过长已截断/);
    assert.match(h.injections[0].text, /AUTHORITATIVE bg-1 TAIL/);
  });

  await test('control-channel fetch that misses keeps the file-read snippet, and a task-provided result skips the fetch', async () => {
    const fetched = [];
    const fetch = async (sessionName, taskId) => { fetched.push(taskId); return null; };
    const withFiles = makeHarness({ fetchTaskOutput: fetch });
    withFiles.files.set('/private/tmp/claude-501/-real-repo/native/tasks/file-1.output', 'FILE FALLBACK\n');
    const state = { cwd: '/repo', currentToolCalls: [{ id: 'f-tool', name: 'Bash', input: { command: 'x', run_in_background: true } }] };
    withFiles.runtime.recordMainToolUseId('s1', 'f-tool');
    withFiles.runtime.handleEvent('s1', state, { subtype: 'task_started', task_id: 'file-1', tool_use_id: 'f-tool', session_id: 'native', description: 'file backed' });
    withFiles.runtime.handleEvent('s1', { ...state, _activeTurn: null },
      { subtype: 'task_notification', task_id: 'file-1', tool_use_id: 'f-tool', status: 'completed', session_id: 'native' });
    await new Promise(resolve => setImmediate(resolve));
    withFiles.clock.advance(100);
    assert.deepStrictEqual(fetched, ['file-1']);
    assert.match(withFiles.injections[0].text, /FILE FALLBACK/);

    // The notification's own result text is authoritative: no control roundtrip.
    const withResult = makeHarness({ fetchTaskOutput: fetch });
    const resultState = { cwd: '/repo', currentToolCalls: [{ id: 'r-tool', name: 'Bash', input: { command: 'y', run_in_background: true } }] };
    withResult.runtime.recordMainToolUseId('s2', 'r-tool');
    withResult.runtime.handleEvent('s2', resultState, { subtype: 'task_started', task_id: 'res-1', tool_use_id: 'r-tool', session_id: 'native', description: 'self reported' });
    withResult.runtime.handleEvent('s2', { ...resultState, _activeTurn: null },
      { subtype: 'task_notification', task_id: 'res-1', tool_use_id: 'r-tool', status: 'completed', result: 'TASK RESULT TEXT' });
    await new Promise(resolve => setImmediate(resolve));
    withResult.clock.advance(100);
    assert.deepStrictEqual(fetched, ['file-1'], 'a task-provided result must not trigger a control fetch');
    assert.match(withResult.injections[0].text, /TASK RESULT TEXT/);
  });

  await test('insert-now asks the resident query to stop each active task by id first', async () => {
    const stopped = [];
    const h = makeHarness({
      stopTask: async (sessionName, taskId) => { stopped.push({ sessionName, taskId }); return true; },
    });
    const state = { cwd: '/repo', currentToolCalls: [
      { id: 'a-tool', name: 'Bash', input: { command: 'sleep 60', run_in_background: true } },
      { id: 'b-tool', name: 'Bash', input: { command: 'sleep 1', run_in_background: true } },
    ] };
    h.runtime.recordMainToolUseId('s1', 'a-tool');
    h.runtime.recordMainToolUseId('s1', 'b-tool');
    h.runtime.handleEvent('s1', state, { subtype: 'task_started', task_id: 'a', tool_use_id: 'a-tool', session_id: 'native', description: 'long build' });
    h.runtime.handleEvent('s1', state, { subtype: 'task_started', task_id: 'b', tool_use_id: 'b-tool', session_id: 'native', description: 'short build' });
    assert.strictEqual(h.runtime.stopForInsert('s1'), 2);
    await new Promise(resolve => setImmediate(resolve));
    assert.deepStrictEqual(stopped, [
      { sessionName: 's1', taskId: 'a' },
      { sessionName: 's1', taskId: 'b' },
    ]);
  });

  await test('Codex 子任务参与存活、重连快照和退出收尾，完成不注入重复结果', () => {
    const h = makeHarness();
    const state = { cwd: '/repo', currentToolCalls: [] };
    const event = { subtype: 'codex_task_started', task_id: 'codex-agent:a', description: '检查代码', kind: 'agent' };
    h.runtime.handleEvent('s1', state, event);
    assert.strictEqual(h.runtime.hasProcessBackgroundTasks('s1'), true);
    assert.strictEqual(h.runtime.listActiveBackgroundTasks('s1')[0].description, '检查代码');
    assert.strictEqual(h.runtime.listActiveBackgroundTasks('s2').length, 0);
    h.runtime.handleEvent('s1', state, { ...event, subtype: 'codex_task_done', status: 'completed' });
    assert.strictEqual(h.runtime.hasLiveBackgroundTasks('s1'), false);
    h.clock.advance(100);
    assert.strictEqual(h.injections.length, 0);
    h.runtime.handleEvent('s1', state, event);
    assert.strictEqual(h.runtime.reapSessionShadows('s1'), 1);
    assert.strictEqual(h.broadcasts.filter(b => b.event.type === 'monitor_done').at(-1).event.status, 'interrupted');
    assert.strictEqual(h.runtime.reapSessionShadows('s1'), 0);
    assert.strictEqual(h.runtime.hasProcessBackgroundTasks('s1'), false);
  });

  // ── Durable replay suppression ──────────────────────────────────────────────
  // The Claude Code CLI re-reads the previous transcript on every start; a
  // background agent that died without a completion record (provider 409,
  // killed process) never gets one, so the CLI re-emits its
  // `task_notification` / `status: stopped` for as long as the session lives.
  // The guards that existed before could not see it: the dedup window is
  // minutes while the gap is hours, and a replay has no preceding
  // `task_started` to leave an `owned.delivered` flag behind.
  function stoppedReplay(taskId) {
    return {
      type: 'system',
      subtype: 'task_notification',
      task_id: taskId,
      status: 'stopped',
      summary: `Background agent "${taskId}" didn't finish before the previous session ended`,
    };
  }

  await test('a replayed stopped notification injects once and is then already-settled', () => {
    const file = path.join(fs.mkdtempSync(path.join(os.tmpdir(), 'mcc-nudge-')), 'background-nudges.json');
    const h = makeHarness({ settledNudgeFile: file });
    const first = h.runtime.handleEvent('s1', {}, stoppedReplay('a55bb899'));
    assert.deepStrictEqual(first, { handled: true, decision: 'inject' });
    h.clock.advance(200);
    assert.strictEqual(h.injections.length, 1, 'the user must learn the agent did not finish');
    assert.match(h.injections[0].text, /a55bb899/);

    // Every later start replays the same notification.
    for (let attempt = 0; attempt < 3; attempt += 1) {
      const again = h.runtime.handleEvent('s1', {}, stoppedReplay('a55bb899'));
      assert.deepStrictEqual(again, { handled: true, decision: 'already-settled' });
    }
    h.clock.advance(5000);
    assert.strictEqual(h.injections.length, 1, 'no replay may reach the session FIFO again');
  });

  await test('replay suppression survives a restart through the durable file', () => {
    const file = path.join(fs.mkdtempSync(path.join(os.tmpdir(), 'mcc-nudge-')), 'background-nudges.json');
    const before = makeHarness({ settledNudgeFile: file });
    before.runtime.handleEvent('s1', {}, stoppedReplay('a7e730ac'));
    before.clock.advance(200);
    assert.strictEqual(before.injections.length, 1);
    assert.ok(fs.existsSync(file), 'the delivered set must be published, not kept in memory');

    // This is the restart: a brand-new owner over the same file, which is
    // exactly when the CLI replays the notification.
    const after = makeHarness({ settledNudgeFile: file });
    const replay = after.runtime.handleEvent('s1', {}, stoppedReplay('a7e730ac'));
    assert.deepStrictEqual(replay, { handled: true, decision: 'already-settled' });
    after.clock.advance(5000);
    assert.strictEqual(after.injections.length, 0, 'a restart must not re-open the nudge');

    // A different task in the same session is unaffected.
    const other = after.runtime.handleEvent('s1', {}, stoppedReplay('other-task'));
    assert.deepStrictEqual(other, { handled: true, decision: 'inject' });
  });

  await test('a genuine re-run of the same task id nudges again', () => {
    const file = path.join(fs.mkdtempSync(path.join(os.tmpdir(), 'mcc-nudge-')), 'background-nudges.json');
    const h = makeHarness({ settledNudgeFile: file });
    h.runtime.handleEvent('s1', {}, stoppedReplay('reused'));
    h.clock.advance(200);
    assert.strictEqual(h.injections.length, 1);
    assert.deepStrictEqual(h.runtime.handleEvent('s1', {}, stoppedReplay('reused')),
      { handled: true, decision: 'already-settled' });

    // `task_started` under the same id means a new run, which owns its ending.
    h.runtime.handleEvent('s1', { cwd: '/repo', currentToolCalls: [] }, {
      type: 'system', subtype: 'task_started', task_id: 'reused', description: 'second run',
    });
    const second = h.runtime.handleEvent('s1', {}, stoppedReplay('reused'));
    assert.deepStrictEqual(second, { handled: true, decision: 'inject' });
    h.clock.advance(200);
    assert.strictEqual(h.injections.length, 2, 'the re-run reports its own ending');
  });

  await test('the gate is keyed by session and task together', () => {
    const file = path.join(fs.mkdtempSync(path.join(os.tmpdir(), 'mcc-nudge-')), 'background-nudges.json');
    const h = makeHarness({ settledNudgeFile: file });
    h.runtime.handleEvent('s1', {}, stoppedReplay('shared'));
    // Another session that happens to use the same task id still gets told.
    assert.deepStrictEqual(h.runtime.handleEvent('s2', {}, stoppedReplay('shared')),
      { handled: true, decision: 'inject' });
  });

  await test('the production host gets the data-root ledger without wiring it', () => {
    // server.js names no file (it is under a line/byte ratchet), so the default
    // resolved here IS the production wiring. If this breaks, every restart
    // replays its stopped notifications again.
    const dataDir = fs.mkdtempSync(path.join(os.tmpdir(), 'mcc-nudge-root-'));
    const previous = process.env.MULTICC_DATA_DIR;
    process.env.MULTICC_DATA_DIR = dataDir;
    try {
      const { runtime, clock, injections } = makeHarness({ settledNudgeFile: undefined });
      runtime.handleEvent('s1', {}, stoppedReplay('defaulted'));
      clock.advance(200);
      assert.strictEqual(injections.length, 1);
      const expected = path.join(dataDir, 'background-nudges.json');
      assert.ok(fs.existsSync(expected), `the ledger must land in the data root (${expected})`);
      assert.deepStrictEqual(runtime.handleEvent('s1', {}, stoppedReplay('defaulted')),
        { handled: true, decision: 'already-settled' });
    } finally {
      if (previous === undefined) delete process.env.MULTICC_DATA_DIR;
      else process.env.MULTICC_DATA_DIR = previous;
    }
  });

  await test('an unwritable nudge ledger degrades to process-local suppression', () => {
    // A read-only data dir must not cost the gate: the set stays authoritative
    // in memory and the failure is reported once.
    const h = makeHarness({ settledNudgeFile: '/proc/mcc-nudge-denied/background-nudges.json' });
    assert.deepStrictEqual(h.runtime.handleEvent('s1', {}, stoppedReplay('denied')),
      { handled: true, decision: 'inject' });
    assert.deepStrictEqual(h.runtime.handleEvent('s1', {}, stoppedReplay('denied')),
      { handled: true, decision: 'already-settled' });
    assert.ok(h.logs.some(entry => /nudge ledger save failed/.test(entry.message)),
      'the lost durability must be visible in the log');
  });

  console.log(`\n${passed} background-task runtime tests passed`);
})().catch(error => {
  console.error(error.stack || error);
  process.exitCode = 1;
});

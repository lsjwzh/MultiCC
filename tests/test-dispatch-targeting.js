'use strict';

// Golden tests for the extracted dispatch targeting module
// (native/addon/src/dispatch_targeting.rs). Fakes the session registry / chat map / effort
// normalizer so the sibling-listing filter, the hint string, and the two
// context-prompt variants (plain vs ultracode) are pinned without a live host.

const test = require('node:test');
const assert = require('node:assert/strict');
const { createDispatchTargeting } = require('../src/native/binding').dispatchTargeting;

test('bound title resolver follows the current board and empty fallbacks', () => {
  const { hostBoundTaskTitle } = require('../src/native/binding').getNative();
  let runtime;
  const title = hostBoundTaskTitle(() => runtime);
  assert.equal(title('t'), '');
  const board = { tasks: { t: { title: 'Current' } } };
  runtime = { getBoard() { return board; } };
  assert.equal(title('t'), 'Current');
  assert.equal(title('missing'), '');
  board.tasks.t.title = '';
  assert.equal(title('t'), '');
});

function makeFactory(records, chatSessions, effort = () => 'normal', isTargetBusy = () => false, boundTaskTitleFor = null) {
  return createDispatchTargeting({
    records: new Map(records.map(r => [r.id, r])),
    chatSessions: new Map(Object.entries(chatSessions || {})),
    normalizeEffort: effort,
    isTargetBusy,
    ...(boundTaskTitleFor ? { boundTaskTitleFor } : {}),
  });
}

const BASE = [
  { id: 'me', dirId: 'd1', type: 'chat', effort: 'high' },
  { id: 'sib-a', dirId: 'd1', type: 'chat', label: 'Worker A', cli: 'claude', kind: 'chat' },
  { id: 'sib-b', dirId: 'd1', type: 'codex', label: '', cli: 'codex', kind: 'terminal' },
  {
    id: 'sib-b-gw-chat', dirId: 'd1', type: null, label: 'sib-b (gw)',
    cli: 'codex', kind: 'chat', ephemeral: true, gatewayFor: 'sib-b',
  },
  { id: 'other-dir', dirId: 'd2', type: 'chat', label: 'Elsewhere' },
  {
    id: 'task-slot', dirId: 'd1', type: 'worker', kind: 'chat',
    label: 'Internal Task Slot', taskExecutionSlot: true,
  },
  { id: 'aux', dirId: 'd1', type: 'aux' },
  { id: 'gw', dirId: 'd1', type: 'gateway' },
];

test('dispatchableSessionsFor lists same-dir non-system peers, excluding self', () => {
  const t = makeFactory(BASE, {});
  const ids = t.dispatchableSessionsFor('me').map(s => s.id).sort();
  assert.deepEqual(ids, ['sib-a', 'sib-b']);
});

test('excludes aux/gateway and other-directory sessions', () => {
  const t = makeFactory(BASE, {});
  const ids = t.dispatchableSessionsFor('me').map(s => s.id);
  assert.ok(!ids.includes('aux'));
  assert.ok(!ids.includes('gw'));
  assert.ok(!ids.includes('other-dir'));
  assert.ok(!ids.includes('sib-b-gw-chat'), 'terminal execution gateways are not a second worker choice');
  assert.ok(!ids.includes('task-slot'), 'headless TaskRun slots are never ordinary dispatch targets');
});

test('maps label/cli/kind with defaults and derives active from the chat session', () => {
  const t = makeFactory(BASE, {
    'sib-a': { clients: { size: 2 }, isStreaming: false },   // active via clients
    'sib-b': { clients: { size: 0 }, isStreaming: true },    // active via streaming
  });
  const list = t.dispatchableSessionsFor('me');
  const a = list.find(s => s.id === 'sib-a');
  const b = list.find(s => s.id === 'sib-b');
  assert.deepEqual(a, { id: 'sib-a', label: 'Worker A', cli: 'claude', kind: 'chat', active: true });
  assert.equal(b.active, true);
  assert.equal(b.label, '');        // empty label preserved
  assert.equal(b.cli, 'codex');
});

test('a session with no chat entry is inactive', () => {
  const t = makeFactory(BASE, {});   // no chat sessions
  assert.equal(t.dispatchableSessionsFor('me').every(s => s.active === false), true);
});

test('returns empty for an unknown session or one without a dirId', () => {
  const t = makeFactory(BASE, {});
  assert.deepEqual(t.dispatchableSessionsFor('nope'), []);
  const t2 = makeFactory([{ id: 'x', type: 'chat' }], {});
  assert.deepEqual(t2.dispatchableSessionsFor('x'), []);
});

test('caps the target list at 30 peers', () => {
  const many = [{ id: 'me', dirId: 'd1', type: 'chat' }];
  for (let i = 0; i < 40; i++) many.push({ id: `p${i}`, dirId: 'd1', type: 'chat' });
  const t = makeFactory(many, {});
  assert.equal(t.dispatchableSessionsFor('me').length, 30);
});

test('dispatchTargetHintFor renders the target list or a no-target message', () => {
  const t = makeFactory(BASE, {});
  assert.match(t.dispatchTargetHintFor('me'), /Available target sessions: \[/);
  assert.doesNotMatch(t.dispatchTargetHintFor('me'), /task-slot|Internal Task Slot/);
  const alone = makeFactory([{ id: 'solo', dirId: 'd9', type: 'chat' }], {});
  assert.equal(alone.dispatchTargetHintFor('solo'), 'No dispatchable target session in the current directory');
});

test('buildDispatchContextPrompt is empty for non-commander sessions and when there are no targets', () => {
  // no peers → empty
  const solo = makeFactory([{ id: 'solo', dirId: 'd9', type: 'chat' }], {});
  assert.equal(solo.buildDispatchContextPrompt('solo'), '');
  // non-commander with peers → empty (only commander gets the prompt)
  const nonCmd = makeFactory(
    [{ id: 'me', dirId: 'd1', type: 'chat' },
     { id: 'sib', dirId: 'd1', type: 'chat' }], {});
  assert.equal(nonCmd.buildDispatchContextPrompt('me'), '');
});

// ── Commander role (type='commander') ───────────────────────────────────────
// Commander is the only session type that receives the dispatch context prompt
// (target list + routing instructions). Ordinary sessions use MCP router tools.
const COMMANDER_BASE = [
  { id: 'cmd', dirId: 'd1', type: 'commander' },
  { id: 'w-a', dirId: 'd1', type: 'chat', label: 'W A', cli: 'claude', kind: 'chat' },
  { id: 'w-b', dirId: 'd2', type: 'chat', label: 'W B', cli: 'codex', kind: 'chat' },   // other fleet
  { id: 'cmd2', dirId: 'd2', type: 'commander' },                                 // another fleet's commander
  { id: 'aux', dirId: 'd1', type: 'aux' },
];

test('commander (real-LLM dispatcher) sees same-dir workers, not commanders/aux/self', () => {
  const t = makeFactory(COMMANDER_BASE, {});
  const ids = t.dispatchableSessionsFor('cmd').map(s => s.id).sort();
  assert.deepEqual(ids, ['w-a']);   // same-dir worker only; not w-b (d2), not cmd2/aux/self
});

test('commander routing reads pending input from the supplied owner, including empty and unavailable results', () => {
  const records = new Map([
    ['cmd', { id: 'cmd', dirId: 'd1', type: 'commander' }],
    ['worker', { id: 'worker', dirId: 'd1', type: 'chat', taskState: {
      classifyState: 'D', pendingUserInput: { requestId: 'stale', resolved: false },
    } }],
  ]);
  let pending = null;
  const target = createDispatchTargeting({ records, chatSessions: new Map(), normalizeEffort: () => 'normal',
    isTargetBusy: () => false, pendingUserInput: () => pending });
  assert.equal(target.dispatchableSessionsFor('cmd')[0].routingState, 'ready');
  pending = { requestId: 'current', resolved: false };
  assert.equal(target.dispatchableSessionsFor('cmd')[0].routingState, 'waiting_user');
  pending = undefined;
  assert.equal(target.dispatchableSessionsFor('cmd')[0].routingState, 'ready');
  const unavailable = Object.assign(new Error('owner unavailable'), { code: 'SESSION_WORK_OWNER_UNAVAILABLE' });
  const failing = createDispatchTargeting({ records, chatSessions: new Map(), normalizeEffort: () => 'normal',
    isTargetBusy: () => false, pendingUserInput: () => { throw unavailable; } });
  assert.throws(() => failing.dispatchableSessionsFor('cmd'), error => error === unavailable);
});

test('commander sees bounded roles and deduplicated recent task evidence', () => {
  const records = [
    { id: 'cmd', dirId: 'd1', type: 'commander' },
    {
      id: 'backend', dirId: 'd1', type: 'worker', kind: 'chat',
      label: '后端工程师',
      rolePrompt: '# 角色：后端与安全\n负责 API、数据和鉴权。token=top-secret /private/repo/server.js',
      taskState: {
        goal: '当前 API 修复',
        phase: 'implementing',
        classifyState: 'running',
        classifyHistory: [
          { goal: '旧 UI 任务', phase: 'done', state: 'completed' },
          { goal: '修复 OAuth 回调', phase: 'done', state: 'completed' },
          { goal: '修复OAuth回调', phase: 'verifying', state: 'completed' },
          { goal: '当前 API 修复', phase: 'planning', state: 'waiting' },
        ],
      },
    },
  ];
  const t = makeFactory(records, {
    backend: { clients: { size: 1 }, isStreaming: false },
  }, () => 'normal', sessionId => sessionId === 'backend');
  const [target] = t.dispatchableSessionsFor('cmd');
  assert.equal(target.load, 'running');
  assert.equal(target.routingState, 'unknown');
  assert.match(target.role, /后端与安全/);
  assert.doesNotMatch(target.role, /top-secret|private\/repo/);
  assert.deepEqual(target.recentTasks, [
    { task: '当前 API 修复', phase: 'implementing', state: 'running' },
    { task: '修复OAuth回调', phase: 'verifying', state: 'completed' },
    { task: '旧 UI 任务', phase: 'done', state: 'completed' },
  ]);
});

test('commander keeps current task first and deduplicates by canonical taskId', () => {
  const records = [
    { id: 'cmd', dirId: 'd1', type: 'commander' },
    {
      id: 'worker', dirId: 'd1', type: 'worker', kind: 'chat',
      taskState: {
        taskId: 'tsk-current', goal: '当前任务新名称', phase: 'implementing', classifyState: 'P',
        taskIdentityPending: true,
        classifyHistory: [
          { taskId: 'tsk-old-1', goal: '更早任务', state: 'D' },
          { taskId: 'tsk-same-a', goal: '同名任务', state: 'D' },
          { taskId: 'tsk-same-b', goal: '同名任务', state: 'W' },
          { taskId: 'tsk-current', goal: '当前任务旧名称', state: 'W' },
        ],
      },
    },
  ];
  const [target] = makeFactory(records, {}).dispatchableSessionsFor('cmd');
  assert.equal(target.recentTasks.length, 4, 'current survives a full history cap');
  assert.match(target.recentTasks[0].task, /当前任务新名称$/);
  assert.equal(target.recentTasks[0].attribution, 'classifying');
  assert.equal(target.recentTasks.some(item => item.task.endsWith('当前任务旧名称')), false,
    'same taskId rename has one row');
  assert.equal(target.recentTasks.filter(item => item.task.endsWith('同名任务')).length, 2,
    'same-name tasks with distinct ids remain distinct');
  assert.notEqual(target.recentTasks[1].task.slice(0, 5), target.recentTasks[2].task.slice(0, 5));
});

test('commander load uses the canonical host busy predicate, not browser or streaming activity', () => {
  const records = [
    { id: 'cmd', dirId: 'd1', type: 'commander' },
    { id: 'leased', dirId: 'd1', type: 'worker', kind: 'chat' },
    { id: 'stream-flag-only', dirId: 'd1', type: 'worker', kind: 'chat' },
  ];
  const t = makeFactory(records, {
    leased: { clients: { size: 0 }, isStreaming: false },
    'stream-flag-only': { clients: { size: 1 }, isStreaming: true },
  }, () => 'normal', sessionId => sessionId === 'leased');
  const targets = t.dispatchableSessionsFor('cmd');
  const leased = targets.find(target => target.id === 'leased');
  const streamFlagOnly = targets.find(target => target.id === 'stream-flag-only');
  assert.equal(leased.load, 'running');
  assert.equal(leased.active, true);
  assert.equal(streamFlagOnly.load, 'available');
  assert.equal(streamFlagOnly.active, false);
});

test('a normal session never sees a commander peer as a dispatch target', () => {
  const recs = [
    { id: 'me', dirId: 'd1', type: 'chat' },
    { id: 'cmd', dirId: 'd1', type: 'commander' },
    { id: 'peer', dirId: 'd1', type: 'chat' },
  ];
  const t = makeFactory(recs, {});
  const ids = t.dispatchableSessionsFor('me').map(s => s.id);
  assert.ok(!ids.includes('cmd'));
  assert.deepEqual(ids, ['peer']);
});

test('a normal session stays in-directory', () => {
  const t = makeFactory(COMMANDER_BASE.concat({ id: 'me', dirId: 'd1', type: 'chat' }), {});
  const ids = t.dispatchableSessionsFor('me').map(s => s.id).sort();
  assert.deepEqual(ids, ['w-a']);   // only same-dir worker; not w-b (d2), not any commander
});

test('commander gets the dispatch prompt', () => {
  const t = makeFactory(COMMANDER_BASE, {});
  const p = t.buildDispatchContextPrompt('cmd');
  assert.match(p, /\[MultiCC Commander routing\]/);
  assert.match(p, /route-first|not strictly route-only|dispatched with route_task|first decide/);
  assert.match(p, /route_task/);
  assert.match(p, /prefer reusing/);
  assert.match(p, /role \(stable responsibility summary\)/);
  assert.match(p, /recentTasks/);
  assert.match(p, /context continuity/);
  assert.match(p, /load="running"/);
  assert.match(p, /routingState="waiting_user"/);
  assert.match(p, /prefer it when its load="available"/);
  assert.match(p, /related session has load="running".*prefer another load="available"/);
  assert.match(p, /every qualified session is busy.*FIFO/);
  assert.match(p, /explicitly named by the user must be chosen as-is, never redirected/);
  assert.match(p, /waiting_user.*background.*error/);
  assert.match(p, /goal, known facts, constraints.*acceptance criteria/);
  assert.match(p, /never a full conversation or secrets/);
  assert.doesNotMatch(p, /不要仅因最相关会话正在运行就改投/);
  assert.match(p, /list order carries no priority/);
  assert.match(p, /must not guess responsibilities from the id, CLI name, or recent activity time/);
  assert.match(p, /user's own words name/);
  assert.match(p, /dispatch_status/);
  assert.match(p, /timeout, terminated stream/);
  assert.match(p, /session\.active\/streaming/);
  assert.match(p, /\/api\/sessions\/:id\/dispatches/);
  assert.doesNotMatch(p, /<<route target=/);
  assert.doesNotMatch(p, /\[MultiCC Ultracode workflow\]/);
  assert.match(p, /Available target sessions: \[/);
});

test('commander sees waiting-user workflow state as a soft routing signal', () => {
  const records = [
    { id: 'cmd', dirId: 'd1', type: 'commander' },
    {
      id: 'waiting-worker',
      dirId: 'd1',
      type: 'worker',
      kind: 'chat',
      taskState: {
        classifyState: 'W',
        pendingUserInput: {
          resolved: false,
          question: 'sensitive question must not leak',
          options: ['secret choice'],
        },
      },
    },
    {
      id: 'available-worker',
      dirId: 'd1',
      type: 'worker',
      kind: 'chat',
      taskState: {
        classifyState: 'D',
        queueDepth: 0,
      },
    },
  ];
  const t = makeFactory(records, {
    'waiting-worker': { clients: { size: 1 }, isStreaming: false },
  });
  const waiting = t.dispatchableSessionsFor('cmd')
    .find(target => target.id === 'waiting-worker');
  const available = t.dispatchableSessionsFor('cmd')
    .find(target => target.id === 'available-worker');
  assert.equal(waiting.load, 'available');
  assert.equal(waiting.routingState, 'waiting_user');
  assert.equal(available.load, 'available');
  assert.equal(available.routingState, 'ready');
  assert.doesNotMatch(JSON.stringify(waiting), /sensitive question|secret choice/);
});

test('commander with ultracode stays on route-first route_task surface', () => {
  const records = COMMANDER_BASE.map(record => (
    record.id === 'cmd' ? { ...record, effort: 'ultracode' } : record
  ));
  const t = makeFactory(records, {}, () => 'ultracode');
  const p = t.buildDispatchContextPrompt('cmd');
  assert.match(p, /\[MultiCC Commander routing\]/);
  assert.match(p, /has Ultracode capability/);
  assert.match(p, /may be done in the current session/);
  assert.match(p, /route_task/);
  assert.match(p, /cross-session dispatch still uses only the MCP tools route_task \/ dispatch_master/);
  assert.doesNotMatch(p, /\[MultiCC Ultracode workflow\]/);
  assert.doesNotMatch(p, /Task\/Agent\/Workflow/);
  assert.doesNotMatch(p, /<<dispatch target=/);
  assert.match(p, /\[MultiCC Commander routing end\]/);
});

test('commander target surface lists only same-dir workers', () => {
  const recs = [
    { id: 'cmd', dirId: 'd1', type: 'commander' },
    { id: 'w', dirId: 'd1', type: 'chat', kind: 'chat' },
    { id: 'other', dirId: 'd2', type: 'chat', kind: 'chat' },   // other dir → excluded
  ];
  const t = makeFactory(recs, {});
  const ids = t.dispatchableSessionsFor('cmd').map(s => s.id);
  assert.deepEqual(ids, ['w']);
});

test('commander target surface caps at 30 same-dir sessions', () => {
  const many = [{ id: 'cmd', dirId: 'd1', type: 'commander' }];
  for (let i = 0; i < 140; i++) many.push({ id: `p${i}`, dirId: 'd1', type: 'chat' });
  const t = makeFactory(many, {});
  assert.equal(t.dispatchableSessionsFor('cmd').length, 30);
});

test('createDispatchTargeting validates its deps', () => {
  assert.throws(() => createDispatchTargeting({}), /records must be/);
  assert.throws(() => createDispatchTargeting({ records: new Map() }), /chatSessions must be/);
  assert.throws(() => createDispatchTargeting({ records: new Map(), chatSessions: new Map() }), /normalizeEffort/);
  assert.throws(() => createDispatchTargeting({
    records: new Map(), chatSessions: new Map(), normalizeEffort: () => 'normal',
  }), /isTargetBusy/);
  assert.throws(() => createDispatchTargeting({
    records: new Map(), chatSessions: new Map(), normalizeEffort: () => 'normal',
    isTargetBusy: () => false, boundTaskTitleFor: 'not-a-function',
  }), /boundTaskTitleFor/);
});

// ── Task-bound sessions (hidden task-board workers) ──────────────────────────

const TASK_BOUND_BASE = () => ([
  { id: 'me', dirId: 'd1', type: 'chat' },
  { id: 'plain', dirId: 'd1', type: 'chat', label: 'Plain worker', kind: 'chat' },
  {
    id: 'bound-worker', dirId: 'd1', type: 'worker', kind: 'chat',
    label: '任务 · App UI 适配', taskBoundTaskId: '#A1N3',
  },
  {
    id: 'empty-marker', dirId: 'd1', type: 'worker', kind: 'chat',
    label: '任务 · ', taskBoundTaskId: '',
  },
]);

test('task-bound candidates carry taskBoundTaskId; unbound candidates carry nothing', () => {
  const t = makeFactory(TASK_BOUND_BASE(), {});
  const list = t.dispatchableSessionsFor('me');
  const bound = list.find(s => s.id === 'bound-worker');
  const plain = list.find(s => s.id === 'plain');
  const emptyMarker = list.find(s => s.id === 'empty-marker');
  assert.equal(bound.taskBoundTaskId, '#A1N3');
  assert.equal('boundTaskTitle' in bound, false, 'no title dep → id only');
  assert.equal('taskBoundTaskId' in plain, false);
  assert.equal('taskBoundTaskId' in emptyMarker, false, 'empty-string marker is treated as unbound');
  // The hint payload (ordinary sessions' gateway prompt) sees the same field.
  assert.match(t.dispatchTargetHintFor('me'), /"taskBoundTaskId":"#A1N3"/);
});

test('boundTaskTitleFor enriches bound candidates with a sanitized title', () => {
  const t = makeFactory(TASK_BOUND_BASE(), {}, () => 'normal', () => false,
    id => (id === '#A1N3' ? '  App UI 适配 /private/repo/server.js ' : ''));
  const bound = t.dispatchableSessionsFor('me').find(s => s.id === 'bound-worker');
  assert.equal(bound.taskBoundTaskId, '#A1N3');
  assert.match(bound.boundTaskTitle, /^App UI 适配/);
  assert.doesNotMatch(bound.boundTaskTitle, /private\/repo/);
});

test('commander routing prompt states the task-bound rule', () => {
  const records = [
    { id: 'cmd', dirId: 'd1', type: 'commander' },
    {
      id: 'bound-worker', dirId: 'd1', type: 'worker', kind: 'chat',
      label: '任务 · App UI 适配', taskBoundTaskId: '#A1N3',
    },
    { id: 'plain', dirId: 'd1', type: 'chat', label: 'Plain', kind: 'chat' },
  ];
  const t = makeFactory(records, {}, () => 'normal', () => false,
    () => 'App UI 适配');
  const p = t.buildDispatchContextPrompt('cmd');
  assert.match(p, /A candidate with taskBoundTaskId is a task-bound session/);
  assert.match(p, /choose it only when the new task is a follow-up of its bound task/);
  assert.match(p, /unrelated tasks always go to sessions without that field/);
  assert.match(p, /explicitly names a task-bound session, choose it/);
  assert.match(p, /state in the dispatch message that it is a task-bound session/);
  // The candidate JSON in the same prompt carries the marker + title.
  assert.match(p, /"taskBoundTaskId":"#A1N3"/);
  assert.match(p, /"boundTaskTitle":"App UI 适配"/);
});

// The frozen source is intentionally independent of dispatchTargeting. Keep
// these differential cases in this existing, registered npm test entry.
const nativeTargeting = require('../src/native/binding').dispatchTargeting;
const frozenTargeting = require('./helpers/legacy-dispatch-targeting');

test('native public helpers match frozen Unicode, identity and pending-input behavior', () => {
  const samples = [undefined, null, false, '', [], {},
    { label: '  label\ntext ' },
    { rolePrompt: '界'.repeat(319) + '😀 tail' },
    { agent: { role: 'API\n owner', description: 'token=hidden /private/repo/x', name: '后台', label: 'team' } },
    { taskState: { goal: 'Ａ B', taskId: 'one', taskIdentityPending: true,
      phase: 'phase'.repeat(20), classifyState: 'P', classifyHistory: [
        { goal: 'old name', taskId: 'one' }, { goal: 'AB', taskId: 'two' },
        { goal: 'ab' }, { goal: 'Ａ B' }, null, { goal: '😀'.repeat(90), state: 'W' },
      ] } },
    ...['W', 'P', 'C', 'B', 'E', 'D', 'unknown'].map(classifyState => ({ taskState: { classifyState } })),
  ];
  for (const record of samples) {
    assert.deepEqual(nativeTargeting.roleSummaryFor(record), frozenTargeting.roleSummaryFor(record));
    assert.deepEqual(nativeTargeting.recentTasksFor(record), frozenTargeting.recentTasksFor(record));
    for (const pending of [undefined, null, false, {}, { resolved: true }, { resolved: 1 }]) {
      assert.deepEqual(nativeTargeting.routingStateFor(record, pending), frozenTargeting.routingStateFor(record, pending));
    }
  }
});

test('native factory matches frozen prompts, live state, filter passes and callback order', () => {
  function scenario(api, commander, ultra) {
    const trace = [];
    const raw = [{ id: 'source', dirId: 'd', type: commander ? 'commander' : 'worker', effort: ultra ? 'ultracode' : 'normal' },
      ...Array.from({ length: 36 }, (_, i) => ({ id: `w${i}`, dirId: 'd', kind: 'chat',
        taskBoundTaskId: i === 1 ? 'bound' : '', rolePrompt: `worker ${i}`, taskState: { goal: `task ${i}`, classifyState: 'D' } })),
      { id: 'system', dirId: 'd', type: 'gateway' }, { id: 'other', dirId: 'else' }];
    const records = new Map(raw.map(r => [r.id, new Proxy(r, { get(target, key) {
      trace.push(`${target.id}.${String(key)}`); return target[key];
    } })]));
    let pending;
    const callbacks = name => function(id) {
      assert.equal(this, undefined, 'injected callbacks retain plain-call receiver');
      trace.push(`${name}:${id}`);
      return name === 'busy' ? id === 'w2' : name === 'title' ? ' bound title ' : pending;
    };
    const deps = { records, chatSessions: new Map([['w0', { clients: { size: 0 }, isStreaming: undefined }]]),
      normalizeEffort: () => 'normal', isTargetBusy: callbacks('busy'), boundTaskTitleFor: callbacks('title'), pendingUserInput: callbacks('pending') };
    const runtime = api.createDispatchTargeting(deps);
    deps.isTargetBusy = () => { throw new Error('factory must capture dependency'); };
    const values = [runtime.dispatchableSessionsFor('source'), runtime.dispatchTargetHintFor('source'), runtime.buildDispatchContextPrompt('source')];
    pending = { resolved: false, question: 'never expose this' };
    values.push(runtime.dispatchableSessionsFor('source'));
    records.delete('w0');
    values.push(runtime.dispatchTargetHintFor('source'));
    return { values, trace };
  }
  for (const commander of [false, true]) for (const ultra of [false, true]) {
    assert.deepEqual(scenario(nativeTargeting, commander, ultra), scenario(frozenTargeting, commander, ultra));
  }
});

test('native targeting preserves synchronous callback failures and remains usable afterwards', () => {
  for (const api of [nativeTargeting, frozenTargeting]) {
    const failure = new Error('owner failure');
    let fail = true;
    const runtime = api.createDispatchTargeting({
      records: new Map([['cmd', { id: 'cmd', dirId: 'd', type: 'commander' }], ['w', { id: 'w', dirId: 'd' }]]),
      chatSessions: new Map(), normalizeEffort: () => 'normal',
      isTargetBusy: () => { if (fail) throw failure; return false; },
    });
    assert.throws(() => runtime.buildDispatchContextPrompt('cmd'), error => error === failure);
    fail = false;
    assert.equal(runtime.dispatchableSessionsFor('cmd')[0].load, 'available');
    assert.equal(typeof runtime.buildDispatchContextPrompt('cmd'), 'string');
  }
});

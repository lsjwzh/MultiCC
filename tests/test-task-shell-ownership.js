'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { execFileSync } = require('node:child_process');
const { fixture } = require('./helpers/task-shell');
const { createTaskShellRuntime } = require('../src/native/binding').taskOrchestration.runtime;
const { fakeApp, mountHost } = require('./helpers/task-shell-host');
const { createShellWorkspaceHost, sharedWorkspace } = require('../src/native/binding').taskShellPorts.workspace;
const { verifySnapshot } = require('../src/native/binding').taskShellContext;
const { createTaskShellHost } = require('../src/native/binding').taskShellHost;

test('host passes the supervisor answer origin into its durable task-shell receipt', async t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-shell-supervisor-answer-'));
  const record = { id: 'source', kind: 'chat', cli: 'codex', dirId: 'd1', taskState: { classifyState: 'W' } };
  const deliveries = [];
  const host = createTaskShellHost({
    file: path.join(dir, 'shell.sqlite'), records: new Map([[record.id, record]]),
    getChatState: () => ({ isStreaming: false }), loadHistory: () => [],
    getWorkHost: () => ({ isRunActive: () => false, getRunState: () => 'waiting' }),
    getScheduler: () => ({ status: async () => ({ state: 'idle', classifyState: 'W', active: null, queued: [] }) }),
    getTaskBoard: () => ({ registerShellTask: () => ({ ok: true }), getBoard: () => ({ tasks: {} }) }),
    deliver: async (id, text, options) => { deliveries.push({ id, text, options }); return { ok: true }; },
  });
  t.after(() => { host.close(); fs.rmSync(dir, { recursive: true, force: true }); });
  const shell = host.open(record.id);
  record.taskState.pendingUserInput = {
    taskId: shell.currentTaskId, turnId: 'question-turn', requestId: 'question-id', resolved: false,
  };
  const sent = await host.sendFromSession(record.id, '🔇[无人值守 Unattended] yes', {
    clientMsgId: 'supervisor-answer', userInputRequestId: 'question-id', unattendedSystem: true, system: true,
  });
  assert.equal(sent.ok, true);
  assert.equal(deliveries.length, 1);
  assert.equal(deliveries[0].options.userInputRequestId, 'question-id');
  assert.equal(deliveries[0].options.unattendedSystem, true);
  assert.equal(deliveries[0].options.unattendedRecovery, true);
});

test('queued successors cannot cancel an ended turn; live turns and pending questions retain exact controls', async t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-shell-control-'));
  const record = { id: 'source', kind: 'chat', cli: 'codex', dirId: 'd1',
    taskState: { userInputSignalTurnId: 'old-turn', goal: '恢复完整聊天能力', phase: 'verifying',
      classifyState: 'W', classifyUpdatedAt: 123,
      classifyHistory: [{ at: 120, taskId: 'task-a', goal: '恢复完整聊天能力', phase: 'implementing', state: 'C', evidence: 'continue' }] } };
  const live = { isStreaming: false, _activeTurn: { turnId: 'old-turn' } };
  const cancellations = [];
  const host = createTaskShellHost({
    file: path.join(dir, 'shell.sqlite'), records: new Map([[record.id, record]]),
    getChatState: () => live, loadHistory: () => [],
    getWorkHost: () => ({ isRunActive: () => false, getRunState: () => 'queued',
      cancelActiveTurn: id => { cancellations.push(id); return { ok: true }; } }),
    getScheduler: () => ({ status: async () => ({ state: 'queued', classifyState: 'W', updatedAt: 124,
      active: { entryId: 'active-private', deliveryId: 'must-not-leak', workKind: 'message', startedAt: 100 },
      queued: [{ entryId: 'fifo-1', position: 1, state: 'pending', text: '排队消息', priority: false }] }) }),
    recentEvents: () => [{ ts: 125, type: 'tool_result', sessionId: 'source', detail: { name: 'Read', ok: true } },
      { ts: 126, type: 'other', sessionId: 'another', detail: 'hidden' }],
    getTaskBoard: () => ({ registerShellTask: () => ({ ok: true }), getBoard: () => ({ tasks: {} }) }),
  });
  t.after(() => { host.close(); fs.rmSync(dir, { recursive: true, force: true }); });
  const shell = host.open(record.id);
  const projected = (await host.taskEntry(shell.currentTaskId)).execution;
  assert.equal(projected.turnId, null);
  assert.deepEqual(projected.queue.queued.map(item => [item.entryId, item.position, item.text]), [['fifo-1', 1, '排队消息']]);
  assert.equal(projected.queue.active.deliveryId, undefined, 'private scheduler delivery identity stays server-side');
  // 2a20600f added goalState to the task-state seed (validated, null when unset);
  // this record carries none, so the projection pins the explicit null. The
  // apiError/cancelledAt pair mirrors the WS task_state contract
  // (multicc_core::chat_task_state_frame) so a reopened read-only page can repaint
  // the API-error bar and say 已取消 for user-stopped turns.
  assert.deepEqual(projected.classify, { state: 'W', goal: '恢复完整聊天能力', phase: 'verifying', updatedAt: 123, goalState: null,
    apiError: null, cancelledAt: null,
    history: [{ at: 120, taskId: 'task-a', goal: '恢复完整聊天能力', phase: 'implementing', state: 'C', error: false, evidence: 'continue' }] });
  assert.deepEqual(projected.events, [{ ts: 125, type: 'tool_result', detail: '{"name":"Read","ok":true}' }]);
  await assert.rejects(host.sendClientInput(record.id, {
    type: 'cancel', clientMsgId: 'stale', turnId: 'old-turn',
  }), { code: 'stale_control' });
  assert.deepEqual(cancellations, []);
  Object.assign(live, { isStreaming: true, _activeTurn: { turnId: 'new-turn' } });
  assert.equal((await host.taskEntry(shell.currentTaskId)).execution.turnId, 'new-turn');
  await host.sendClientInput(record.id, { type: 'cancel', clientMsgId: 'current', turnId: 'new-turn' });
  assert.deepEqual(cancellations, [record.id]);
  live.isStreaming = false;
  record.taskState.pendingUserInput = { turnId: 'question-turn', requestId: 'question', resolved: false };
  assert.equal((await host.taskEntry(shell.currentTaskId)).execution.turnId, 'question-turn');
  record.taskState.pendingUserInput.resolved = true;
  assert.equal((await host.taskEntry(shell.currentTaskId)).execution.turnId, null);
});

test('task shell projects and adopts the current question from the injected owner', async t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-shell-owned-question-'));
  const record = { id: 'source', kind: 'chat', dirId: 'd1', taskState: {
    classifyState: 'W', pendingUserInput: { taskId: 'stale', turnId: 'old', resolved: false },
  } };
  let question = { taskId: 'owned-task', turnId: 'owned-turn', requestId: 'q', resolved: false };
  const host = createTaskShellHost({ file: path.join(dir, 'shell.sqlite'), records: new Map([[record.id, record]]),
    pendingUserInput: () => question, getChatState: () => ({ isStreaming: false }), loadHistory: () => [],
    getWorkHost: () => ({ isRunActive: () => false, getRunState: () => 'waiting' }),
    getScheduler: () => ({ status: async () => ({ state: 'idle', classifyState: 'W', active: null, queued: [] }) }),
    getTaskBoard: () => ({ registerShellTask: () => ({ ok: true }), getBoard: () => ({ tasks: {} }) }),
  });
  t.after(() => { host.close(); fs.rmSync(dir, { recursive: true, force: true }); });
  const shell = host.open(record.id);
  assert.equal(shell.currentTaskId, 'owned-task');
  assert.equal((await host.taskEntry('owned-task')).execution.turnId, 'owned-turn');
  question = null;
  assert.equal((await host.taskEntry('owned-task')).execution.turnId, null);
});

const input = (id, more = {}) => ({ text: id, clientMsgId: id, ...more });
test('legacy transcript fork gets an independent task while source ownership and copied history stay intact', async t => {
  const f = fixture(t);
  const original = f.runtime.adopt(f.a.id, 'a');
  const history = [{ id: 'fork', role: 'system', forkedFrom: { sessionId: 'a', atMessageId: 'answer' } },
    { id: 'answer', role: 'assistant', content: 'copied context', taskId: original.id }];
  f.histories.set('b', history);
  const before = structuredClone(history);
  const branch = f.runtime.adopt(f.b.id, 'b');
  assert.notEqual(branch.id, original.id);
  assert.equal(f.runtime.chatScope(f.b.id).activeSessionId, 'b');
  assert.equal(f.runtime.stateTarget('b').taskId, branch.id);
  assert.equal(f.runtime.view(f.a.id).currentTaskId, original.id);
  assert.equal(f.store.get('task', original.id).sessionId, 'a');
  assert.deepEqual(f.histories.get('b'), before);
  const restarted = createTaskShellRuntime(f.ports);
  assert.equal(restarted.adopt(f.b.id, 'b').id, branch.id);
  const delivery = await restarted.send(f.b.id, input('continue-fork'));
  assert.equal(delivery.taskId, branch.id);
  assert.equal(delivery.sessionId, 'b');
  assert.equal(f.creations.length, 0);
});

test('adoption separates inherited and foreign indexed hints from authoritative live bindings', t => {
  const f = fixture(t, { getTask: id => id === 'board-source' ? { id, chatSessionId: 'a' } : null });
  f.histories.set('b', [{ taskId: 'board-source', role: 'assistant', content: 'copied' }]);
  assert.notEqual(f.runtime.adopt(f.b.id, 'b').id, 'board-source');
  f.histories.set('a', [{ taskId: 'unregistered-source', inherited: true, role: 'assistant', content: 'copied' }]);
  const original = f.runtime.adopt(f.a.id, 'a');
  assert.notEqual(original.id, 'unregistered-source');
  f.records.set('bound', { id: 'bound', kind: 'chat', dirId: 'd1', taskBoundTaskId: original.id });
  const boundShell = f.runtime.open('bound');
  assert.throws(() => f.runtime.adopt(boundShell.id, 'bound'), { code: 'task_identity_mismatch' }, 'an explicit conflicting binding must not silently acquire a new identity');
});

test('late delivery cannot undo an explicit newer task or redirect its followup', async t => {
  let release, started;
  const entered = new Promise(resolve => { started = resolve; });
  const gate = new Promise(resolve => { release = resolve; });
  const f = fixture(t, { send: async (_id, text) => { if (text === 'old') { started(); await gate; } return { ok: true }; } });
  f.runtime.adopt(f.a.id, 'a');
  const old = f.runtime.send(f.a.id, input('old')); await entered;
  const next = await f.runtime.send(f.a.id, input('new', { newTask: true }));
  release(); await old;
  assert.equal(f.runtime.view(f.a.id).currentTaskId, next.taskId);
  assert.equal((await f.runtime.send(f.a.id, input('continue'))).sessionId, next.sessionId);
});

test('stale browser focus and stale cursor version cannot reserve work', async t => {
  const f = fixture(t); const owner = f.runtime.adopt(f.a.id, 'a');
  const first = await f.runtime.send(f.a.id, input('first'));
  const version = f.runtime.view(f.a.id).cursorVersion;
  f.runtime.settleAttribution('a', first.receiptId, { taskId: 'tsk_next' });
  const count = f.store.list('receipt').length;
  await assert.rejects(f.runtime.send(f.a.id, input('stale', { taskId: owner.id })), { code: 'stale_shell_cursor' });
  await assert.rejects(f.runtime.send(f.a.id, input('old-version', { expectedCursorVersion: version })), { code: 'stale_shell_cursor' });
  await assert.rejects(f.runtime.send(f.a.id, input('invalid-version', { expectedCursorVersion: 'invalid' })), { code: 'stale_shell_cursor' });
  assert.equal(f.store.list('receipt').length, count);
  assert.equal(f.runtime.view(f.a.id).currentTaskId, 'tsk_next');
});

test('reservation rechecks the cursor after reading execution state asynchronously', async t => {
  let unlock, started;
  const entered = new Promise(resolve => { started = resolve; });
  const gate = new Promise(resolve => { unlock = resolve; });
  const f = fixture(t, {
    unifiedAdmission: true,
    async getExecution(id) {
      if (id === 'a') { started(); await gate; }
      return { busy: false };
    },
  });
  const original = f.runtime.adopt(f.a.id, 'a');
  const pending = f.runtime.send(f.a.id, input('old-target'));
  await entered;
  let next;
  try { next = await f.runtime.send(f.a.id, input('new-target', { newTask: true })); }
  finally { unlock(); }
  await assert.rejects(pending, { code: 'stale_shell_cursor' });
  assert.equal(f.runtime.view(f.a.id).currentTaskId, next.taskId);
  assert.equal(f.store.get('claim', original.id), null);
  assert.deepEqual(f.store.list('receipt').map(row => row.id), [next.receiptId]);
});

test('board reads do not move the cursor; all execution controls reject conversation tasks', async t => {
  const f = fixture(t); const task = f.runtime.adopt(f.a.id, 'a');
  f.histories.set('a', [{ id: 'u', taskId: task.id, role: 'user', content: 'original' }]);
  const cursor = f.runtime.view(f.a.id).currentTaskId;
  const { ok, fail } = mountHost(fakeApp(), { getRuntime: () => f.runtime });
  const entry = await ok({ op: 'task-entry', taskId: task.id });
  assert.equal(entry.readOnly, true); assert.equal(entry.messages.length, 1);
  for (const intent of ['work', 'answer', 'steer', 'cancel']) {
    const error = await fail({ op: 'task-message', taskId: task.id, body: input(intent, { intent }) });
    assert.equal(error.status, 409); assert.equal(error.code, 'task_board_read_only');
  }
  assert.equal(f.runtime.view(f.a.id).currentTaskId, cursor); assert.equal(f.sends.length, 0);
});

test('manual fork is durable, idempotent, independent and preserves the original task', async t => {
  let captures = 0;
  const f = fixture(t, { captureForkBaseline: async () => { captures++; return { commit: 'a'.repeat(40) }; } });
  const task = f.runtime.adopt(f.a.id, 'a');
  f.histories.set('a', [{ id: 'u', taskId: task.id, role: 'user', content: 'do it' }, { id: 'a', taskId: task.id, role: 'assistant', content: 'saved', partial: true }]);
  const [a, b] = await Promise.all([f.runtime.forkTask(task.id, input('fork')), f.runtime.forkTask(task.id, input('fork'))]);
  assert.deepEqual(a, b); assert.equal(captures, 1); assert.equal(f.creations.length, 1); assert.equal(f.sends.length, 0);
  assert.notEqual(a.taskId, task.id); assert.notEqual(a.shellId, f.a.id);
  assert.equal(f.runtime.taskAccess(task.id).readOnly, true); assert.equal(f.runtime.taskAccess(a.taskId).readOnly, false);
  assert.equal(f.runtime.view(f.a.id).currentTaskId, task.id);
  await assert.rejects(f.runtime.resolveTask(a.shellId, { taskId: 'tsk_wrong' }), { code: 'standalone_task_identity_locked' });
  const forked = f.store.get('task', a.taskId), snapshot = f.store.get('snapshot', forked.snapshotIds[0]);
  assert.equal(forked.forkedFromTaskId, task.id); assert.equal(verifySnapshot(snapshot, snapshot.hash), true);
  assert.equal(snapshot.messages.at(-1).partial, true);
  const restarted = createTaskShellRuntime(f.ports);
  assert.deepEqual(await restarted.forkTask(task.id, input('fork')), a);
  const sent = await restarted.sendExplicit(a.shellId, input('continue'), { taskId: a.taskId });
  assert.equal(sent.taskId, a.taskId); assert.equal(f.sends.at(-1).opts.taskShellAutoClassify, false);
  assert.throws(() => restarted.assertBoardWritable(task.id), { code: 'task_board_read_only' });
  assert.equal(restarted.remove(f.a.id).archived, true);
  assert.equal(restarted.taskAccess(task.id).ownerShellId, f.a.id);
});

test('fork inherits the employee SOP and custom roles, and can explicitly become a free task', async t => {
  const f = fixture(t, { captureForkBaseline: async () => ({ commit: 'a'.repeat(40) }) });
  const source = f.runtime.adopt(f.a.id, 'a');
  const employee = { assigneeEmployeeId: 'emp_0000000000000001',
    assigneeSnapshot: { name: '质检', avatar: '🐱' },
    employeeRoleBinding: { name: '质检', prompt: '核对证据', employeeId: 'emp_0000000000000001', locked: true } };
  f.store.set('task', source.id, { ...f.store.get('task', source.id), ...employee });
  f.runtime.roles.update(source.id, { expectedVersion: 0, clientMsgId: 'custom-role',
    bindings: [{ name: '临时', prompt: '记录批次' }] });
  const inherited = await f.runtime.forkTask(source.id, { clientMsgId: 'employee-fork' });
  const task = f.store.get('task', inherited.taskId);
  for (const [key, value] of Object.entries(employee)) assert.deepEqual(task[key], value);
  assert.deepEqual(f.runtime.roles.current(task.id).bindings.map(role => role.name), ['质检', '临时']);
  await assert.rejects(f.runtime.forkTask(source.id, { clientMsgId: 'employee-fork', assigneeEmployeeId: null }),
    { code: 'idempotency_conflict' });
  const free = await f.runtime.forkTask(source.id, { clientMsgId: 'free-fork', assigneeEmployeeId: null });
  const freeTask = f.store.get('task', free.taskId);
  assert.equal(freeTask.assigneeEmployeeId, undefined);
  assert.deepEqual(f.runtime.roles.current(freeTask.id).bindings.map(role => role.name), ['临时']);
  const legacyReceipt = f.store.list('fork').find(receipt => receipt.taskId === inherited.taskId);
  delete legacyReceipt.fingerprint;
  f.store.set('fork', legacyReceipt.id, legacyReceipt);
  assert.deepEqual(await f.runtime.forkTask(source.id, { clientMsgId: 'employee-fork', assigneeEmployeeId: null }), inherited,
    'older fork receipts without an employee selection fingerprint remain replayable');
});

test('fork of an explicitly unassigned task never revives a stale session employee', async t => {
  const f = fixture(t, { captureForkBaseline: async () => ({ commit: 'a'.repeat(40) }) });
  const source = f.runtime.adopt(f.a.id, 'a');
  f.store.set('task', source.id, { ...f.store.get('task', source.id), assigneeEmployeeId: null });
  Object.assign(f.records.get('a'), { taskBoundTaskId: source.id, assigneeEmployeeId: 'emp_0000000000000001',
    assigneeSnapshot: { name: '旧员工' } });
  const fork = await f.runtime.forkTask(source.id, { clientMsgId: 'stale-employee-fork' });
  assert.equal(f.store.get('task', fork.taskId).assigneeEmployeeId, undefined);
});

test('fork creation failure retains the same task and snapshot on retry', async t => {
  let fail = true;
  const f = fixture(t, { captureForkBaseline: async () => ({ commit: 'b'.repeat(40) }), createExecution: async () => {
    if (fail) throw new Error('disk full'); return { ok: true, baseline: { commit: 'b'.repeat(40) } };
  } });
  const source = f.runtime.adopt(f.a.id, 'a');
  await assert.rejects(f.runtime.forkTask(source.id, input('key')), /disk full/);
  const pending = f.store.list('fork')[0]; assert.equal(pending.status, 'failed');
  fail = false;
  const result = await createTaskShellRuntime(f.ports).forkTask(source.id, input('key'));
  assert.equal(result.taskId, pending.taskId); assert.equal(f.store.list('task').length, 2);
});

test('real worktree baseline refuses dirty files and shared siblings block writes', async t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-shell-workspace-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const git = (...args) => execFileSync('git', args, { cwd: dir, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] }).trim();
  git('init', '-b', 'main'); fs.writeFileSync(path.join(dir, 'file'), 'original'); git('add', '.');
  git('-c', 'user.name=test', '-c', 'user.email=test@local', 'commit', '-m', 'initial');
  const root = { id: 'root', dirId: 'd', worktreePath: dir, branch: 'main' };
  const records = new Map([['root', root], ['member', { ...root, id: 'member', workspaceOwnerSessionId: 'root' }]]);
  const states = new Map();
  const host = createShellWorkspaceHost({ records, getChatState: id => states.get(id), getWorkHost: () => ({ isRunActive: () => false }) });
  assert.deepEqual(sharedWorkspace(records, 'root', 'd'), { worktreePath: dir, branch: 'main' });
  const baseline = await host.captureForkBaseline({ sessionId: 'root' }, { sourceSessionId: 'root' });
  assert.equal(baseline.commit, git('rev-parse', 'HEAD'));
  fs.writeFileSync(path.join(dir, 'untracked'), 'keep');
  await assert.rejects(host.captureForkBaseline({ sessionId: 'root' }, { sourceSessionId: 'root' }), { code: 'fork_source_dirty' });
  states.set('member', { isStreaming: true }); assert.equal(host.busy('root'), true);
  await assert.rejects(host.captureForkBaseline({ sessionId: 'root' }, { sourceSessionId: 'root' }), { code: 'fork_source_busy' });
});

test('taskAccess 只把规则读到的字段送过原生边界，整行任务不随卡片逐张序列化', t => {
  const f = fixture(t);
  const task = f.runtime.adopt(f.a.id, 'a');
  f.store.set('task', task.id, { ...f.store.get('task', task.id), contextLedger: { blob: 'x'.repeat(200_000) } });
  const expected = f.runtime.taskAccess(task.id);
  const rule = f.store.rule, sizes = [];
  f.store.rule = command => { sizes.push([command.action, JSON.stringify(command).length]); return rule(command); };
  try { assert.deepEqual(f.runtime.taskAccess(task.id), expected); } finally { f.store.rule = rule; }
  assert.equal(expected.ownerShellId, f.a.id);
  assert.deepEqual(sizes.map(([action]) => action), ['ownerPlan', 'taskAccess']);
  for (const [action, size] of sizes) assert.ok(size < 2000, `${action} 载荷 ${size} 字节`);
});

test('updateReceiptText keeps guardAdmission aligned after editing a queued message', async t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-shell-edit-receipt-'));
  const record = { id: 'source', kind: 'chat', cli: 'codex', dirId: 'd1', taskState: {} };
  const deliveries = [];
  const host = createTaskShellHost({
    file: path.join(dir, 'shell.sqlite'), records: new Map([[record.id, record]]),
    getChatState: () => ({ isStreaming: false }), loadHistory: () => [],
    getWorkHost: () => ({ isRunActive: () => false, getRunState: () => 'idle' }),
    getScheduler: () => ({ status: async () => ({ state: 'idle', classifyState: 'D', active: null, queued: [] }) }),
    getTaskBoard: () => ({ registerShellTask: () => ({ ok: true }), getBoard: () => ({ tasks: {} }) }),
    deliver: async (id, text, options) => { deliveries.push({ id, text, options }); return { ok: true }; },
  });
  t.after(() => { host.close(); fs.rmSync(dir, { recursive: true, force: true }); });
  host.open(record.id);
  const sent = await host.sendFromSession(record.id, 'original text', { clientMsgId: 'cli-edit-1' });
  assert.equal(sent.ok, true);
  const { taskId, receiptId } = sent;
  const opts = { taskId, taskShellReceiptId: receiptId, clientMsgId: receiptId };
  assert.equal(host.guardAdmission(record.id, 'original text', opts), null);
  assert.equal(host.guardAdmission(record.id, 'edited text', opts).code, 'task_shell_route_required');
  const updated = host.updateReceiptText(record.id, receiptId, 'edited text');
  assert.deepEqual(updated, { ok: true, updated: true });
  assert.equal(host.guardAdmission(record.id, 'edited text', opts), null);
  assert.equal(host.guardAdmission(record.id, 'original text', opts).code, 'task_shell_route_required');
  assert.deepEqual(host.updateReceiptText('other-session', receiptId, 'tampered'), { ok: true, updated: false });
  assert.equal(host.guardAdmission(record.id, 'edited text', opts), null);
});

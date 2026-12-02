'use strict';

const { hash } = require('../native/binding').taskShellContext;
const { historySnapshot, shellRecords } = require('../native/binding').taskShellPorts.historyContext;
const { getNative } = require('../native/binding');
const { directoryAtCapacity } = require('../native/binding').taskShellCapacity;
const fail = (code, message = code, status = 409) => Object.assign(new Error(message), { code, status });
// Air is the only task surface left. A task link is an Air task URL, and the
// directory rides along so the page can name the task without a second lookup.
const airTaskUrl = (id, dirId) => `/air?task=${encodeURIComponent(id)}${dirId ? `&dir=${encodeURIComponent(dirId)}` : ''}`;

// Explicit task entry preserves identity; it never follows a conversation cursor.
function createTaskActions({ store, getRecord, getTask, getHistory, getExecution, createExecution, indexTask, ports, shell, open, chatScope }) {
  const forks = new Map();
  function findTask(id) {
    if (ports.isDeletedTask?.(id)) throw fail('task_not_found', 'Task not found', 404);
    const task = store.get('task', id) || getTask(id);
    if (!task) throw fail('task_not_found', 'Task not found', 404);
    return task;
  }
  // 归属与权限规则只读下面这些字段。整行任务（平均约 9KB）、整条会话记录与任务板
  // 镜像都不必过原生边界：任务板读投影逐卡调这里，整份序列化一轮就是几十 MB。
  const recordFacts = record => record && { kind: record.kind, type: record.type,
    taskExecutionSlot: record.taskExecutionSlot, experimentalMode: record.experimentalMode };
  const sessionIdsOf = task => [task.sessionId, task.chatSessionId, ...(task.refs || []).map(ref => ref.sessionId)].filter(Boolean);
  const ownerFacts = task => ({ id: task.id, ownerShellId: task.ownerShellId, sessionId: task.sessionId, chatSessionId: task.chatSessionId,
    refs: (task.refs || []).map(ref => ({ sessionId: ref.sessionId })) });
  const accessFacts = task => ({ taskFirst: task.taskFirst, origin: task.origin, forkedFromTaskId: task.forkedFromTaskId });
  const lifecycleFacts = lifecycle => lifecycle && { status: lifecycle.status, deleting: lifecycle.deleting };
  function ownerOf(task) {
    const records = Object.fromEntries([...new Set(sessionIdsOf(task))].map(id => [id, recordFacts(getRecord(id))]));
    const plan = store.rule({ action: 'ownerPlan', task: ownerFacts(task), records, taskFirst: ports.taskFirst });
    return plan?.shellId ? shell(plan.shellId) : plan?.sessionId ? open(plan.sessionId) : null;
  }

  function access(taskOrId) {
    // 缓存版按 id 取（见 store.cachedById）：任务板读投影逐卡调这里，一轮上千次。
    const stored = id => (store.cachedById ? store.cachedById('task').get(id) : null) || store.get('task', id);
    const task = typeof taskOrId === 'string' ? findTask(taskOrId)
      : taskOrId && (stored(taskOrId.id) || taskOrId);
    // A transcript can carry a task id whose record is gone (deleted task or a
    // pre-migration annotation). Nothing may be written to it, and a read
    // projection must not fail because one row lost its card.
    const owner = task ? ownerOf(task) : null;
    return store.rule({ action: 'taskAccess', task: task ? accessFacts(task) : null,
      owner: owner && { id: owner.id, standalone: owner.standalone, sourceSessionId: owner.sourceSessionId },
      lifecycle: task ? lifecycleFacts(getTask(task.id) || task) : null });
  }
  // 整页卡片一次原生调用算完权限（与逐卡 access 同一套规则）。规则判定需要补写
  // 任务壳的卡（新建壳、回填 standalone）标成 pending，回到逐卡路径，写入行为不变。
  function accessBatch(tasks, asynchronous = false) {
    const byId = store.cachedById ? store.cachedById('task') : null;
    const rows = tasks.map(t => byId?.get(t.id) || t);
    const records = {};
    for (const task of rows) for (const id of sessionIdsOf(task)) if (!Object.hasOwn(records, id)) records[id] = recordFacts(getRecord(id));
    const command = { action: 'accessBatch', records, taskFirst: ports.taskFirst,
      items: rows.map(task => ({ task: { ...ownerFacts(task), ...accessFacts(task) }, lifecycle: lifecycleFacts(getTask(task.id) || task) })) };
    const finish = results => new Map(tasks.map((t, i) => [t.id, results[i]?.pending ? access(t) : results[i]]));
    return asynchronous
      ? store.airAccessAsync(command).then(results => results && finish(results))
      : finish(store.rule(command));
  }
  async function taskEntry(id, { includeMessages = true, messageScope = false } = {}) {
    const task = findTask(id), lifecycle = getTask(id) || task;
    const a = access(task), owner = a.ownerShellId && shell(a.ownerShellId);
    const sid = [task.sessionId, task.chatSessionId, a.sourceSessionId].find(id => id && getRecord(id)) || null;
    let messages = [];
    let scope;
    if (includeMessages || messageScope) {
      scope = owner ? chatScope(owner.id) : { sessionIds: [...new Set((task.refs || []).map(r => r.sessionId))] };
      if (sid && !scope.sessionIds.includes(sid)) scope.sessionIds.push(sid);
      for (const source of task.historySessionIds || []) if (!scope.sessionIds.includes(source)) scope.sessionIds.push(source);
    }
    const snapshotIds = (task.forkedFromTaskId || task.separatedFromTaskId) ? task.snapshotIds || [] : [];
    if (includeMessages) {
      const inherited = snapshotIds.flatMap(id => store.get('snapshot', id)?.messages || []).map(m => ({ ...m, inherited: true, content: m.content || m.evidenceExcerpt || '' }));
      const live = shellRecords(scope, getHistory, ports.getLiveState)
        .filter(m => m.taskId === id || (!m.taskId && m.sourceSessionId === sid));
      // A separated task's transcript seed keeps the source message id, so the
      // judged exchange exists both as an inherited snapshot excerpt and as a
      // live record. The live record wins: it carries the full, current content.
      const liveIds = new Set(live.map(m => m.sourceMessageId).filter(Boolean));
      messages = getNative().taskDisplayMessages(inherited.filter(m => !m.sourceMessageId || !liveIds.has(m.sourceMessageId)).concat(live), task, {
        getTask: taskId => store.get('task', taskId) || getTask(taskId),
        codeFor: ports.taskShortCode,
      });
    }
    const execution = sid && getRecord(sid) ? await getExecution(sid) : { busy: false, status: 'idle' };
    return { ok: true, task: getNative().taskDisplayTask({ id, title: lifecycle.title || task.title,
      recordType: lifecycle.recordType || task.recordType || null,
      description: lifecycle.description || task.description || '',
      acceptanceCriteria: lifecycle.acceptanceCriteria || task.acceptanceCriteria || '',
      workflowStage: lifecycle.workflowStage || task.workflowStage || null,
      planningRevision: lifecycle.planningRevision ?? task.planningRevision ?? null,
      assigneeEmployeeId: task.assigneeEmployeeId !== undefined ? task.assigneeEmployeeId : (lifecycle.assigneeEmployeeId ?? null),
      assigneeSnapshot: task.assigneeSnapshot !== undefined ? task.assigneeSnapshot : (lifecycle.assigneeSnapshot ?? null),
      employeeAssignmentVersion: task.employeeAssignmentVersion !== undefined ? task.employeeAssignmentVersion : (lifecycle.employeeAssignmentVersion ?? null),
      priority: lifecycle.priority || task.priority || null, dueAt: lifecycle.dueAt || task.dueAt || null,
      ...a }, ports.taskShortCode), messages, execution,
      ...(messageScope && { messageScope: { sessionIds: scope.sessionIds, snapshotIds,
        streaming: scope.sessionIds.filter(id => ports.getLiveState?.(id)?.isStreaming) } }),
      sessionId: sid, ...a, url: airTaskUrl(id, task.dirId),
      returnUrl: a.sourceSessionId ? `/chat.html?session=${encodeURIComponent(a.sourceSessionId)}` : null };
  }
  async function bindPlannedTask(id, options = {}) {
    const existing = store.get('task', id), indexed = findTask(id), lifecycle = getTask(id) || indexed;
    // An embedded task already has an identity and a board card, but explicitly
    // shares its source conversation until the user chooses “separate shell”.
    // Merely opening its Air detail must remain a read, never materialize the
    // reserved session/worktree behind the user's back.
    if (existing?.embedded === true && !existing.ready) return taskEntry(id, options);
    if ((existing?.ready && !existing.bindingPending) || lifecycle.status === 'archived' || lifecycle.deleting) return taskEntry(id, options);
    // A historical task with an existing execution cannot be rebound by a read.
    if (!existing && indexed.chatSessionId) return taskEntry(id, options);
    const dirId = existing?.dirId || ports.taskDirectory?.(indexed) || indexed.dirId;
    if (!dirId || !ports.getDirectory?.(dirId)) return taskEntry(id, options);
    const key = `task-bind:${id}`;
    if (forks.has(key)) { await forks.get(key); return taskEntry(id, options); }
    const operation = (async () => {
      let task = store.get('task', id);
      if (!task) {
        const history = await taskEntry(id), snapshot = historySnapshot(id, history.messages);
        const sessionId = `task-${id.replace(/^tsk_/, '')}`, shellId = `sh_${hash(sessionId).slice(0, 24)}`;
        if (getRecord(sessionId)) throw fail('task_identity_mismatch');
        task = { id, dirId, title: indexed.title || id, sessionId, ownerShellId: shellId,
          taskFirst: true, ready: false, bindingPending: true, createdAt: indexed.createdAt || Date.now(),
          historySessionIds: [...new Set((indexed.refs || []).map(r => r.sessionId))],
          snapshotIds: snapshot.messages.length ? [snapshot.hash] : [], runtime: ports.defaultTaskRuntime?.(indexed) || { cli: 'claude' } };
        store.transaction(() => {
          if (snapshot.messages.length) store.set('snapshot', snapshot.hash, snapshot);
          store.set('task', id, task);
          store.set('shell', shellId, { id: shellId, sourceSessionId: sessionId, dirId,
            standalone: true, currentTaskId: id, defaultTaskId: id, cursorVersion: 0, createdAt: task.createdAt });
          store.set('link', `${shellId}:${id}`, { shellId, taskId: id });
        });
      }
      if (!task.ready) {
        const created = await createExecution(task, task.runtime);
        if (!created?.ok) throw fail(created?.code || 'execution_create_failed');
        task.ready = true; task.baseline = created.baseline; store.set('task', id, task);
      }
      if (!(await indexTask(task))?.ok) throw fail('task_index_failed');
      delete task.bindingPending; store.set('task', id, task);
    })();
    forks.set(key, operation);
    try { await operation; return taskEntry(id, options); } finally { forks.delete(key); }
  }
  function assertBoardWritable(id) {
    if (access(id).readOnly) throw fail('task_board_read_only', 'Return to the original conversation or fork an independent task');
  }
  async function forkTask(id, input = {}) {
    if (ports.isTaskLifecycleBusy?.(id)) throw fail('task_busy');
    if (getTask(id)?.status === 'archived' || getTask(id)?.deleting) throw fail('task_archived');
    if (typeof input.clientMsgId !== 'string' || !/^[\w.:-]{1,160}$/.test(input.clientMsgId)) throw fail('invalid_input', 'clientMsgId required', 400);
    const key = `fork_${hash([id, input.clientMsgId]).slice(0, 40)}`;
    if (forks.has(key)) return forks.get(key);
    const operation = (async () => {
      let receipt = store.get('fork', key);
      if (receipt?.result) return receipt.result;
      const source = findTask(id), owner = ownerOf(source);
      if (!owner) throw fail('source_session_missing');
      let task = receipt && store.get('task', receipt.taskId);
      if (!task) {
        const entry = await taskEntry(id);
        if (entry.execution.busy !== false) throw fail('fork_source_busy', 'Wait for the source task to finish before forking');
        if (!ports.captureForkBaseline) throw fail('fork_unavailable');
        const captured = await ports.captureForkBaseline(source, owner, async () => historySnapshot(id, (await taskEntry(id)).messages));
        if (directoryAtCapacity(store, owner.dirId)) await ports.ensureTaskSlot(owner.dirId, [source.id]);
        const { history, ...baseline } = captured;
        const snapshot = history || historySnapshot(id, entry.messages);
        const taskId = `tsk_${hash(key).slice(0, 32)}`, sessionId = `task-${taskId.slice(4)}`;
        const shellId = `sh_${hash(sessionId).slice(0, 24)}`;
        const record = [source.sessionId, source.chatSessionId, owner.sourceSessionId].map(id => getRecord(id)).find(Boolean);
        task = { id: taskId, dirId: owner.dirId, sessionId, ownerShellId: shellId, taskFirst: true,
          title: source.title || id, forkedFromTaskId: id, parentTaskId: id,
          ready: false, createdAt: Date.now(), snapshotIds: [snapshot.hash], forkBaseline: baseline,
          runtime: Object.fromEntries(['cli', 'model', 'provider', 'providerSelection', 'effort', 'claudeWorkflow', 'preferSubtasks', 'agent'].filter(k => record?.[k] !== undefined).map(k => [k, record[k]])) };
        store.transaction(() => {
          // A different create can fill the final slot during baseline capture.
          if (directoryAtCapacity(store, owner.dirId)) throw fail('task_shell_task_limit');
          store.set('snapshot', snapshot.hash, snapshot);
          store.set('task', task.id, task);
          store.set('shell', shellId, { id: shellId, sourceSessionId: sessionId, dirId: owner.dirId,
            standalone: true, currentTaskId: task.id, defaultTaskId: task.id, cursorVersion: 0, createdAt: task.createdAt });
          store.set('link', `${shellId}:${task.id}`, { shellId, taskId: task.id });
          receipt = { id: key, taskId: task.id, sourceTaskId: id, status: 'creating' };
          store.set('fork', key, receipt);
        });
      }
      try {
        if (!task.ready) {
          const created = await createExecution(task, task.runtime);
          if (!created?.ok) throw fail(created?.code || 'execution_create_failed');
          task.ready = true; task.baseline = created.baseline; store.set('task', task.id, task);
        }
        const indexed = await indexTask(task);
        if (!indexed?.ok) throw fail('task_index_failed');
        receipt.status = 'ready';
        receipt.result = { ok: true, taskId: task.id, sessionId: task.sessionId, shellId: task.ownerShellId,
          url: airTaskUrl(task.id, task.dirId) };
        store.set('fork', key, receipt);
        return receipt.result;
      } catch (error) {
        receipt.status = 'failed'; receipt.code = error.code || 'fork_failed'; store.set('fork', key, receipt);
        throw error;
      }
    })();
    forks.set(key, operation);
    try { return await operation; } finally { forks.delete(key); }
  }
  async function createStandalone(input = {}) {
    if (typeof input.clientMsgId !== 'string' || !/^[\w.:-]{1,160}$/.test(input.clientMsgId)
        || typeof input.dirId !== 'string' || !ports.getDirectory?.(input.dirId)
        || typeof input.title !== 'string' || !input.title.trim() || input.title.length > 120) throw fail('invalid_input', 'Directory, title and clientMsgId required', 400);
    const runtime = Object.fromEntries(['cli', 'model', 'provider', 'providerSelection', 'effort', 'claudeWorkflow', 'preferSubtasks', 'agent', 'subagent', 'rolePrompt', 'rolePresetId']
      .filter(k => input[k] !== undefined).map(k => [k, input[k]]));
    if (!runtime.cli) runtime.cli = 'claude';
    const checked = await ports.validateTaskRuntime?.(input.dirId, runtime);
    if (checked?.ok === false) throw fail('invalid_configuration', checked.error || 'Invalid AI configuration', 400);
    const key = `create_${hash([input.dirId, input.clientMsgId]).slice(0, 40)}`;
    const fingerprint = hash([input.title.trim(), runtime]);
    if (forks.has(key)) { await forks.get(key); return createStandalone(input); }
    const operation = (async () => {
      let receipt = store.get('task-create', key);
      if (receipt && receipt.fingerprint !== fingerprint) throw fail('idempotency_conflict');
      if (receipt?.result) return receipt.result;
      let task = receipt && store.get('task', receipt.taskId);
      if (!task && directoryAtCapacity(store, input.dirId)) await ports.ensureTaskSlot(input.dirId);
      if (!task) store.transaction(() => {
        if (directoryAtCapacity(store, input.dirId)) throw fail('task_shell_task_limit');
        const taskId = `tsk_${hash(key).slice(0, 32)}`, sessionId = `task-${taskId.slice(4)}`, shellId = `sh_${hash(sessionId).slice(0, 24)}`;
        task = { id: taskId, dirId: input.dirId, title: input.title.trim(), sessionId, ownerShellId: shellId, taskFirst: true,
          snapshotIds: [], ready: false, createdAt: Date.now(), runtime };
        store.set('task', task.id, task);
        store.set('shell', shellId, { id: shellId, sourceSessionId: sessionId, dirId: task.dirId,
          standalone: true, currentTaskId: task.id, defaultTaskId: task.id, cursorVersion: 0, createdAt: task.createdAt });
        store.set('link', `${shellId}:${task.id}`, { shellId, taskId: task.id });
        receipt = { taskId: task.id, fingerprint }; store.set('task-create', key, receipt);
      });
      // This creates execution metadata only; its workspace remains planned.
      if (!task.ready) {
        const created = await createExecution(task, runtime);
        if (!created?.ok) throw fail(created?.code || 'execution_create_failed', created?.error || 'Invalid AI configuration', 400);
        task.ready = true; task.baseline = created.baseline; store.set('task', task.id, task);
      }
      if (!(await indexTask(task))?.ok) throw fail('task_index_failed');
      receipt.result = { ok: true, taskId: task.id, sessionId: task.sessionId, shellId: task.ownerShellId,
        url: airTaskUrl(task.id, task.dirId) };
      store.set('task-create', key, receipt); return receipt.result;
    })();
    forks.set(key, operation);
    try { return await operation; } finally { forks.delete(key); }
  }
  return { ownerOf, taskEntry, bindPlannedTask, taskAccess: access, taskAccessBatch: accessBatch, taskAccessBatchAsync: tasks => accessBatch(tasks, true), assertBoardWritable, forkTask, createStandalone };
}
module.exports = { createTaskActions };

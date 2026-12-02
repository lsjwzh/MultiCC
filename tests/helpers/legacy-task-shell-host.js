// Frozen batch 30 host oracle; test-only.
'use strict';

const { execFile } = require('node:child_process');
const { randomUUID } = require('node:crypto');
const { promisify } = require('node:util');
const execFileAsync = promisify(execFile);
const { createTaskShellStore } = require('../../src/native/binding').taskShellPorts.store;
const { createTaskShellRuntime, failure, cleanError } = require('../../src/task-shell/runtime');
const { getNative } = require('../../src/native/binding');
const { createArtifactsMemo, collectTaskArtifacts, artifactFileExists } = require('../../src/native/binding').taskShellPorts.artifacts;
const { clearShellHistory, shellHistoryPage, watchShellHistory } = require('../../src/native/binding').taskShellPorts.history;
const { createAttributionSettingsFromEnv } = require('../../src/native/binding').taskDomainHost;
const { isTerminalLetter } = require('../../src/native/binding').classifyVocab;

function createTaskShellHost(deps) {
  let runtime, store, candidates, transfer;
  // Built on first use: the transfer needs the same durable record map the rest
  // of the host writes through, which is only reachable after composition.
  const separationTransfer = () => (transfer = transfer || require('../../src/native/binding').taskShellPorts.transfer.createSeparationTransfer({
    records: deps.records, directories: deps.directories,
    persistence: { mutate: (source, fn) => deps.persistRecords(source, fn) },
    log: deps.log || console,
  }));
  const workspace = require('../../src/native/binding').taskShellPorts.workspace.createShellWorkspaceHost(deps);
  // Automatic attribution (P2) is a host policy switch, not a per-call flag:
  // it lives with the other host settings so a restart can neither widen nor
  // narrow it by accident. The host owns it because it is the only layer that
  // may change task identity.
  //
  // Value only: the .env write belongs to src/routes/host-write.js, which owns
  // the local-only check and the persist→apply→rollback order. Persisting here
  // as well would be a second writer for one setting.
  const attributionSettings = createAttributionSettingsFromEnv();
  const shortText = (value, limit = 500) => {
    if (value == null) return '';
    let text;
    try { text = typeof value === 'string' ? value : JSON.stringify(value); }
    catch (_) { text = String(value); }
    return text.slice(0, limit);
  };
  const publicQueueItem = item => ({
    entryId: shortText(item?.entryId, 160), taskId: shortText(item?.taskId, 160) || null,
    source: shortText(item?.source, 80) || null,
    workKind: shortText(item?.workKind, 80) || null, state: shortText(item?.state, 40) || null,
    position: Number(item?.position) || null, priority: item?.priority === true,
    admittedAt: Number(item?.admittedAt) || null, text: shortText(item?.text, 32000),
  });
  const publicActive = active => active ? Object.fromEntries([
    'entryId', 'taskId', 'source', 'workKind', 'admittedAt', 'claimedAt', 'startedAt', 'attempt',
  ].filter(key => active[key] != null).map(key => [key,
    ['admittedAt', 'claimedAt', 'startedAt', 'attempt'].includes(key) ? Number(active[key]) : shortText(active[key], 160),
  ])) : null;
  function candidate(id) {
    const record = deps.records.get(id);
    return record?.taskBoundTaskId && id === `task-${record.taskBoundTaskId.replace(/^tsk_/, '')}`;
  }
  const pendingInput = id => deps.pendingUserInput
    ? deps.pendingUserInput(id) : deps.records.get(id)?.taskState?.pendingUserInput || null;
  const readPending = id => deps.pendingUserInputAsync ? deps.pendingUserInputAsync(id) : pendingInput(id);
  function currentTurn(sessionId, pending = pendingInput(sessionId)) {
    if (pending && pending.resolved !== true && pending.turnId) return pending.turnId;
    const live = deps.getChatState(sessionId);
    // A queued successor still carries the previous persisted signal ID. It
    // must not expose that ended turn as a valid cancel/steer target.
    return live?.isStreaming || live?.claudeProc ? live._activeTurn?.turnId || null : null;
  }
  // Reading the store must not require the whole runtime: the decision journal
  // is reachable from the classifier before any shell has been resolved.
  function ensureStore() {
    if (!store) store = createTaskShellStore(deps.file);
    return store;
  }
  const snapshotTaskHistory = deps.snapshotTaskHistory || ((sessionId, taskId, activeTurnId = null) =>
    require('../../src/native/binding').taskShellContext.snapshotHistory(taskId, deps.loadHistory(sessionId), { activeTurnId }));
  function getRuntime() {
    if (runtime) return runtime;
    ensureStore();
    candidates = require('../../src/native/binding').createCandidateStore(store);
    runtime = createTaskShellRuntime({
      store,
      taskShortCode: deps.taskShortCode,
      getDirectory: id => deps.directories?.get(id),
      taskDirectory: task => require('../../src/native/binding').taskBoardCore.taskDirId(deps.getTaskBoard().getBoard(), task),
      validateTaskRuntime: (dirId, config) => deps.createSessionRecord({ ...config, dir: deps.directories.get(dirId), kind: 'chat', validateOnly: true }),
      unifiedAdmission: true,
      taskFirst: true, defaultTaskRuntime: deps.defaultTaskRuntime,
      getRecord: id => deps.records.get(id),
      pendingUserInput: pendingInput,
      onStateTargetChanged: id => deps.onStateTargetChanged?.(id),
      onSeparationChanged: id => deps.onSeparationChanged?.(id),
      onRelationChanged: id => deps.onRelationChanged?.(id),
      // Deleting a shell also drops the re-attribution journal rows it owns;
      // task-operations owns the overlay keys, so it does that half.
      purgeShellAttribution: shellId => taskOperations().purgeShell(shellId),
      getHistory: deps.loadHistory, snapshotTaskHistory,
      // Read-only view of manual re-attribution. Missing overlay ports (tests,
      // older hosts) simply keep the canonical annotation.
      applyAttributionOverlay: messages => {
        try { return taskOperations().overlay.apply(messages); } catch (_) { return messages; }
      },
      getLiveState: deps.getChatState,
      getExecution: async id => {
        const host = deps.getWorkHost();
        const scheduler = deps.getScheduler();
        const record = deps.records.get(id);
        if (!host || !scheduler || !record) return { busy: true, status: 'unavailable' };
        const state = await scheduler.status(id);
        const pending = await readPending(id);
        const taskState = record.taskState || {};
        const classifyHistory = (Array.isArray(taskState.classifyHistory) ? taskState.classifyHistory : [])
          .slice(-20).map(item => ({ at: Number(item?.at) || null,
            taskId: shortText(item?.taskId, 160) || null, goal: shortText(item?.goal, 500),
            phase: shortText(item?.phase, 80), state: shortText(item?.state, 8) || null,
            error: item?.error === true, evidence: shortText(item?.evidence, 240) || null }));
        let events = [];
        try {
          const recent = deps.recentEvents?.(record.dirId);
          events = (Array.isArray(recent) ? recent : [])
            .filter(event => event?.sessionId === id).slice(-30)
            .map(event => ({ ts: Number(event?.ts) || null, type: shortText(event?.type, 80) || 'event',
              detail: shortText(event?.detail, 500) }));
        } catch (_) {}
        const busy = !!state.active || !!state.queued?.length || !!(pending && !pending.resolved)
          || !['idle', 'assessing'].includes(state.state) || host.isRunActive(id);
        return { busy, status: host.getRunState(id), completed: !busy && isTerminalLetter(state.classifyState),
          turnId: currentTurn(id, pending), pending: pending && !pending.resolved ? pending : null,
          queue: { state: shortText(state.state, 40) || 'idle', freezeReason: shortText(state.freezeReason, 160) || null,
            classifyState: shortText(state.classifyState, 8) || null, active: publicActive(state.active),
            queued: (Array.isArray(state.queued) ? state.queued : []).map(publicQueueItem),
            updatedAt: Number(state.updatedAt) || null },
          classify: { state: shortText(taskState.classifyState || state.classifyState, 8) || null,
            goal: shortText(taskState.goal, 500), phase: shortText(taskState.phase, 80),
            // ✅ 的子状态（达成目标 / 需要交互），聊天栏和任务卡读同一个值。
            goalState: shortText(taskState.goalState, 16) || null,
            // 与 WS task_state 同源（multicc_core::chat_task_state_frame）：只读页
            // 重开也要能重画 API 异常横幅、并把用户停的轮次说成「已取消」。
            apiError: taskState.apiError || null,
            cancelledAt: Number(taskState.cancelledAt) || null,
            updatedAt: Number(taskState.classifyUpdatedAt) || null, history: classifyHistory },
          events };
      },
      getTask: id => deps.getTaskBoard?.()?.getBoard?.().tasks?.[id] || null,
      isDeletedTask: id => deps.getTaskBoard?.()?.getBoard?.().deletedTaskIds?.includes(id),
      // The same question for a whole batch. Asking isDeletedTask() per id makes
      // the board mirror's Proxy rescan deletedTaskIds every time; the batch rule
      // indexes it once in Rust (native/core/src/task_domain/deleted.rs) and runs
      // on the resident board's worker thread. Returns null when there is no
      // board, so callers keep their per-id fallback.
      deletedAmong: async ids => {
        const board = deps.getTaskBoard?.()?.getBoard?.();
        if (!board) return null;
        return require('../../src/native/binding').taskDomainHost.taskDomainAsync({ op: 'deletedAmong', board, ids });
      },
      isTaskLifecycleBusy: id => deps.getTaskBoard?.()?.isTaskLifecycleBusy?.(id),
      prepareExecution: workspace.prepareExecution, captureForkBaseline: workspace.captureForkBaseline,
      captureIndependentBaseline: workspace.captureIndependentBaseline,
      // Cancelling a prepared-but-unused execution reclaims only what this
      // request created: a planned record with no history and no live work.
      // Anything else is left to the user and reported as kept.
      discardExecution: async (sessionId, { taskId } = {}) => {
        const record = deps.records.get(sessionId);
        if (!record || record.taskBoundTaskId !== taskId) return { ok: false, code: 'not_created_here' };
        if ((deps.loadHistory?.(sessionId) || []).length) return { ok: false, code: 'has_history' };
        const dir = deps.directories.get(record.dirId);
        if (record.worktreePath && record.branch && dir) {
          await require('../../src/native/binding').gitService.gitWorktreeRollbackCreate(dir.path, record.worktreePath, record.branch, { sessionId });
        }
        deps.persistRecords('task-shell.independent-cancel', map => map.delete(sessionId));
        deps.resetChatState?.(sessionId);
        return { ok: true };
      },
      deliveryEvidence: (id, turnId) => deps.getWorkspaceAdmission?.()?.deliveryEvidence(id, turnId),
      verifyDeliveryBaseline: (integration, id) => {
        const record = deps.records.get(id), cwd = record && deps.directories.get(record.dirId)?.path;
        return deps.getWorkspaceAdmission?.()?.verifyBaseline(integration, cwd);
      },
      withSeparationBarrier: (input, work) => deps.getWorkspaceAdmission?.()?.withSeparationBarrier(input, work),
      recordSeparationApplication: input => deps.getWorkspaceAdmission?.()?.recordSeparationApplication(input),
      // Separation moves the source checkout itself — branch tip plus the
      // uncommitted work — into the new task. It runs inside the barrier the
      // caller holds, so this port must never open a second writer.
      transferWorkspace: input => separationTransfer()(input),
      // Separation handoff side effects: the new task's visible transcript is
      // seeded through the chat-history writer, and the judged turn's open
      // wait_user question moves through the session work host (which owns the
      // source-side settle and the target-side announce).
      appendHistory: (id, message) => deps.appendHistory?.(id, message),
      hideHistory: (id, ids) => deps.hideHistory?.(id, ids),
      movePendingUserInput: (sourceId, targetId, opts) => deps.getWorkHost?.()?.moveInput?.(sourceId, targetId, opts),
      createExecution: async (task, source) => {
        const dir = deps.directories.get(task.dirId);
        if (!dir) throw failure('directory_missing');
        const owner = runtime.ownerOf(task);
        const result = await deps.createSessionRecord({ ...source, dir, id: task.sessionId,
          kind: 'chat', label: task.title, taskBoundTaskId: task.id,
          workspaceOwnerSessionId: owner && !owner.standalone && !task.taskFirst ? owner.sourceSessionId : null, workspaceBaseCommit: task.forkBaseline?.commit || null,
          persistence: 'required', persistenceSource: 'task-shell.create' });
        if (!result.ok) return result;
        const record = deps.records.get(task.sessionId);
        if (record.taskBoundTaskId !== task.id || record.dirId !== task.dirId) throw failure('execution_identity_conflict');
        if (record.workspaceState === 'planned') return { ok: true, baseline: null };
        const git = await execFileAsync('git', ['rev-parse', 'HEAD'], { cwd: record.worktreePath, timeout: 15000 });
        return { ok: true, baseline: { commit: git.stdout.trim(), branch: record.branch, baseBranch: dir.baseBranch, worktreePath: record.worktreePath } };
      },
      indexTask: task => deps.getTaskBoard().registerShellTask(task),
      evictTaskForCapacity: (dirId, listShellTasks, atCapacity, excludedIds) => deps.getTaskBoard().evictOldestSafeTask(dirId, listShellTasks, atCapacity, excludedIds),
      taskGraphContext: deps.taskGraphContext,
      send: (...args) => deps.deliver(...args),
      dispatch: (...args) => deps.dispatch(...args),
      cancel: async (id, turnId) => {
        const pending = await readPending(id);
        if (currentTurn(id, pending) !== turnId) throw failure('stale_control');
        return deps.getWorkHost().cancelActiveTurn(id, { source: 'task-shell', reason: 'user_cancelled' });
      },
    });
    return runtime;
  }
  function contextSeed(sessionId, fallback, isFirstTurn) {
    const task = owns(sessionId);
    if (!task) return fallback;
    if (task.unavailable) throw failure('task_shell_state_unavailable');
    const snapshot = isFirstTurn && !task.adopted ? snapshotTaskHistory(sessionId, task.id) : null;
    return store.shellContextSeed(task.id, Boolean(isFirstTurn), fallback || '', snapshot);
  }
  function owns(id) { return getRuntime().owns(id) || (candidate(id) ? { unavailable: true } : null); }
  function accepts(id) {
    const record = deps.records.get(id);
    return !!record && record.kind === 'chat' && !record.taskExecutionSlot && !record.experimentalMode
      && !['aux', 'gateway'].includes(record.type);
  }
  function open(id) {
    const owner = owns(id);
    if (owner?.unavailable) throw failure('task_shell_state_unavailable');
    return getRuntime().openForSession(id);
  }
  async function sendFromSession(id, text, options = {}) {
    const shell = open(id), rt = getRuntime();
    const payload = { text, clientMsgId: options.clientMsgId || randomUUID(), intent: 'work',
      ...(options.unattended ? { unattended: options.unattended } : {}),
      ...(options.lang ? { lang: options.lang } : {}),
      ...(options.voice ? { inputSource: 'voice', voiceRaw: options.voice.raw } : {}) };
    if (options.userInputRequestId) {
      const { execution } = await rt.detail(shell.id, shell.currentTaskId);
      Object.assign(payload, { taskId: shell.currentTaskId, intent: 'answer', requestId: options.userInputRequestId, turnId: execution.turnId });
    }
    const result = options.taskId && !options.userInputRequestId
      ? await rt.sendExplicit(shell.id, payload, {
        taskId: options.taskId,
        taskStart: options.taskStart === true,
        taskSource: options.taskSource,
        taskText: options.taskText || text,
      })
      : await rt.send(shell.id, payload, options.unattendedSystem === true && payload.intent === 'answer'
        ? { supervisorAnswer: true } : {});
    return { ...result, chatId: result.sessionId, targetSessionId: result.sessionId,
      shellId: shell.id, url: `/air?task=${encodeURIComponent(result.taskId)}${shell.dirId ? `&dir=${encodeURIComponent(shell.dirId)}` : ''}` };
  }
  async function sendClientInput(id, message, shellId = null) {
    const rt = getRuntime();
    if (shellId) rt.chatScope(shellId, id);
    const shell = shellId ? rt.view(shellId) : open(id);
    const result = await rt.sendChatInput(shell.id, message, () => rt.owns(id)?.id || shell.currentTaskId);
    return { ...result, shellId: shell.id, clientMsgId: message.clientMsgId };
  }
  async function sendTaskMessage(id, text, options = {}) {
    const rt = getRuntime();
    const entry = await rt.bindPlannedTask(id);
    if (entry.readOnly) throw failure('task_read_only', 'The fixed Air task is archived or read-only', 409);
    if (!entry.ownerShellId) throw failure('task_owner_missing', 'The fixed Air task has no owning task shell', 409);
    return rt.sendExplicit(entry.ownerShellId, {
      text: String(text || ''),
      clientMsgId: options.clientMsgId || randomUUID(),
      intent: 'work',
    }, {
      taskId: id,
      taskStart: false,
      taskSource: options.source || 'task-shell',
      taskText: options.taskText || entry.task.title,
    });
  }
  function taskSummary(id) {
    const rt = getRuntime();
    const task = store.cachedById?.('task').get(id) ?? rt.listTasks().find(value => value.id === id);
    if (!task) return null;
    const lifecycle = deps.getTaskBoard?.()?.getBoard?.().tasks?.[id] || task;
    const record = deps.records.get(task.sessionId);
    const access = rt.taskAccess(task);
    const source = { ...(task.runtime || {}), ...(record || {}) };
    const runtime = Object.fromEntries(['cli', 'model', 'provider', 'providerSelection', 'effort', 'claudeWorkflow', 'preferSubtasks', 'agent']
      .filter(key => source[key] !== undefined)
      .map(key => [key, source[key]]));
    return { id, dirId: task.dirId, title: lifecycle.title || task.title, status: lifecycle.status || access.status,
      readOnly: access.readOnly, sessionId: task.sessionId, runtime };
  }
  // Full-history task directory for the conversation index. Metadata only: it
  // returns task identity and message anchors, never message bodies, and it
  // never selects a routing target.
  function taskIndex(id, options = {}) {
    const runtime = getRuntime();
    const scope = runtime.chatScope(id);
    const tasks = runtime.listTasks().filter(task => scope.sessionIds.includes(task.sessionId));
    const shell = store.get('shell', id) || {};
    const currentTarget = shell.currentTaskId || shell.defaultTaskId || null;
    return require('../../src/native/binding').taskShellPorts.index.collectTaskIndex(scope, deps.displayHistory || deps.loadHistory, deps.getChatState, {
      tasks,
      codeFor: deps.taskShortCode,
      isTarget: taskId => currentTarget === taskId,
      cursorVersion: shell.cursorVersion || 0,
      includeEmpty: options.includeEmpty === true,
      overlay: taskOperations().overlay.apply,
      // Capabilities are advisory read-model hints. Every write still re-checks
      // access, lifecycle and ownership on the server.
      capabilitiesOf: task => {
        const access = runtime.taskAccess(task) || {};
        const writable = access.readOnly !== true && task?.ready !== false;
        return { canDetach: writable, canSelectTarget: writable };
      },
    });
  }
  // Manual re-attribution (P1): a durable operation journal plus a read-only
  // overlay. Nothing here creates an execution, moves code or re-routes a turn.
  function taskOperations() {
    if (taskOperationsRuntime) return taskOperationsRuntime;
    const runtime = getRuntime();
    taskOperationsRuntime = require('../../src/task-shell/task-operations').createTaskOperations({
      store,
      revisionOf: scope => taskIndex(scope.shellId).scopeRevision,
      readCurrentTurn: async id => currentTurn(id, (await readPending(id)) ?? null),
      resolveTarget: async (scope, taskId) => {
        const task = store.get('task', taskId);
        if (!task) throw Object.assign(new Error('task_not_found'), { code: 'task_not_found', status: 404 });
        if (!store.get('link', `${scope.shellId}:${taskId}`)) {
          throw Object.assign(new Error('task_not_linked'), { code: 'task_not_linked', status: 403 });
        }
        runtime.assertBoardWritable?.(taskId);
        return task;
      },
      effectiveTaskOf: (sessionId, turnId) => {
        const messages = (deps.displayHistory || deps.loadHistory)(sessionId) || [];
        const message = messages.find(value => value?.turnId === turnId);
        if (!message) return null;
        return taskOperationsRuntime.overlay.get(sessionId, turnId)?.taskId ?? message.taskId ?? null;
      },
      taskTitle: taskId => store.get('task', taskId)?.title || null,
      // 排队行的推进需要一个作用域（会话归属、shell 归属都在里面），而 drain 只
      // 拿得到 shellId——作用域必须现成地重算，不能从记录里拼。
      scopeOf: shellId => getRuntime().chatScope(shellId),
      // 排队行真正落地时也要广播：申请它的页面可能还开着，历史已经是旧的。
      notify: (id, detail) => deps.onAttributionChanged?.(id, detail),
      // 整段批量整理（P4）：区间由服务端按会话内轮次顺序展开，客户端无需先
      // 把没加载的历史拉到页面上，也无法引用不存在的轮次。
      turnOrderOf: sessionId => (deps.displayHistory || deps.loadHistory)(sessionId)
        .filter(message => message?.turnId).map(message => message.turnId),
    });
    return taskOperationsRuntime;
  }
  let taskOperationsRuntime = null;
  // Automatic attribution (P2): the classifier's verdict is journalled, and the
  // mode decides whether the host is allowed to act on it. The journal and the
  // manual overlay share one store and one write path, so "who moved this turn"
  // is always answerable from the same place.
  function attributionDecisions() {
    if (attributionDecisionsRuntime) return attributionDecisionsRuntime;
    ensureStore();
    attributionDecisionsRuntime = require('../../src/task-shell/attribution-decisions').createAttributionDecisions({
      store,
      operations: taskOperations(),
      scopeOf: shellId => getRuntime().chatScope(shellId),
      settleAttribution: (sessionId, receiptId, attribution) =>
        getRuntime().settleAttribution(sessionId, receiptId, attribution),
      restoreSettledCursor: (shellId, options) => getRuntime().restoreSettledCursor(shellId, options),
      isTurnBusy: (sessionId, turnId) => {
        const pending = pendingInput(sessionId);
        if (pending && pending.resolved !== true && pending.turnId === turnId) return true;
        return currentTurn(sessionId) === turnId;
      },
      taskTitle: taskId => store.get('task', taskId)?.title || null,
      onAttributionChanged: (id, detail) => deps.onAttributionChanged?.(id, detail),
    });
    return attributionDecisionsRuntime;
  }
  let attributionDecisionsRuntime = null;
  // Manual re-attribution keeps an audit trail, so its rows outlive the change
  // by a retention window instead of being deleted with the turn. That window is
  // only real if something enforces it: this is the only caller of
  // `expireOlderThan`, and it runs once at mount and then daily.
  let sweepTimer = null, separationHealTimer = null;
  function sweepAttributionLog() {
    const sweep = () => {
      try { taskOperations().expireOlderThan(); }
      catch (error) { console.warn('[task-attribution] sweep failed', error.message); }
    };
    sweep();
    if (sweepTimer) return;
    sweepTimer = setInterval(sweep, 24 * 60 * 60 * 1000);
    if (typeof sweepTimer.unref === 'function') sweepTimer.unref();
  }
  return {
    // 历史保留事实查询直通存储端口；Rust owner 同样只做转发（task_shell_owner.rs）。
    retentionStart: () => store.retentionStart(),
    retentionActivity: id => store.retentionActivity(id),
    retentionVisit: id => store.retentionVisit(id),
    mountRoutes: app => {
      mountTaskShellHostRoute(app, { getRuntime, open,
        taskEntry: (id, options) => getRuntime().bindPlannedTask(id, options),
        taskIndex: (id, options) => taskIndex(id, options),
        taskOperations: () => taskOperations(),
    attributionDecisions: () => attributionDecisions(),
        relations: () => getRuntime().relations,
        independent: () => getRuntime().independent,
        artifacts: createArtifactsMemo(async id =>
          collectTaskArtifacts(await getRuntime().taskEntry(id), require('../../src/native/binding').docsRegistry.list(), artifactFileExists)),
        history: (id, options) => shellHistoryPage(getRuntime().chatScope(id),
          deps.displayHistory || deps.loadHistory, deps.getChatState, { ...options, overlay: taskOperations().overlay.apply }) });
      // 独立继续的等待队列由服务端推进：重启后恢复，不依赖页面开着。
      getRuntime().independent.start();
      // 存量分离的可见交接修复：旧版本分离时不播种历史、不迁移待答问题、
      // 源视图也不隐藏。启动后幂等补齐（已完成的步骤自动跳过）。
      separationHealTimer = setTimeout(() => {
        separationHealTimer = null;
        Promise.resolve(getRuntime().separation.heal())
          .catch(error => console.warn('[task-separation] heal failed', error.message));
      }, 1000);
      if (typeof separationHealTimer.unref === 'function') separationHealTimer.unref();
      // 被「本轮还在跑」挡下的归属建议同样由服务端推进：用户接受后页面就可以
      // 关掉，轮次一结束再重新校验并应用（或按 CAS 失败并留下原因）。
      attributionDecisions().start(deps.attributionQueueIntervalMs);
      // 手选多轮的归属调整同样在服务端排队：轮次一结束就重验并应用。
      taskOperations().start(deps.attributionQueueIntervalMs);
      // 归属操作日志的保留期清理同样由服务端推进，页面关着也生效。
      sweepAttributionLog();
    },
    taskIndex,
    taskOperations,
    attributionSettings: () => attributionSettings,
    attributionDecisions,
    chatScope: (id, sessionId) => getRuntime().chatScope(id, sessionId),
    chatHistory: (id, options) => shellHistoryPage(getRuntime().chatScope(id, options.activeSessionId),
      deps.displayHistory || deps.loadHistory, deps.getChatState, { ...options, overlay: taskOperations().overlay.apply }),
    // The hide batches are durable mutations now: await them before projecting
    // the page, so the snapshot the caller broadcasts is the committed one.
    clearChatHistory: async (id, activeSessionId, keep, options = {}) => {
      const scope = getRuntime().chatScope(id, activeSessionId);
      const readMessages = deps.displayHistory || deps.loadHistory;
      const result = await clearShellHistory(scope, readMessages, (sessionId, ids) => deps.hideHistory(sessionId, ids, { quiet: true }), keep);
      const page = shellHistoryPage(scope, readMessages, deps.getChatState,
        { ...options, activeSessionId, overlay: taskOperations().overlay.apply });
      return { ...result, messages: page.messages, hasMore: page.hasMore };
    },
    watchChatHistory: (id, activeSessionId, emit) => watchShellHistory(getRuntime().chatScope(id, activeSessionId), activeSessionId,
      { subscribe: deps.subscribeChat, readMessages: deps.displayHistory || deps.loadHistory, getState: deps.getChatState, emit }),
    guardAdmission: (id, text, options = {}) => {
      const board = deps.getTaskBoard?.()?.getBoard?.();
      for (const taskId of [options.taskId, deps.records.get(id)?.taskBoundTaskId].filter(Boolean)) {
        const task = board && require('../../src/native/binding').taskBoardCore.resolveTask(board, taskId);
        const code = board?.deletedTaskIds?.includes(taskId) ? 'task_deleted' : task?.deleting ? 'task_deleting'
          : task?.status === 'archived' ? 'task_archived' : deps.getTaskBoard?.()?.isTaskLifecycleBusy?.(taskId) ? 'task_busy' : null;
        if (code) return { ok: false, code };
      }
      if (!owns(id)) return null;
      const owner = getRuntime();
      return owner?.owns(id) ? owner.guardAdmission(id, text, options) : { ok: false, code: 'task_shell_state_unavailable' };
    },
    accepts, open, owns, sendFromSession, sendClientInput, sendTaskMessage, taskSummary,
    dispatchFromSession: (id, ...args) => {
      if (owns(id)?.unavailable) throw failure('task_shell_state_unavailable');
      return getRuntime().dispatchFromSession(id, ...args);
    },
    migrateTaskSessions: async () => {
      const rt = getRuntime(), result = await rt.migrateTaskSessions([...deps.records.values()]);
      const ready = new Set(result.migrated);
      // 迁移刚把 task 全表读过一遍并带回来了，别再扫第二遍（每轮 /api/air 一次）。
      const tasks = Array.isArray(result.tasks) ? result.tasks : rt.listTasks();
      const bindings = tasks.filter(task => ready.has(task.id) && deps.records.has(task.sessionId)
        && !deps.records.get(task.sessionId).taskBoundTaskId);
      if (bindings.length) deps.persistRecords('task-first.bind-executions', records => {
        for (const task of bindings) {
          const record = records.get(task.sessionId);
          if (record && !record.taskBoundTaskId) record.taskBoundTaskId = task.id;
        }
      });
      return result;
    },
    listTasks: () => getRuntime().listTasks(),
    taskGraphData: () => getRuntime().taskGraphData(),
    getSnapshot: id => getRuntime().getSnapshot(id),
    artifactTaskTitle: id => ensureStore().get('task', id)?.title || null,
    artifactTaskId: id => getRuntime().owns(id)?.id || deps.records.get(id)?.taskBoundTaskId || null,
    stateTarget: id => getRuntime().stateTarget(id), stateSources: id => getRuntime().stateSources(id),
    purgeTasks: ids => getRuntime().purgeTasks(ids),
    recentTasks: (id, receiptId) => getRuntime().recentTasks(id, receiptId),
    refillContext: (id, options) => getRuntime().refillContext(id, options),
    contextTrace: (id, receiptId, options) => getRuntime().contextTrace(id, receiptId, options),
    proposeSeparation: (id, receiptId, result) => getRuntime().separation.propose(id, receiptId, result),
    taskSeparation: id => getRuntime().separation.forTask(id),
    proposeAttribution: (id, receiptId, result) => { getRuntime(); return candidates.propose(id, receiptId, result); },
    attributionCandidate: id => { getRuntime(); return candidates.latest(id); },
    // The classifier reports what it saw; the mode decides what may happen.
    // Returning the planned action lets the caller stop before touching
    // identity, which is what makes shadow and suggest genuinely non-mutating.
    recordAttributionDecision: (id, receiptId, result = {}) => {
      ensureStore();
      return attributionDecisions().record(id, receiptId, {
        ...result, mode: attributionSettings.getMode(),
      });
    },
    settleAttribution: (id, receiptId, result) => getRuntime().settleAttribution(id, receiptId, result),
    createTask: input => getRuntime().createStandalone(input),
    roleBindings: id => getRuntime().roles.current(id), updateRoleBindings: (id, input) => getRuntime().roles.update(id, input),
    taskAccess: task => getRuntime().taskAccess(task), taskAccessBatch: tasks => getRuntime().taskAccessBatch(tasks), taskAccessBatchAsync: tasks => getRuntime().taskAccessBatchAsync(tasks), taskEntry: (id, options) => getRuntime().bindPlannedTask(id, options),
    relocateTask: (taskId, dirId, options) => getRuntime().relocateTask(taskId, dirId, options),
    workspaceGroup: workspace.group, isWorkspaceBusy: workspace.busy, contextSeed,
    prepareContext: (id, options) => owns(id) ? getRuntime().prepareContext(id, options) : null,
    contextSent: (...args) => getRuntime().contextSent(...args),
    contextComplete: (...args) => getRuntime().contextComplete(...args),
    close: () => {
      try { runtime?.independent?.stop(); } catch (_) {}
      if (separationHealTimer) { clearTimeout(separationHealTimer); separationHealTimer = null; }
      if (sweepTimer) { clearInterval(sweepTimer); sweepTimer = null; }
      store?.close();
    },
  };
}

const HOST_PATH = '/api/__host/task-shell';

function mountTaskShellHostRoute(app, options = {}) {
  if (!app || typeof app.post !== 'function') throw new TypeError('[task-shell-host] Express-compatible app is required');
  if (typeof options.getRuntime !== 'function') throw new TypeError('[task-shell-host] dependency missing: getRuntime');
  const isLocal = options.isLocal || require('../../src/native/binding').requestLocality.isLocalRequest;
  app.post(HOST_PATH, (req, res) => {
    if (!isLocal(req)) return res.status(404).json({ error: 'not found' });
    const body = req.body && typeof req.body === 'object' && !Array.isArray(req.body) ? req.body : {};
    return Promise.resolve().then(async () => {
      const call = (phase, entry) => getNative().taskShellHostCall(options, body, phase, entry);
      let result = call(0, null);
      if (result.taskMessage) {
        await result.value;
        const entry = await call(1, null).value;
        result = call(2, entry);
      }
      if (!result.known) return res.status(400).json({ error: 'unknown host operation' });
      const value = await result.value;
      return res.json({ ok: true, value: value === undefined ? null : value });
    }).catch(error => {
      const detail = cleanError(error), refusal = { code: detail.code, message: detail.message };
      if (error?.status !== undefined) refusal.status = error.status;
      if (Array.isArray(error?.conflicts)) refusal.conflicts = error.conflicts;
      if (error?.detail && typeof error.detail === 'object') refusal.detail = error.detail;
      if (error?.receiptId) Object.assign(refusal, { receiptId: error.receiptId, taskId: error.taskId, notDelivered: error.notDelivered === true });
      return res.json({ ok: false, error: refusal });
    });
  });
}

module.exports = { createTaskShellHost, mountTaskShellHostRoute, HOST_PATH };

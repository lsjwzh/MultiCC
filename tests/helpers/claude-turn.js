'use strict';

const assert = require('node:assert/strict');
const { createChatTurnEngine } = require('../../src/native/binding').chatTurnEngine;
const { createClaudeAdapter } = require('../../src/native/binding');
const { createTestChatHub } = require('./native-chat-hub');

// Drive the real host through admission, context composition, and adapter argv.
// Stop at buildInvocation, before any provider attempt or process can start.
module.exports = async function prepareTurn({ record, cwd, history = [], connected = false, text = 'hello',
  stopAtInvocation = true, hostDeps = {}, turnOptions = {} }) {
  const noop = () => {};
  const ok = () => ({ ok: true });
  let prepared;
  const errors = [];
  const { hub } = createTestChatHub();
  const adapter = createClaudeAdapter({
    resolveSessionWireModel: value => value,
    claudeDefaultModel: () => null,
    cliEffortLevel: () => null,
    normalizeEffort: () => null,
  });
  const engine = createChatTurnEngine({
    replay: hub,
    persistedSessions: new Map([[record.id, record]]),
    chatSessions: new Map(connected ? [[record.id, {
      cli: record.cli, chatTurnCount: history.filter(m => m.role === 'assistant').length,
      clients: hub.clientsOf(record.id), cwd,
    }]] : []),
    taskContextHost: {
      turnOptions: opts => opts, restore: () => null,
      beginTurn: () => ({ taskId: 'sdk-task', boundaryChanged: false }),
      messageMetadata: () => ({}),
    },
    loadChatHistory: () => history,
    isShuttingDown: () => false,
    cwdForSession: () => cwd,
    savePersistedSessionsBestEffort: noop,
    chatTurnPreparationRuntime: { claim: ok, settle: noop, markMessageDurable: ok },
    turnProgressHeartbeat: { stop: noop, start: noop },
    // Mirrors the host key composeMessage's deps reach for (takeBackgroundStopNote).
    // Its absence is not tolerated: the engine calls the accessor itself, so an
    // undefined one throws inside composeMessage and aborts the whole turn.
    getBackgroundTaskRuntime: () => ({
      hasProcessBackgroundTasks: () => false,
      takeStoppedNote: () => '',
      recordMainToolUseId: noop,
      markTaskOutputAwaiting: noop,
      handleEvent: noop,
      reapSessionShadows: () => [],
      listActiveBackgroundTasks: () => [],
    }),
    logger: { warn: noop, info: noop, error: noop },
    chatBroadcast: (_id, event) => { if (event.type === 'error') errors.push(event.error); },
    emitTurnOutcome: noop, classifyTurnEnd: noop, cancelClassify: noop,
    apiErrorHost: { cancelRetry: noop }, setTaskState: noop, appendChatMessage: () => true,
    userInputSignalHost: { beginTurn: noop }, ensureCurrentTask: noop,
    resetRoleTokenUsage: noop, getTaskState: () => ({}), emitRunningNotify: noop,
    setSessionStatus: noop, folderMemory: { resolveRolePrompt: () => null },
    MULTICC_IMG_HINT: '', pendingNotesFor: () => [], normalizeEffort: () => null,
    buildDispatchContextPrompt: () => '',
    autoProviderRuntime: { beginTurn: () => ({ initial: () => ({}) }) },
    providerRouterRuntime: {
      createBinding: () => ({ cli: record.cli, sessionId: record.id, model: record.model }),
      resolveSpawnEnv: () => ({}), getProviderSummary: () => null,
    },
    effectiveSessionModel: () => record.model,
    providerFor: () => ({ ...adapter, buildInvocation(envelope) {
      prepared = { envelope, invocation: adapter.buildInvocation(envelope) };
      if (stopAtInvocation) throw new Error('test stopped after real adapter invocation');
      return prepared.invocation;
    } }),
    ...hostDeps,
  });
  await engine.runChatTurn(record.id, text, { taskId: 'sdk-task', ...turnOptions });
  assert.ok(prepared, `host did not reach adapter invocation: ${errors.join('; ')}`);
  return prepared;
};

'use strict';

const fs = require('fs');
const native = require('./binding').getNative();
const os = require('os');
const path = require('path');
const crypto = require('crypto');
const tmux = require('./binding').tmux;

const EXPERIMENT_MODE = 'tui-chat-mirror';
const EXPERIMENT_ENV = 'MULTICC_EXPERIMENT_TUI_CHAT';

function isEnabled(value = process.env[EXPERIMENT_ENV]) {
  return value === '1' || value === 'true';
}

function ownsSession(record) {
  return !!record && record.experimentalMode === EXPERIMENT_MODE;
}

const validateExperimentalSession = native.tuiValidate;
const projectionPorts = { crypto };

function createTuiChatMirrorRuntime(options = {}) {
  const enabled = options.enabled === true;
  const records = options.records;
  const cwdForSession = options.cwdForSession;
  const providerFor = options.providerFor;
  const send = options.send;
  const setSessionStatus = options.setSessionStatus || (() => {});
  const saveBestEffort = options.saveBestEffort || (() => {});
  const logger = options.logger || console;
  const sessionsRoot = options.sessionsRoot
    || path.join(process.env.CODEX_HOME || path.join(os.homedir(), '.codex'), 'sessions');
  const timers = options.timers || { setInterval, clearInterval, setTimeout };
  const tmuxApi = options.tmux || tmux;
  const controllers = new Map();

  if (!(records instanceof Map)) throw new TypeError('tui chat mirror records Map is required');
  if (typeof cwdForSession !== 'function') throw new TypeError('tui chat mirror cwdForSession is required');
  if (typeof providerFor !== 'function') throw new TypeError('tui chat mirror providerFor is required');
  if (typeof send !== 'function') throw new TypeError('tui chat mirror send is required');

  function owns(record) {
    return enabled && ownsSession(record);
  }

  async function controllerFor(sessionId) {
    const record = records.get(sessionId);
    if (!record || !owns(record)) return null;
    let controller = controllers.get(sessionId);
    if (controller) return controller.ready;
    controller = createController({
      sessionId,
      record,
      cwd: cwdForSession(record),
      provider: providerFor(record),
      sessionsRoot,
      send,
      setSessionStatus,
      saveBestEffort,
      logger,
      timers,
      tmuxApi,
    });
    const entry = { controller, ready: null };
    controllers.set(sessionId, entry);
    entry.ready = Promise.resolve().then(() => controller.start()).then(() =>
      controllers.get(sessionId) === entry ? controller : null);
    try {
      return await entry.ready;
    } catch (error) {
      if (controllers.get(sessionId) === entry) controllers.delete(sessionId);
      controller.stop();
      throw error;
    }
  }

  async function admit(sessionId, text, options = {}) {
    const record = records.get(sessionId);
    if (!owns(record)) return null;
    const controller = await controllerFor(sessionId);
    return controller ? controller.admit(String(text || ''), options) : null;
  }

  async function handleWs(ws, req, urlObj) {
    const sessionId = urlObj.searchParams.get('session') || '';
    const record = records.get(sessionId);
    if (!record || !ownsSession(record)) return false;
    if (!enabled) {
      send(ws, { type: 'error', error: `${EXPERIMENT_MODE} is disabled on this server` });
      ws.close();
      return true;
    }
    try {
      const controller = await controllerFor(sessionId);
      if (controller) controller.attach(ws);
      else ws.close();
    } catch (error) {
      logger.error?.('tui_chat_mirror_attach_failed', {
        sessionId,
        error: publicError(error),
      });
      send(ws, { type: 'error', error: `实验 TUI 启动失败：${publicError(error)}` });
      ws.close();
    }
    return true;
  }

  function stop() {
    for (const entry of controllers.values()) entry.controller.stop();
    controllers.clear();
  }

  return Object.freeze({
    enabled,
    mode: EXPERIMENT_MODE,
    owns,
    admit,
    handleWs,
    stop,
  });
}

function createController({
  sessionId,
  record,
  cwd,
  provider,
  sessionsRoot,
  send,
  setSessionStatus,
  saveBestEffort,
  logger,
  timers,
  tmuxApi,
}) {
  const runtimeId = `${sessionId}-tui-mirror`;
  const clients = new Set();
  const history = native.tuiHistoryApi(projectionPorts);
  const rollout = new native.TuiRolloutReader(sessionsRoot, cwd, Date.now() - 10000);
  let hasRollout = false;
  let reading = false;
  let pollTimer = null;
  let readinessTimer = null;
  let ready = typeof tmuxApi.tmuxCapturePane !== 'function';
  let trustPending = false;
  let trustAnnounced = false;
  let injecting = false;
  let started = false;
  let stopped = false;
  let nativeSessionId = record.cliSessionId || null;
  const trustRequestId = `tui-trust:${sessionId}`;

  async function start() {
    if (started || stopped) return;
    if (!cwd || !fs.existsSync(cwd)) throw new Error('experimental session workspace is unavailable');
    if (!await tmuxApi.tmuxHasSession(runtimeId)) {
      if (stopped) return;
      const command = terminalCommand(provider, record);
      await tmuxApi.tmuxCreateSession(runtimeId, cwd, 120, 40, command, {});
    }
    await readRollout(false);
    if (stopped) return;
    pollTimer = timers.setInterval(() => readRollout(true).catch(() => {}), 250);
    readinessTimer = timers.setInterval(pollReadiness, 300);
    pollTimer.unref?.();
    readinessTimer.unref?.();
    pollReadiness();
    started = true;
  }

  async function pollReadiness() {
    if (stopped || ready || typeof tmuxApi.tmuxCapturePane !== 'function') return;
    let pane;
    try { pane = await tmuxApi.tmuxCapturePane(runtimeId); } catch { return; }
    if (stopped || ready) return;
    const status = native.tuiPaneStatus(String(pane || ''), hasRollout);
    if (status === 'ready') return markReady();
    if (status === 'trust') {
      trustPending = true;
      announceTrust();
      return;
    }
  }

  function markReady() {
    if (ready) return;
    ready = true;
    trustPending = false;
    broadcast({ type: 'system', message: '🧪 Codex TUI 已就绪，开始投递实验消息。' });
    flushInputQueue();
  }

  function announceTrust(target) {
    const payload = {
      type: 'user_input_required',
      requestId: trustRequestId,
      question: `实验 TUI 首次打开工作树，需要确认是否信任目录：${cwd}`,
      options: ['Yes, continue', 'No, quit'],
      allowMultiple: false,
    };
    if (target) send(target, payload);
    else if (!trustAnnounced) {
      trustAnnounced = true;
      broadcast(payload);
    }
  }

  async function readRollout(live) {
    if (stopped || reading) return;
    reading = true;
    try {
      const lines = await rollout.read(nativeSessionId);
      if (stopped || lines == null) return;
      hasRollout = true;
      if (!lines) return;
      for (const effect of history.consume(lines, live)) {
        if (effect.nativeId && !nativeSessionId) {
          nativeSessionId = record.cliSessionId = effect.nativeId;
          saveBestEffort('experiment.tui-chat-native-session');
        }
        if (effect.status) setSessionStatus(sessionId, { status: effect.status, currentFile: null });
        if (effect.frame) broadcast(effect.frame);
        if (effect.flush) timers.setTimeout(flushInputQueue, 100);
      }
    } finally { reading = false; }
  }

  async function admit(text, options = {}) {
    const admission = history.admit(text, options.clientMsgId, ready);
    if (admission.event) {
      broadcast(admission.event);
      flushInputQueue();
    }
    return admission.result;
  }

  async function flushInputQueue() {
    if (stopped || !ready || trustPending || injecting) return;
    const next = history.nextInput();
    if (next == null) return;
    injecting = true;
    try {
      await tmuxApi.tmuxWriteInput(runtimeId, next);
      await new Promise(resolve => timers.setTimeout(resolve, 150));
      if (stopped) return;
      await tmuxApi.tmuxWriteInput(runtimeId, '\r');
      if (stopped) return;
      history.injected();
      setSessionStatus(sessionId, { status: 'running', currentFile: null });
    } catch (error) {
      broadcast({ type: 'error', error: `实验消息注入 TUI 失败：${publicError(error)}` });
    } finally {
      injecting = false;
    }
  }

  async function answerTrust(ws, message) {
    const text = String(message.text || '').trim();
    const approved = /^(?:1|y|yes|yes,\s*continue|确认|继续)$/i.test(text);
    const denied = /^(?:2|n|no|no,\s*quit|取消|退出)$/i.test(text);
    if (!approved && !denied) {
      announceTrust(ws);
      return;
    }
    if (message.clientMsgId) {
      broadcast({
        type: 'session_queue',
        event: 'queued',
        queued: false,
        message: text,
        clientMsgId: message.clientMsgId,
        items: [],
        state: 'starting',
      });
    }
    await tmuxApi.tmuxWriteInput(runtimeId, approved ? '1' : '2');
    await new Promise(resolve => timers.setTimeout(resolve, 100));
    if (stopped) return;
    await tmuxApi.tmuxWriteInput(runtimeId, '\r');
    if (stopped) return;
    trustPending = false;
    trustAnnounced = false;
    if (!approved) {
      broadcast({ type: 'error', error: '用户拒绝信任实验工作树，TUI 未启动。' });
    }
  }

  function attach(ws) {
    clients.add(ws);
    ws.isAlive = true;
    ws.on('pong', () => { ws.isAlive = true; });
    send(ws, {
      type: 'system',
      subtype: 'init',
      cwd,
      session: sessionId,
      session_id: sessionId,
      cli: 'codex',
      is_streaming: history.running(),
      model: record.model || null,
      effectiveModel: record.model || null,
      effort: record.effort || null,
      effectiveEffort: record.effort || null,
      experimentalMode: EXPERIMENT_MODE,
    });
    send(ws, {
      type: 'system',
      message: '🧪 实验会话：Codex TUI 是唯一执行者，Chat 由原生 rollout 事件旁路投影。',
    });
    const messages = history.messages();
    if (messages.length) {
      send(ws, { type: 'chat_history', messages, hasMore: false });
    }
    if (trustPending) announceTrust(ws);
    ws.on('message', async raw => {
      try {
        if (stopped) return;
        const message = JSON.parse(raw.toString());
        if (message.type === 'ping') return send(ws, { type: 'pong' });
        if (ws._sharePerm === 'view') return;
        if (message.type === 'typing') return;
        if (message.type === 'cancel') {
          await tmuxApi.tmuxWriteInput(runtimeId, '\x03');
          return;
        }
        if (message.type === 'clear_history') {
          send(ws, { type: 'system', message: '实验会话以原生 TUI rollout 为事实源，暂不支持从 Chat 清空历史。' });
          return;
        }
        if (message.type === 'user_message' && message.text) {
          if (message.userInputRequestId === trustRequestId) {
            await answerTrust(ws, message);
            return;
          }
          await admit(message.text, { clientMsgId: message.clientMsgId });
        }
      } catch (error) {
        send(ws, { type: 'error', error: `实验消息投递失败：${publicError(error)}` });
      }
    });
    const detach = () => clients.delete(ws);
    ws.on('close', detach);
    ws.on('error', detach);
  }

  function broadcast(payload) {
    for (const client of clients) send(client, payload);
  }

  function stop() {
    stopped = true;
    if (pollTimer) timers.clearInterval(pollTimer);
    if (readinessTimer) timers.clearInterval(readinessTimer);
    pollTimer = null;
    readinessTimer = null;
    clients.clear();
  }

  return Object.freeze({ start, admit, attach, stop });
}

function terminalCommand(provider, record) {
  const base = provider && typeof provider.buildTerminalCmd === 'function'
    ? String(provider.buildTerminalCmd({ ...record, cliSessionId: null }))
    : 'codex';
  const flags = '--no-alt-screen --ask-for-approval never --sandbox workspace-write';
  return `${base} ${flags}`;
}

function findRolloutFile({ sessionsRoot, cwd, nativeSessionId, sinceMs }) {
  return native.tuiFind(sessionsRoot || '', cwd || '', nativeSessionId, sinceMs ?? 0);
}

function projectRecord(record, currentTurnId) {
  return native.tuiProject(projectionPorts, record, currentTurnId);
}

const readFirstLine = native.tuiFirstLine;

function publicError(error) {
  return String(error?.message || error || 'unknown error').split('\n')[0].slice(0, 300);
}

module.exports = {
  EXPERIMENT_ENV,
  EXPERIMENT_MODE,
  createTuiChatMirrorRuntime,
  findRolloutFile,
  isEnabled,
  ownsSession,
  projectRecord,
  readFirstLine,
  validateExperimentalSession,
};

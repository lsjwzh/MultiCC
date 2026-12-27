(function (root) {
  'use strict';
  function chatUrl(sessionId, options = {}) {
    if (!sessionId) throw new Error('session_required');
    const params = new URLSearchParams({ session: sessionId });
    if (options.external) params.set('external', options.external);
    if (options.air) params.set('air', '1');
    return `/chat.html?${params.toString()}`;
  }

  async function resolve({ sessionId, taskId, fetch, air = false }) {
    async function post(url, body) {
      const response = await fetch(url, { method: 'POST', headers: { 'Content-Type': 'application/json' },
        ...(body ? { body: JSON.stringify(body) } : {}) });
      let data;
      try { data = await response.json(); } catch (_) { data = { code: `HTTP ${response.status}` }; }
      if (!response.ok || data.ok === false) throw Object.assign(new Error(data.message || data.error || data.code || `HTTP ${response.status}`), {
        code: data.code, status: response.status,
      });
      return data;
    }
    // Ordinary session links already are the canonical full chat UI. Only a
    // task-board link needs resolving before the page can connect.
    if (!taskId) return null;
    const bound = await post(`/api/task-board/tasks/${encodeURIComponent(taskId)}/chat-session`);
    if (bound.readOnly) {
      const params = new URLSearchParams({ task: taskId, readOnly: '1' });
      if (air) params.set('air', '1');
      return `/chat.html?${params.toString()}`;
    }
    if (!bound.sessionId) throw new Error('chat_session_missing');
    sessionId = bound.sessionId;
    let shell;
    shell = await post('/api/task-shells', { sessionId });
    if (!shell.id) throw new Error('shell_missing');
    try {
      const task = await post(`/api/task-shells/${encodeURIComponent(shell.id)}/tasks/resolve`, { taskId });
      sessionId = task.sessionId || sessionId;
    } catch (error) {
      // During the brief merge-before-restart window the new static client can
      // meet the previous route table. The bound chat remains usable.
      if (!(error.status === 404 && error.code === 'HTTP 404')) throw error;
    }
    return chatUrl(sessionId, { air });
  }

  function createTransportAdapter(options = {}) {
    const rawSend = options.send || (() => false);
    const makeClientMsgId = options.makeClientMsgId || (() => `shell-${Date.now()}`);
    let enabled = false;
    let controlTurnId = null;
    // Live active turn identity eligible for cancel controls. Distinct from
    // `controlTurnId` / `pendingQuestionTurnId`, which can outlive a turn to
    // answer a pending question after `is_streaming` returns to false.
    let activeTurnId = null;
    let pendingQuestionTurnId = null;
    // 已经交给 socket、还没等到路由回执的那几条（浏览器 clientMsgId → 原文）。
    // 回执要回答两件事：这条是哪个浏览器身份，以及它所属的任务现在跑在哪个
    // 会话里 —— 所以在这之前它自己的回显只能压着（见下面 buffered）。但那是
    // 「压住回显」的理由，不是「压住下一条」的理由：服务端本来就有按会话的持久
    // FIFO，客户端再拦一道的结果只是把这条消息丢掉，还让 composer 把健康的
    // socket 报成断开、把刚清空的输入框又填回去。
    const awaiting = new Map();
    let buffered = [];
    let latestQueue = null;
    const receiptClients = new Map();

    function text(value) { return value == null ? '' : String(value); }

    function remapClient(message) {
      const id = message?.clientMsgId == null ? '' : String(message.clientMsgId);
      return id && receiptClients.has(id) ? { ...message, clientMsgId: receiptClients.get(id) } : message;
    }

    function historyRecords(message) {
      if (message?.type === 'chat_msg_meta') return message.message ? [message.message] : [];
      if (message?.type === 'chat_history' && Array.isArray(message.messages)) return message.messages;
      return [];
    }

    function recordsOf(message) {
      return [message, ...historyRecords(message), ...(message?.type === 'session_queue'
        ? [...(message.items || []), message.active].filter(Boolean) : [])];
    }

    function hasPendingUserMessage() {
      for (const pending of awaiting.values()) {
        if (pending?.type === 'user_message') return true;
      }
      return false;
    }

    function recordText(record) {
      if (!record || typeof record !== 'object') return '';
      if (typeof record.content === 'string') return record.content;
      if (typeof record.message === 'string') return record.message;
      if (record.message && typeof record.message === 'object' && typeof record.message.content === 'string') {
        return record.message.content;
      }
      if (typeof record.text === 'string') return record.text;
      return '';
    }

    // 一条事件只要带着还没认领的回执 id（服务端把 task-shell 的投递写成
    // clientMsgId = receipt.id），就不能现在放出去：不然它会先按回执 id 渲染
    // 一个气泡，回执到了再按浏览器 id 渲染第二个。
    //
    // 但只有「可能属于本标签页刚发出去的 user_message」才需要暂存：
    // - `chat_history` 是权威全量页，里面常含早先页面的 sr_ 历史，绝不能被挡住；
    // - 仅有 `cancel` 在途时不会产生用户消息回执，绝不能阻塞 FIFO 接续的
    //   `chat_msg_meta` / `session_queue`；
    // - 如果事件自带文本且与任何在途 user_message 的文本都不匹配（说明它来自
    //   更早排队的 FIFO 或其他标签页，本标签页永远不会收到它的 task_shell_routed），
    //   也应立刻放行，不能永久卡死在 buffered 里。
    function unmappedReceipt(event) {
      if (!hasPendingUserMessage()) return false;
      const unmapped = recordsOf(event).filter(record => {
        const id = text(record?.clientMsgId);
        return id.startsWith('sr_') && !receiptClients.has(id);
      });
      if (!unmapped.length) return false;
      if (event?.type === 'chat_history') return true;
      const pendingTexts = new Set();
      for (const pending of awaiting.values()) {
        if (pending?.type === 'user_message' && typeof pending.text === 'string') {
          pendingTexts.add(pending.text);
        }
      }
      if (!pendingTexts.size) return true;
      return unmapped.some(record => {
        const body = recordText(record);
        return !body || pendingTexts.has(body);
      });
    }

    function remap(message) {
      const mapped = remapClient(message);
      // The renderer matches the admission bubble against the committed record,
      // not its envelope. Reconnect history must use that same browser identity.
      if (message?.type === 'chat_msg_meta' && message.message) {
        return { ...mapped, message: remapClient(message.message) };
      }
      if (message?.type === 'chat_history' && Array.isArray(message.messages)) {
        return { ...mapped, messages: message.messages.map(remapClient) };
      }
      if (message?.type === 'session_queue') {
        return { ...mapped, items: (message.items || []).map(remapClient),
          ...(message.active ? { active: remapClient(message.active) } : {}) };
      }
      return mapped;
    }

    function drainBuffered() {
      const events = [];
      buffered = buffered.filter(event => {
        if (event.type === 'session_queue' && event !== latestQueue
            && event.queued !== false && event.event !== 'started' && event.event !== 'claimed') {
          return false;
        }
        if (unmappedReceipt(event)) return true;
        events.push(remap(event));
        return false;
      });
      return events;
    }

    function cleanTurnId(value) {
      return typeof value === 'string' && value.trim() ? value.trim() : null;
    }

    function ingest(message) {
      const incomingTurnId = cleanTurnId(message?.turnId);
      if (incomingTurnId) controlTurnId = incomingTurnId;
      if (message?.type === 'system' && message.subtype === 'init' && 'is_streaming' in message) {
        enabled = message.taskShell === true;
        if ('activeTurnId' in message) {
          activeTurnId = cleanTurnId(message.activeTurnId);
        } else {
          activeTurnId = message.is_streaming === true ? incomingTurnId : null;
        }
      } else if (['stream_start', 'message_start', 'provider_route_event', 'stream_event'].includes(message?.type)) {
        if (incomingTurnId) activeTurnId = incomingTurnId;
      } else if (message?.type === 'stream_end' || message?.type === 'result') {
        if (!incomingTurnId || !activeTurnId || incomingTurnId === activeTurnId) {
          activeTurnId = null;
        }
      } else if (message?.type === 'user_input_required') {
        pendingQuestionTurnId = incomingTurnId || controlTurnId;
      } else if (message?.type === 'user_input_resolved') {
        pendingQuestionTurnId = null;
      }
      if (message?.type === 'session_queue') latestQueue = message;
      if (unmappedReceipt(message)) { buffered.push(message); return { events: [] }; }
      if (message?.type === 'task_shell_routed') {
        const receiptId = text(message.receiptId);
        const clientMsgId = text(message.clientMsgId);
        if (receiptId && clientMsgId) {
          receiptClients.set(receiptId, clientMsgId);
          awaiting.delete(clientMsgId);
        }
        // 只放行这一份回执认领过的：还在等自己回执的那些继续压着，否则它们会
        // 先用回执 id 露面。
        const events = drainBuffered();
        // Receipt mapping can release an older queue frame after a newer
        // claimed/started frame. Finish with the latest snapshot, including
        // nested identities, so an ACK never resurrects a departed FIFO row.
        if (latestQueue && !unmappedReceipt(latestQueue)) {
          events.push(remap({ ...latestQueue, event: 'snapshot' }));
        }
        return { events, routeSessionId: message.sessionId ? String(message.sessionId) : '' };
      }
      if (message?.type === 'error' && awaiting.has(text(message.clientMsgId))) {
        const errClientId = text(message.clientMsgId);
        const pending = awaiting.get(errClientId);
        const receiptId = text(message.receiptId);
        awaiting.delete(errClientId);
        const failedReceipt = receiptId.startsWith('sr_') ? receiptId : `sr_${receiptId}`;
        // A reconnect page may contain older, unmapped receipts. A failed new
        // send must not discard those already committed messages.
        const events = [];
        buffered = buffered.filter(event => {
          const ids = recordsOf(event).map(record => text(record?.clientMsgId));
          // 这条没能投出去：它自己的回显（按回执 id 认）直接丢掉。
          if (receiptId && ids.includes(failedReceipt)) return false;
          // 落库的权威历史以及不再受 awaiting 阻塞的缓冲事件照放行。
          if (['chat_msg_meta', 'chat_history'].includes(event.type) || !unmappedReceipt(event)) {
            events.push(remap(event));
            return false;
          }
          return true;
        });
        // A cancel that raced with turn completion / advancement is already
        // settled on the server; suppress raw stale_control error noise.
        if (pending?.type === 'cancel' && message.code === 'stale_control') {
          return { events };
        }
        return { events: [...events, remap(message)] };
      }
      return { events: [remap(message)] };
    }

    function send(payload) {
      if (!enabled || !['user_message', 'cancel'].includes(payload?.type)) return rawSend(payload);
      const message = { ...payload, taskShell: true };
      if (message.type === 'cancel') {
        if (!activeTurnId) return false;
        for (const pending of awaiting.values()) {
          if (pending?.type === 'cancel' && pending.turnId === activeTurnId) return true;
        }
        message.turnId = activeTurnId;
        message.clientMsgId = message.clientMsgId || makeClientMsgId();
      } else if (message.userInputRequestId) {
        const answerTurnId = pendingQuestionTurnId || controlTurnId;
        if (!answerTurnId) return false;
        message.turnId = answerTurnId;
      }
      const clientMsgId = text(message.clientMsgId);
      awaiting.set(clientMsgId, message);
      try {
        if (rawSend(message)) return true;
      } catch (error) {
        awaiting.delete(clientMsgId);
        throw error;
      }
      // socket 没接（返回 false）：这条没出去，别留成在途。
      awaiting.delete(clientMsgId);
      return false;
    }

    // 重连后把还没回执的那几条按原顺序重放一遍：每条都带着自己的 clientMsgId，
    // 服务端按回执 id 去重，重放安全。
    function replayPending() {
      let resent = false;
      for (const message of awaiting.values()) {
        try { if (rawSend(message)) resent = true; } catch (_) { /* 留着下次重连再试 */ }
      }
      return resent;
    }
    function state() {
      const first = awaiting.values().next();
      return { enabled, controlTurnId, activeTurnId, pending: first.done ? null : { ...first.value } };
    }
    return Object.freeze({ ingest, replayPending, send, state });
  }

  function createShellView({ sourceSessionId, taskId = null, disabled = false, request, onSession = () => {}, onTarget = () => {} }) {
    let shellId = null, activeSessionId = sourceSessionId, unsupported = disabled || !sourceSessionId;
    let opening = null;
    // The shell's input cursor as a display handle: which task the next message
    // goes to ("下一条发给 #ABCD"). A read of the scope response, never a
    // second request, and never a change to where a message is delivered.
    let target = null;
    async function prepare() {
      if (unsupported) return activeSessionId;
      if (!shellId) {
        opening ||= request('/api/task-shells', { method: 'POST', json: { sessionId: sourceSessionId } });
        try { shellId = (await opening).id; }
        catch (error) {
          opening = null;
          if (error.code === 'unsupported_source' || error.payload?.code === 'unsupported_source') {
            unsupported = true; return activeSessionId;
          }
          throw error;
        }
      }
      const scope = await request(`/api/task-shells/${encodeURIComponent(shellId)}/chat`);
      activeSessionId = scope.activeSessionId;
      target = { taskId: scope.taskId || null, code: scope.taskShortCode || '' };
      root.MultiCCTaskArtifacts?.setScope({ shellId });
      onSession(activeSessionId);
      onTarget(target);
      return activeSessionId;
    }
    function record(message, origin = activeSessionId) {
      if (!message || message.sourceSessionId || !message.id) return message;
      return { ...message, id: `${origin}:${message.id}`, sourceSessionId: origin, sourceMessageId: message.id };
    }
    function event(message) {
      if (!shellId) return message;
      const origin = message.sourceSessionId || activeSessionId;
      if (message.type === 'chat_msg_meta') return { ...record(message, origin), message: record(message.message, origin) };
      if (['chat_history', 'chat_history_reset', 'chat_history_annotation'].includes(message.type)) {
        return { ...message, messages: (message.messages || []).map(m => record(m, origin)) };
      }
      if (message.type === 'chat_msg_deleted') return { ...message, id: `${origin}:${message.id}` };
      return message;
    }
    return { prepare, event, get shellId() { return shellId; }, get activeSessionId() { return activeSessionId; },
      get target() { return target; },
      historyUrl: () => disabled && taskId ? `/api/task-shell-tasks/${encodeURIComponent(taskId)}/history`
        : shellId ? `/api/task-shells/${encodeURIComponent(shellId)}/history`
        : `/api/sessions/${encodeURIComponent(activeSessionId)}/history` };
  }

  function loadAirFrameSrc(frame, { taskId, entry, openEntry, tasks, fetch: fetchFn, isCurrent, onStale } = {}) {
    const scoped = target => root.MultiCCMachineScope?.navigation ? root.MultiCCMachineScope.navigation(target) : target;
    const fallbackUrl = scoped(`/chat.html?task=${encodeURIComponent(taskId)}&air=1`);
    let knownSession = '';
    if (taskId) {
      if (entry?.task?.id === taskId && !entry.readOnly && entry.sessionId) knownSession = String(entry.sessionId);
      else if (openEntry?.taskId === taskId && !openEntry.readOnly && openEntry.sessionId) knownSession = String(openEntry.sessionId);
      else {
        const item = (tasks || []).find(candidate => candidate?.id === taskId);
        if (item && !item.readOnly && typeof item.sessionId === 'string' && item.sessionId) knownSession = item.sessionId;
      }
    }
    if (knownSession) {
      frame.src = scoped(chatUrl(knownSession, { air: true }));
      return;
    }
    void resolve({ sessionId: '', taskId, fetch: fetchFn, air: true }).then(resolvedUrl => {
      if (typeof isCurrent === 'function' && !isCurrent()) {
        if (typeof onStale === 'function') onStale();
        return;
      }
      frame.src = resolvedUrl ? scoped(resolvedUrl) : fallbackUrl;
    }).catch(() => {
      if (typeof isCurrent === 'function' && !isCurrent()) {
        if (typeof onStale === 'function') onStale();
        return;
      }
      frame.src = fallbackUrl;
    });
  }

  const api = { chatUrl, createTransportAdapter, createShellView, loadAirFrameSrc, resolve };
  if (typeof module !== 'undefined' && module.exports) module.exports = api;
  root.MultiCCChatShellEntry = api;
})(typeof window !== 'undefined' ? window : globalThis);

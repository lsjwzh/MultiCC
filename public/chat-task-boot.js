'use strict';

function shellMessageOwner(element) {
  if (element.dataset.sourceSessionId && element.dataset.sourceMessageId) {
    return { sessionId: element.dataset.sourceSessionId, messageId: element.dataset.sourceMessageId };
  }
  const id = element.dataset.msgId || '';
  const split = shellChatView.shellId ? id.indexOf(':') : -1;
  return split < 0 ? { sessionId: _sessionName, messageId: id }
    : { sessionId: id.slice(0, split), messageId: id.slice(split + 1) };
}

// 分享页启动：同一个渲染器，只按分享的权限收敛。
//
// 页面的权限来自 /api/share/<token>/entry，所以启动比普通页多一步等待 —— 等不到
// 答复就不连接、不发消息（chat-share-mode.js 只认答复，不猜）。三种拿不到权限的
// 情况（要密码 / 链接失效 / 这次没问到）都是覆盖层，页面本身不做第二套错误界面。
async function bootShareEntry() {
  const share = window.MultiCCShareMode;
  const resolved = await share.prepare();
  share.applyChrome();
  share.mountOverlay();
  if (resolved.state !== 'ok') {
    statusEl.textContent = resolved.state === 'locked' ? '需要访问密码'
      : resolved.state === 'gone' ? '链接无效' : '暂时打不开';
    statusEl.className = resolved.state === 'error' ? 'error' : '';
    return;
  }
  updateTabIdentity(resolved.label || '分享会话', resolved.label || resolved.token);
  document.title = `${resolved.label || '分享会话'} — MultiCC`;
  resetHistoryPagination();
  chatHistoryView.clearMessages();
  if (resolved.type === 'messages') {
    // 消息快照是一次性内容：没有活会话，没有 WS，也没有下一页。
    applyHistoryPlan(chatHistoryStore.acceptHistory({ messages: resolved.messages, hasMore: false }, []));
    addSystemMsg('这是分享的消息快照（只读）。');
    statusEl.textContent = '消息快照';
    statusEl.className = '';
    return;
  }
  addSystemMsg(resolved.access === 'operate'
    ? '这是分享的会话，你可以继续对话。'
    : '这是分享的会话（只读）。');
  // 和普通页同一条启动路径（含可见性/网络恢复后的重连），只是推迟到权限确定之后。
  chatTransport.startLifecycle();
}

// Task-board links resolve their bound execution once, then use the exact same
// full chat renderer as every ordinary conversation. Task-shell routing is a
// transport concern and must never replace the UI.
// 归属调整（P1）：模块本身不认任何页面状态，作用域、HTTP 和重绘都从这里接。
// 这走的是写路径，所以分享页与只读页根本不挂载。
// Re-attribution can be decided from another tab, and the broadcast that says so
// reaches this tab too: two refreshes racing would clear and repaint the same
// page twice. Concurrent callers therefore share one pass, with a single
// follow-up when a change arrived while it was running.
let _shellHistoryRefresh = null;
let _shellHistoryRefreshAgain = false;
function refreshShellHistory() {
  if (_shellHistoryRefresh) { _shellHistoryRefreshAgain = true; return _shellHistoryRefresh; }
  _shellHistoryRefresh = refreshShellHistoryOnce().then(() => {
    _shellHistoryRefresh = null;
    if (_shellHistoryRefreshAgain) { _shellHistoryRefreshAgain = false; return refreshShellHistory(); }
    return undefined;
  });
  return _shellHistoryRefresh;
}

async function refreshShellHistoryOnce() {
  try {
    const url = withToken(`${shellChatView.historyUrl()}?historyScope=${HISTORY_ARCHIVE ? 'archive' : 'display'}&limit=50`);
    const page = await chatApi.json(url);
    // 归属变了，分页锚点和任务徽标都要按新归属重建：重新取当前页比在本地
    // 逐条改 DOM 更省事，也不会和分页游标脱节。
    resetHistoryPagination();
    chatHistoryView.clearMessages();
    applyHistoryPlan(chatHistoryStore.acceptHistory(page, []));
    void chatTaskIndex?.reload?.();
  } catch (error) {
    dbg('history', `task attribution refresh failed: ${error.message}`);
  }
}

function mountTaskAttribution() {
  if (SHARE_MODE || isReadOnly()) return null;
  return window.MultiCCTaskAttribution?.createController({
    document, messagesEl, translate: tt,
    request: (method, path, body) => chatApi.json(withToken(path), { method, json: body }),
    scope: async () => {
      try { await shellChatView.prepare(); } catch (_) {}
      if (!shellChatView.shellId) throw new Error(tt('taskAttributionNoShell'));
      return { shellId: shellChatView.shellId };
    },
    loadIndex: shellId => chatApi.json(withToken(
      `/api/task-shells/${encodeURIComponent(shellId)}/task-index?includeEmpty=1`)),
    loadSuggestions: shellId => chatApi.json(withToken(
      `/api/task-shells/${encodeURIComponent(shellId)}/attribution-decisions`)),
    // 手选多轮的排队行与归属建议同屏：关掉面板也还能找回来并取消。
    loadOperations: shellId => chatApi.json(withToken(
      `/api/task-shells/${encodeURIComponent(shellId)}/task-operations`)),
    // 「这个任务更适合放在某目录」的目录名来自页面已有的目录清单，不另造数据源。
    loadDirectories: () => chatApi.json(withToken('/api/directories')),
    // 迁移成功后的落点：任务已经属于新目录，刷新历史后请外壳换到新目录
    // （Air 里是父窗口的地址；独立聊天页直接落到 /air）。先让成功提示露个脸。
    onRelocated: ({ dirId, taskId }) => {
      void refreshShellHistory();
      const targetUrl = `/air?dir=${encodeURIComponent(dirId)}&task=${encodeURIComponent(taskId)}`;
      const url = window.MultiCCMachineScope?.navigation(targetUrl) || targetUrl;
      let target = null;
      try { target = window.parent && window.parent !== window ? window.parent.location : null; } catch (_) { target = null; }
      setTimeout(() => {
        try { (target || window.location).replace(url); } catch (_) { window.location.href = url; }
      }, 1200);
    },
    makeId: () => newClientMsgId(),
    // 独立继续是写路径：确认后由服务端持有请求，页面只是发起者。
    confirmContinue: message => _chatConfirm(message, { okText: tt('taskAttributionContinue') }),
    onApplied: () => refreshShellHistory(),
    onExternalApply: () => void refreshShellHistory(),
    report: error => dbg('history', `task attribution failed: ${error.message}`),
  }) || null;
}

async function bootChatEntry() {
  if (window.MultiCCShareMode?.active()) return bootShareEntry();
  if (_params.get('readOnly') === '1') {
    for (const id of ['input-bar', 'pre-input-bar', 'pending-user-input-card']) {
      const element = document.getElementById(id);
      if (element) element.style.display = 'none';
    }
    document.body.classList.add('chat-read-only');
    try {
      const response = await window.fetch(`/api/task-shell-tasks/${encodeURIComponent(_taskId)}/history?limit=50&historyScope=archive`, { cache: 'no-store' });
      const snapshot = await response.json().catch(() => ({}));
      if (!response.ok || snapshot.ok === false) throw new Error(snapshot.message || snapshot.error || snapshot.code || `HTTP ${response.status}`);
      updateTabIdentity(snapshot.task?.title || _taskId, _taskId);
      // Read-only tasks have no socket to deliver system/init and its cwd.
      if (snapshot.execution?.cwd) updateCwdDisplay(snapshot.execution.cwd);
      resetHistoryPagination(); chatHistoryView.clearMessages();
      applyHistoryPlan(chatHistoryStore.acceptHistory(snapshot, []));
      const queue = snapshot.execution?.queue || {};
      window.MultiCCChatSessionQueue?.render(queue.queued || [], queue, document);
      const classify = snapshot.execution?.classify;
      if (classify?.state) renderAuxClassify(classify.goal, classify.phase, classify.state, '', {
        goalState: classify.goalState || null,
        cancelledAt: classify.cancelledAt || null,
        cancelReason: classify.cancelReason || null,
      });
      // 与 WS task_state 同一份落盘信封：只读页重开同样重画上次的 API 异常
      // 横幅；仅用户主动停止的轮次不算故障，不画。
      const cancelReason = String(classify?.cancelReason || '').trim();
      const isUserCancelled = Boolean(classify?.cancelledAt)
        && (!cancelReason || cancelReason === 'user_cancelled');
      if (classify?.apiError && !isUserCancelled && typeof renderApiError === 'function') {
        renderApiError(classify.apiError);
      }
      window.MultiCCTaskArtifacts?.setScope({ taskId: _taskId });
      statusEl.textContent = '只读历史'; statusEl.className = '';
    } catch (error) {
      addSystemMsg(error.message); statusEl.textContent = error.message; statusEl.className = 'error';
    }
    return;
  }
  // chat.js's transport sees the server's attribution broadcast; the controller
  // that can react to it lives here, so hand it over instead of guessing scope.
  window.MultiCCTaskAttributionRuntime = mountTaskAttribution();
  if (!_taskId) {
    connect();
    return;
  }
  try {
    const target = await window.MultiCCChatShellEntry.resolve({
      sessionId: _sessionName, taskId: _taskId, fetch: window.fetch.bind(window),
      air: _params.get('air') === '1',
    });
    if (target) {
      // The resolver may return a read-only task entry without a session.
      // Preserve that route and its parameters instead of rebuilding a chat URL.
      const url = new URL(target, location.href);
      if (_params.get('external')) url.searchParams.set('external', _params.get('external'));
      location.replace(window.MultiCCMachineScope?.navigation(url.href) || url.href);
    } else connect();
  } catch (error) {
    addSystemMsg(error.message);
    statusEl.textContent = error.message;
    statusEl.className = 'error';
  }
}

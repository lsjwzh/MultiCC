(function (root) {
  'use strict';
  function syncPrompt() {
    return '请同步本会话的工作区到所属工作目录的最新本地基分支，并解决同步冲突。\n'
      + '只在当前会话自己的 worktree 操作，不修改主工作区。执行时重新确认工作区、基分支、Git 状态及是否已有 merge/rebase；有未完成同步则先检查并解决。\n'
      + '保留所有未提交、未跟踪文件和独有提交，必要时先建立可恢复的备份或提交；不要使用 reset --hard、clean、强制覆盖或丢弃无法证明已合入的改动。\n'
      + '确认没有其他 Git 操作或写入者并发后，优先使用 fast-forward 或 rebase 将当前分支变基到最新基分支（仅在必要时考虑 merge），结合双方意图解决冲突，不盲选 ours/theirs。无法判断归属或冲突含义时保留现场并说明阻碍。\n'
      + '完成后运行与改动相关的检查，核验 git status --short 和 HEAD...基分支 的 ahead/behind，确认 behind 为 0；如仍有 ahead 或保留的改动请说明。报告同步结果后继续原任务。';
  }

  function create({ document, getSession, getShell, readOnly, request, notice, translate, onClick }) {
    // Every string below goes through the page's t() (i18n.js); the injected
    // translator is the only source of language, so a Node caller that has no
    // page global must pass its own.
    const tr = (key, params) => (typeof translate === 'function' ? translate(key, params) : key);
    // The affordance renders into every live container that currently needs it:
    // the worktree status row (when behind/reclaimed/conflicted) and the conflict
    // banner (alongside 放弃/继续). Containers dropped from the DOM or explicitly
    // unmounted are pruned so clean status rows stay uncluttered.
    // A container may claim the button's id — the status row does, because ids
    // must stay unique per document.
    let busy = false, retry = null;
    let action = typeof onClick === 'function' ? onClick : null;
    const bars = new Map();

    function render(container, buttonId) {
      if (container) bars.set(container, buttonId || bars.get(container) || '');
      for (const [bar, id] of bars) {
        if (!bar.isConnected) { bars.delete(bar); continue; }
        let button = bar.querySelector('.worktree-force-sync-btn');
        if (!button && !readOnly()) {
          button = document.createElement('button');
          button.className = 'worktree-force-sync-btn'; button.type = 'button';
          if (id) button.id = id;
          button.title = tr('worktreeForceSyncTitle');
          button.onclick = trigger; bar.appendChild(button);
        }
        if (button) {
          button.disabled = busy;
          button.textContent = busy ? tr('worktreeForceSyncSending')
            : retry ? tr('worktreeForceSyncRetry') : tr('worktreeForceSync');
        }
      }
    }

    function unmount(container) {
      if (!container) return;
      bars.delete(container);
      const button = container.querySelector('.worktree-force-sync-btn');
      if (button) button.remove();
    }

    async function sendPrompt() {
      const sessionId = getSession(), shellId = getShell();
      if (!sessionId || !shellId) { notice(tr('worktreeForceSyncNoSession')); return; }
      try {
        const scope = await request(`/api/task-shells/${encodeURIComponent(shellId)}/chat`);
        if (!scope.taskId || scope.activeSessionId !== sessionId || getSession() !== sessionId) {
          throw new Error(tr('worktreeForceSyncChanged'));
        }
        // Reuse the receipt key after a lost response. A polling refresh or
        // double click must not start an extra synchronization turn.
        if (!retry || retry.taskId !== scope.taskId) retry = { taskId: scope.taskId,
          body: { text: syncPrompt(), intent: 'work', clientMsgId: `worktree-sync-${root.crypto?.randomUUID?.() || Date.now().toString(36) + '-' + Math.random().toString(36).slice(2)}` } };
        const result = await request(`/api/task-shell-tasks/${encodeURIComponent(retry.taskId)}/messages`, {
          method: 'POST', json: retry.body,
        });
        if (result.ok === false) throw new Error(result.error || result.code || tr('worktreeForceSyncSendFailed'));
        retry = null;
        notice(result.decision === 'queued'
          ? tr('worktreeForceSyncSentQueued')
          : tr('worktreeForceSyncSent'));
      } catch (error) { notice(tr('worktreeForceSyncFailed', { error: error.message })); }
    }

    async function runExclusive(fn) {
      if (busy || readOnly()) return;
      busy = true; render();
      try { return await fn(); }
      finally { busy = false; render(); }
    }

    function send() {
      return runExclusive(sendPrompt);
    }

    function trigger() {
      return runExclusive(() => (typeof action === 'function'
        ? action({ send: sendPrompt, hasRetry: () => !!retry })
        : sendPrompt()));
    }

    function setAction(handler) {
      action = typeof handler === 'function' ? handler : null;
    }

    return {
      render,
      unmount,
      send,
      trigger,
      setAction,
      hasRetry: () => !!retry,
      isBusy: () => busy,
    };
  }
  const api = { create, syncPrompt };
  if (typeof module !== 'undefined' && module.exports) module.exports = api;
  root.MultiCCWorktreeSync = api;
})(typeof window !== 'undefined' ? window : globalThis);

// 「升档 / 降档」一次性智能重判按钮。
//
// 只在智能池（全局智能 / 智能切换）的胶囊旁出现：点一下升档或降档，下一次
// 智能判定把任务需求整体挪一格（跳过 24h 缓存锁），用完即清。DOM、点击与
// PATCH 都在这里，air.js 只负责在同步时把它画一次并递进配置。
(function () {
  'use strict';

  const QUICK_ID = 'quick-tier-nudge';
  const TASK_ID = 'air-tier-nudge';

  const tt = (key, fallback) => {
    const value = window.t ? window.t(key) : '';
    return value && value !== key ? value : fallback;
  };

  function isSmart(selection) {
    if (!selection || selection.mode !== 'auto') return false;
    const routing = selection.routing || {};
    return routing.provider === 'smart' || routing.tiering === 'intelligence';
  }

  // 同一个胶囊在「新任务」与「任务对话」两处渲染：两半按钮只建一次。
  function fill(pill) {
    if (pill.dataset.ready === '1') return;
    const doc = pill.ownerDocument;
    const make = (dir, labelKey, label, titleKey, title) => {
      const button = doc.createElement('button');
      button.type = 'button';
      button.dataset.nudge = dir;
      button.textContent = tt(labelKey, label);
      button.title = button.ariaLabel = tt(titleKey, title);
      return button;
    };
    const sep = doc.createElement('span');
    sep.className = 'mc-composer__pill-nudge-sep';
    sep.setAttribute('aria-hidden', 'true');
    pill.replaceChildren(
      make('up', 'airTierNudgeUp', '↑ 升档', 'airTierNudgeUpTitle', '下一次智能判定升一档（一次性）'),
      sep,
      make('down', 'airTierNudgeDown', '↓ 降档', 'airTierNudgeDownTitle', '下一次智能判定降一档（一次性）'),
    );
    pill.dataset.ready = '1';
  }

  function paint(pill, armed, disabled) {
    pill.hidden = false;
    pill.classList.toggle('is-armed', !!armed);
    for (const button of pill.querySelectorAll('button[data-nudge]')) {
      button.setAttribute('aria-pressed', button.dataset.nudge === armed ? 'true' : 'false');
      button.disabled = !!disabled;
    }
  }

  function hide(pill) {
    pill.hidden = true;
    pill.classList.remove('is-armed');
  }

  window.MultiCCAirTierNudge = {
    create({ api, refreshEntry, rerender, directoryId }) {
      let quick = null;
      let quickPill = null;
      let taskPill = null;
      let taskCtx = { sessionId: null, current: null, readOnly: true };

      function ensureQuick() {
        if (quickPill && quickPill.isConnected) return quickPill;
        quickPill = document.getElementById(QUICK_ID);
        if (!quickPill) return null;
        fill(quickPill);
        if (quickPill.dataset.wired !== '1') {
          quickPill.dataset.wired = '1';
          quickPill.addEventListener('click', event => {
            const button = event.target.closest?.('button[data-nudge]');
            if (!button || button.disabled || !directoryId()) return;
            quick = quick === button.dataset.nudge ? null : button.dataset.nudge;
            rerender();
          });
        }
        return quickPill;
      }

      function ensureTask(doc, row) {
        // 对话帧每个任务都会整个换一份 document：旧的元素即使 isConnected 也
        // 早已不在页面上，必须按 ownerDocument 认新鲜度。
        if (taskPill && taskPill.ownerDocument === doc) return taskPill;
        taskPill = doc.getElementById(TASK_ID);
        if (taskPill) return taskPill;
        taskPill = doc.createElement('span');
        taskPill.id = TASK_ID;
        taskPill.className = 'mc-composer__pill mc-composer__pill--nudge';
        taskPill.hidden = true;
        fill(taskPill);
        const role = doc.getElementById('air-role-pill');
        if (role) role.before(taskPill);
        else row.append(taskPill);
        taskPill.addEventListener('click', async event => {
          const button = event.target.closest?.('button[data-nudge]');
          if (!button || button.disabled) return;
          const { sessionId, current, readOnly } = taskCtx;
          if (!sessionId || readOnly) return;
          const next = current === button.dataset.nudge ? null : button.dataset.nudge;
          button.disabled = true;
          try {
            await api(`/api/sessions/${encodeURIComponent(sessionId)}`, { smartTierNudge: next }, 'PATCH');
            await refreshEntry();
          } catch (_) {
            // 失败的点击不留下假状态；下一次同步会把服务端的真实值画回来。
          } finally {
            button.disabled = false;
          }
        });
        return taskPill;
      }

      return {
        // 新任务输入框：selection 取自 quickRuntime.providerSelection。
        renderQuick(selection, disabled) {
          const pill = ensureQuick();
          if (!pill) return;
          if (!isSmart(selection)) {
            quick = null;
            hide(pill);
            return;
          }
          paint(pill, quick, disabled);
        },
        collectQuick(runtime) {
          if (quick) runtime.smartTierNudge = quick;
        },
        resetQuick() {
          quick = null;
          const pill = ensureQuick();
          if (pill) paint(pill, null, !directoryId());
        },
        // 任务对话输入框：row 是 iframe 里的胶囊带。
        renderTask({ doc, row, selection, record, sessionId, readOnly }) {
          if (!doc || !row) return;
          const pill = ensureTask(doc, row);
          if (!pill) return;
          taskCtx = {
            sessionId: sessionId || null,
            current: (record && record.smartTierNudge) || null,
            readOnly: !sessionId || !!readOnly,
          };
          if (!taskCtx.sessionId || !isSmart(selection)) {
            hide(pill);
            return;
          }
          paint(pill, taskCtx.current, taskCtx.readOnly);
        },
      };
    },
  };
})();

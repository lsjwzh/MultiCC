'use strict';

// Live execution progress card rendered inside an active assistant bubble so
// long-running CLI turns surface their current stage, concise thinking summary,
// and concrete tool actions + verification outcomes while running, and remain
// as a settled turn summary with the "说人话" button after completion.
(function attachChatTurnProgress(root, factory) {
  const api = factory();
  if (typeof module === 'object' && module.exports) module.exports = api;
  if (root) root.MultiCCChatTurnProgress = api;
})(typeof window !== 'undefined' ? window : globalThis, function createApi() {
  const FMT = (typeof window !== 'undefined' && window.MultiCCFormat)
    || (typeof globalThis !== 'undefined' && globalThis.MultiCCFormat)
    || (typeof require === 'function' ? require('./shared/format.js') : null);

  const STATUS_ICONS = Object.freeze({
    running: '▶',
    done: '✓',
    failed: '✕',
  });

  function asText(value) {
    if (typeof value === 'string') return value;
    if (value == null) return '';
    return String(value);
  }

  function directChildByClass(parent, className) {
    for (const child of Array.from(parent?.children || [])) {
      if (child?.classList && child.classList.contains(className)) return child;
    }
    return null;
  }

  function formatDuration(ms) {
    const n = Number(ms);
    if (!Number.isFinite(n) || n <= 0) return '';
    if (FMT && typeof FMT.formatDuration === 'function') return FMT.formatDuration(n);
    if (n < 1000) return `${Math.round(n)}ms`;
    return `${(n / 1000).toFixed(1)}s`;
  }

  function normalizeProgress(raw) {
    if (!raw || typeof raw !== 'object') return null;
    const entries = Array.isArray(raw.entries) ? raw.entries.filter(e => e && typeof e === 'object') : [];
    const thought = asText(raw.thought).trim();
    const totalTools = Number(raw.totalTools) || 0;
    if (!entries.length && !thought && totalTools <= 0) return null;
    return {
      phase: asText(raw.phase || 'running'),
      stageLabel: asText(raw.stageLabel || '正在执行'),
      totalTools,
      completedTools: Number(raw.completedTools) || 0,
      runningTools: Number(raw.runningTools) || 0,
      failedTools: Number(raw.failedTools) || 0,
      thought,
      activeSummary: asText(raw.activeSummary).trim(),
      entries,
    };
  }

  function formatTailFromProgress(raw) {
    const p = normalizeProgress(raw);
    if (!p) return '';
    const parts = [];
    if (p.stageLabel) parts.push(p.stageLabel);
    if (p.activeSummary && p.activeSummary !== p.stageLabel) parts.push(p.activeSummary);
    const joined = parts.join(' · ');
    return joined.length > 120 ? joined.slice(0, 119) + '…' : joined;
  }

  function formatMetaText(p, settled) {
    const parts = [];
    if (p.totalTools > 0) {
      parts.push(settled ? `共 ${p.totalTools} 步` : `第 ${p.totalTools} 步`);
    }
    if (p.failedTools > 0) {
      parts.push(`${p.failedTools} 项异常`);
    }
    return parts.join(' · ');
  }

  function renderTurnProgress(document, contentEl, raw, options = {}) {
    if (!document || !contentEl) return null;
    const p = normalizeProgress(raw);
    if (!p) return null;
    const settled = !!options.settled;

    let panel = directChildByClass(contentEl, 'turn-progress-live');
    if (!panel) {
      panel = document.createElement('div');
      panel.className = 'turn-progress-live';
      const stack = directChildByClass(contentEl, 'tool-stack');
      if (stack && typeof contentEl.insertBefore === 'function') {
        contentEl.insertBefore(panel, stack);
      } else {
        contentEl.appendChild(panel);
      }
    }

    const hasDetails = Boolean(p.thought || p.entries.length);
    const collapsed = settled && hasDetails && panel.dataset?.settledUserExpanded !== '1';
    const classes = ['turn-progress-live', `phase-${p.phase || 'running'}`];
    if (p.failedTools > 0) classes.push('has-errors');
    if (settled) classes.push('is-settled');
    if (collapsed) classes.push('is-collapsed');
    panel.className = classes.join(' ');
    panel._multiccProgress = p;

    const head = document.createElement('div');
    head.className = 'turn-progress-head';
    const dot = document.createElement('span');
    dot.className = 'turn-progress-dot';
    const stage = document.createElement('span');
    stage.className = 'turn-progress-stage';
    stage.textContent = settled
      ? (p.failedTools > 0 ? '执行已结束（含异常步骤）' : '执行过程摘要')
      : p.stageLabel;
    const meta = document.createElement('span');
    meta.className = 'turn-progress-meta' + (p.failedTools > 0 ? ' has-errors' : '');
    meta.textContent = formatMetaText(p, settled);
    head.appendChild(dot);
    head.appendChild(stage);
    if (meta.textContent) head.appendChild(meta);

    let toggleEl = null;
    if (settled && hasDetails) {
      toggleEl = document.createElement('span');
      toggleEl.className = 'turn-progress-toggle';
      toggleEl.textContent = collapsed ? '▸' : '▾';
      head.title = '点击展开或收起执行过程';
      head.setAttribute?.('aria-expanded', collapsed ? 'false' : 'true');
      head.onclick = (e) => {
        const target = e?.target;
        if (target && (target.classList?.contains('turn-explain-btn') || target.closest?.('.turn-explain-btn'))) {
          return;
        }
        const nextCollapsed = !panel.classList.contains('is-collapsed');
        panel.classList.toggle('is-collapsed', nextCollapsed);
        if (panel.dataset) {
          if (nextCollapsed) delete panel.dataset.settledUserExpanded;
          else panel.dataset.settledUserExpanded = '1';
        }
        toggleEl.textContent = nextCollapsed ? '▸' : '▾';
        head.setAttribute?.('aria-expanded', nextCollapsed ? 'false' : 'true');
      };
    }

    const explainApi = (typeof window !== 'undefined' && window.MultiCCChatTurnExplain)
      || (typeof globalThis !== 'undefined' && globalThis.MultiCCChatTurnExplain)
      || null;
    if (explainApi && typeof explainApi.createTriggerButton === 'function') {
      const explainBtn = explainApi.createTriggerButton(document, {
        contentEl,
        getProgress: () => panel._multiccProgress || p,
        getMessageId: () => {
          const resolved = explainApi.resolveTargetFromElement?.(contentEl);
          if (resolved?.messageId) return resolved.messageId;
          let cur = contentEl;
          while (cur) {
            if (cur.dataset?.msgId) return cur.dataset.msgId;
            cur = cur.parentNode || null;
          }
          return '';
        },
      });
      if (explainBtn) head.appendChild(explainBtn);
    }
    if (toggleEl) head.appendChild(toggleEl);
    directChildByClass(contentEl, 'turn-explain-settled-row')?.remove();

    const children = [head];

    if (p.thought) {
      const thoughtEl = document.createElement('div');
      thoughtEl.className = 'turn-progress-thought';
      thoughtEl.textContent = p.thought;
      thoughtEl.title = p.thought;
      children.push(thoughtEl);
    }

    let listEl = null;
    if (p.entries.length) {
      listEl = document.createElement('div');
      listEl.className = 'turn-progress-list';
      for (const entry of p.entries) {
        const status = asText(entry.status || 'done');
        const category = asText(entry.category || 'delegate');
        const isGroup = entry.kind === 'group';
        const row = document.createElement('div');
        row.className = [
          'turn-progress-row',
          `status-${status}`,
          `cat-${category}`,
          isGroup ? 'is-group' : 'is-tool',
        ].join(' ');

        const icon = document.createElement('span');
        icon.className = 'turn-progress-icon';
        icon.textContent = STATUS_ICONS[status] || '·';
        row.appendChild(icon);

        const body = document.createElement('div');
        body.className = 'turn-progress-body';

        const title = document.createElement('span');
        title.className = 'turn-progress-title';
        title.textContent = asText(entry.title || entry.toolName || '执行步骤');
        body.appendChild(title);

        const detailText = asText(entry.detail).trim();
        if (detailText) {
          const detail = document.createElement('span');
          detail.className = 'turn-progress-detail';
          detail.textContent = detailText;
          body.appendChild(detail);
        }

        const outcomeText = asText(entry.outcome).trim();
        if (outcomeText) {
          const outcome = document.createElement('span');
          outcome.className = 'turn-progress-outcome';
          outcome.textContent = outcomeText;
          outcome.title = outcomeText;
          body.appendChild(outcome);
        }

        row.appendChild(body);

        const durText = formatDuration(entry.durationMs);
        if (durText) {
          const dur = document.createElement('span');
          dur.className = 'turn-progress-dur';
          dur.textContent = durText;
          row.appendChild(dur);
        }
        listEl.appendChild(row);
      }
      children.push(listEl);
    }

    if (typeof panel.replaceChildren === 'function') {
      panel.replaceChildren(...children);
    } else {
      panel.textContent = '';
      for (const child of children) panel.appendChild(child);
    }
    if (listEl && typeof listEl.scrollHeight === 'number') {
      listEl.scrollTop = listEl.scrollHeight;
    }
    return panel;
  }

  function buildFallbackProgressFromTools(tools) {
    if (!Array.isArray(tools) || !tools.length) return null;
    const entries = [];
    let thought = '';
    let failedTools = 0;
    for (let i = 0; i < tools.length; i += 1) {
      const tool = tools[i];
      if (!tool || typeof tool !== 'object') continue;
      const name = asText(tool.name || 'Tool');
      if (name.toLowerCase() === 'thinking') {
        const text = asText(tool.reasoning || tool.input?.text).trim();
        if (text) thought = text.length > 180 ? text.slice(0, 179) + '…' : text;
        continue;
      }
      const failed = !!(tool.isError || tool.is_error);
      if (failed) failedTools += 1;
      const startedAt = Number(tool.startedAt);
      const endedAt = Number(tool.endedAt);
      const durationMs = Number.isFinite(startedAt) && Number.isFinite(endedAt) && endedAt >= startedAt
        ? endedAt - startedAt
        : undefined;
      entries.push({
        id: asText(tool.id || tool.tool_use_id || `t_${i}`),
        kind: 'tool',
        category: 'delegate',
        toolName: name,
        title: name,
        status: failed ? 'failed' : 'done',
        count: 1,
        durationMs,
      });
    }
    if (!entries.length && !thought) return null;
    return {
      phase: 'output',
      stageLabel: '执行过程摘要',
      totalTools: entries.length,
      completedTools: entries.length,
      runningTools: 0,
      failedTools,
      thought,
      activeSummary: '',
      entries,
    };
  }

  function settleTurnProgress(document, contentEl, hasFinalText, fallbackTools) {
    if (!contentEl) return;
    const panel = directChildByClass(contentEl, 'turn-progress-live');
    if (panel) {
      if (panel._multiccProgress) {
        renderTurnProgress(document, contentEl, panel._multiccProgress, { settled: true });
      } else {
        panel.classList?.add('is-settled');
      }
      return;
    }
    const fallback = buildFallbackProgressFromTools(fallbackTools);
    if (fallback) {
      renderTurnProgress(document, contentEl, fallback, { settled: true });
    }
  }

  function removeTurnProgress(contentEl) {
    if (!contentEl) return;
    const panel = directChildByClass(contentEl, 'turn-progress-live');
    if (panel) panel.remove();
  }

  return Object.freeze({
    normalizeProgress,
    formatTailFromProgress,
    buildFallbackProgressFromTools,
    renderTurnProgress,
    settleTurnProgress,
    removeTurnProgress,
  });
});

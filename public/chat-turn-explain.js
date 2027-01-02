'use strict';

// Draggable, collapsible floating modal for on-demand plain-language progress
// explanation ("说人话"). Calls POST /api/sessions/:id/explain-progress backed
// by the Rust gateway + Aux helper model (with local rule fallback).
(function attachChatTurnExplain(root, factory) {
  const api = factory(root);
  if (typeof module === 'object' && module.exports) module.exports = api;
  if (root) root.MultiCCChatTurnExplain = api;
})(typeof window !== 'undefined' ? window : globalThis, function createApi(global) {
  const POS_KEY = 'multicc:turn-explain-pos';

  function asText(value) {
    if (typeof value === 'string') return value;
    if (value == null) return '';
    return String(value);
  }

  function clamp(value, min, max) {
    return Math.min(Math.max(value, min), Math.max(min, max));
  }

  function readCurrentSessionId(win) {
    try {
      const search = win?.location?.search || '';
      const params = new URLSearchParams(search);
      return (params.get('session') || '').trim();
    } catch (_) {
      return '';
    }
  }

  function loadSavedPos(storage) {
    if (!storage) return null;
    try {
      const raw = storage.getItem(POS_KEY);
      if (!raw) return null;
      const parsed = JSON.parse(raw);
      if (Number.isFinite(parsed?.left) && Number.isFinite(parsed?.top)) {
        return { left: parsed.left, top: parsed.top };
      }
    } catch (_) {}
    return null;
  }

  function savePos(storage, pos) {
    if (!storage || !pos) return;
    try {
      storage.setItem(POS_KEY, JSON.stringify({ left: Math.round(pos.left), top: Math.round(pos.top) }));
    } catch (_) {}
  }

  function formatClock(ts) {
    const n = Number(ts);
    if (!Number.isFinite(n) || n <= 0) return '';
    try {
      const d = new Date(n);
      const hh = String(d.getHours()).padStart(2, '0');
      const mm = String(d.getMinutes()).padStart(2, '0');
      const ss = String(d.getSeconds()).padStart(2, '0');
      return `${hh}:${mm}:${ss}`;
    } catch (_) {
      return '';
    }
  }

  function resolveTargetFromElement(el) {
    let cur = el || null;
    while (cur) {
      const ds = cur.dataset;
      if (ds && (ds.msgId || ds.sourceSessionId || ds.sourceMessageId || ds.rawText)) {
        let sessionId = asText(ds.sourceSessionId).trim();
        let messageId = asText(ds.sourceMessageId || ds.msgId).trim();
        if (!ds.sourceMessageId && messageId) {
          const colon = messageId.indexOf(':');
          if (colon > 0 && sessionId && messageId.slice(0, colon) === sessionId) {
            messageId = messageId.slice(colon + 1);
          } else if (!sessionId && colon > 0 && cur.classList?.contains?.('msg')) {
            // In task-shell views where sourceSessionId wasn't stamped on dataset,
            // `<sourceSessionId>:<sourceMessageId>` can be split cleanly if prefixed.
            const prefix = messageId.slice(0, colon);
            if (/^s_[a-zA-Z0-9_-]+$/.test(prefix)) {
              sessionId = prefix;
              messageId = messageId.slice(colon + 1);
            }
          }
        }
        let replyPreview = asText(ds.rawText).trim();
        if (!replyPreview && typeof cur.querySelector === 'function') {
          const md = cur.querySelector('.message-markdown');
          if (md) replyPreview = asText(md.textContent).trim();
        }
        return {
          sessionId,
          messageId,
          replyPreview: replyPreview.slice(0, 1500),
        };
      }
      cur = cur.parentNode || null;
    }
    return { sessionId: '', messageId: '', replyPreview: '' };
  }

  function createTurnExplainController(options = {}) {
    const win = options.window || (typeof window !== 'undefined' ? window : null);
    const doc = options.document || win?.document || null;
    const fetchFn = options.fetch || (win && typeof win.fetch === 'function' ? win.fetch.bind(win) : null);
    let getSessionId = typeof options.getSessionId === 'function'
      ? options.getSessionId
      : () => readCurrentSessionId(win);
    let withTokenFn = typeof options.withToken === 'function'
      ? options.withToken
      : (url) => (win && typeof win.withToken === 'function' ? win.withToken(url) : url);
    const storage = options.storage !== undefined ? options.storage : (() => {
      try { return win?.sessionStorage || null; } catch (_) { return null; }
    })();

    let popEl = null;
    let headerTitleEl = null;
    let collapseBtn = null;
    let refreshBtn = null;
    let bodyEl = null;
    let footEl = null;
    let collapsed = false;
    let loading = false;
    let reqSeq = 0;
    let currentTarget = { sessionId: '', messageId: '', progress: null, replyPreview: '' };
    let currentData = null;
    let pos = loadSavedPos(storage);
    let drag = null;

    function configure(next = {}) {
      if (typeof next.getSessionId === 'function') getSessionId = next.getSessionId;
      if (typeof next.withToken === 'function') withTokenFn = next.withToken;
    }

    function viewportSize() {
      const w = Number(win?.innerWidth) || 1200;
      const h = Number(win?.innerHeight) || 800;
      return { w, h };
    }

    function applyPosition(nextPos) {
      if (!popEl) return;
      const { w, h } = viewportSize();
      const boxW = popEl.offsetWidth || (collapsed ? 300 : 390);
      const boxH = popEl.offsetHeight || 60;
      const left = clamp(nextPos.left, 8, w - boxW - 8);
      const top = clamp(nextPos.top, 8, h - Math.min(boxH, 52) - 8);
      pos = { left, top };
      popEl.style.left = `${Math.round(left)}px`;
      popEl.style.top = `${Math.round(top)}px`;
      popEl.style.right = 'auto';
      popEl.style.bottom = 'auto';
    }

    function defaultPosition(anchorRect) {
      const { w, h } = viewportSize();
      const boxW = Math.min(390, w - 24);
      if (anchorRect && Number.isFinite(anchorRect.left) && Number.isFinite(anchorRect.bottom)) {
        const left = clamp(anchorRect.right - boxW, 12, w - boxW - 12);
        const top = clamp(anchorRect.bottom + 8, 56, h - 280);
        return { left, top };
      }
      return { left: Math.max(12, w - boxW - 24), top: 76 };
    }

    function setCollapsed(next) {
      collapsed = !!next;
      if (!popEl) return;
      popEl.classList.toggle('is-collapsed', collapsed);
      if (collapseBtn) {
        collapseBtn.textContent = collapsed ? '▢' : '—';
        collapseBtn.title = collapsed ? '展开' : '收起';
        collapseBtn.setAttribute?.('aria-label', collapsed ? '展开' : '收起');
      }
      if (pos) applyPosition(pos);
    }

    function close() {
      reqSeq += 1;
      loading = false;
      if (popEl) {
        popEl.remove();
        popEl = null;
      }
      headerTitleEl = null;
      collapseBtn = null;
      refreshBtn = null;
      bodyEl = null;
      footEl = null;
    }

    function updateHeaderTitle() {
      if (!headerTitleEl) return;
      if (loading && !currentData) {
        headerTitleEl.textContent = '正在翻译当前执行过程…';
        return;
      }
      headerTitleEl.textContent = asText(currentData?.headline).trim() || '执行过程解读';
    }

    function renderLoading() {
      if (!bodyEl || !doc) return;
      const wrap = doc.createElement('div');
      wrap.className = 'turn-explain-loading';
      const spin = doc.createElement('span');
      spin.className = 'turn-explain-spinner';
      const label = doc.createElement('span');
      label.textContent = '正在结合最新步骤和验证结果，为你翻译成大白话…';
      wrap.appendChild(spin);
      wrap.appendChild(label);
      if (typeof bodyEl.replaceChildren === 'function') bodyEl.replaceChildren(wrap);
      else { bodyEl.textContent = ''; bodyEl.appendChild(wrap); }
      if (footEl) footEl.textContent = '';
      updateHeaderTitle();
    }

    function renderError(message) {
      if (!bodyEl || !doc) return;
      const box = doc.createElement('div');
      box.className = 'turn-explain-error';
      box.textContent = asText(message || '解读失败，请稍后重试。');
      if (typeof bodyEl.replaceChildren === 'function') bodyEl.replaceChildren(box);
      else { bodyEl.textContent = ''; bodyEl.appendChild(box); }
      if (footEl) footEl.textContent = '';
      updateHeaderTitle();
    }

    function renderData(data) {
      if (!bodyEl || !doc) return;
      currentData = data;
      const nodes = [];

      if (data.fallback && data.auxError) {
        const notice = doc.createElement('div');
        notice.className = 'turn-explain-notice';
        notice.textContent = asText(data.auxError);
        nodes.push(notice);
      }

      const headline = doc.createElement('div');
      headline.className = 'turn-explain-headline';
      headline.textContent = asText(data.headline || '当前执行过程摘要');
      nodes.push(headline);

      const doingText = asText(data.doing).trim();
      if (doingText) {
        const sec = doc.createElement('div');
        sec.className = 'turn-explain-section';
        const lab = doc.createElement('div');
        lab.className = 'turn-explain-label';
        lab.textContent = data.isStreaming ? '正在做什么 / 刚才做了什么' : '这轮做了什么';
        const txt = doc.createElement('div');
        txt.className = 'turn-explain-text';
        txt.textContent = doingText;
        sec.appendChild(lab);
        sec.appendChild(txt);
        nodes.push(sec);
      }

      const verified = Array.isArray(data.verified) ? data.verified.filter(Boolean) : [];
      if (verified.length) {
        const sec = doc.createElement('div');
        sec.className = 'turn-explain-section';
        const lab = doc.createElement('div');
        lab.className = 'turn-explain-label';
        lab.textContent = '已验证与关键结果';
        const ul = doc.createElement('ul');
        ul.className = 'turn-explain-verified';
        for (const item of verified) {
          const text = asText(item).trim();
          if (!text) continue;
          const li = doc.createElement('li');
          if (/失败|报错|异常|error|failed|exit\s*[1-9]/i.test(text)) {
            li.className = 'is-fail';
          }
          const dot = doc.createElement('span');
          dot.className = 'turn-explain-verified-dot';
          const span = doc.createElement('span');
          span.textContent = text;
          li.appendChild(dot);
          li.appendChild(span);
          ul.appendChild(li);
        }
        sec.appendChild(lab);
        sec.appendChild(ul);
        nodes.push(sec);
      }

      const nextText = asText(data.next).trim();
      if (nextText) {
        const sec = doc.createElement('div');
        sec.className = 'turn-explain-section';
        const lab = doc.createElement('div');
        lab.className = 'turn-explain-label';
        lab.textContent = data.isStreaming ? '接下来预计' : '结论';
        const txt = doc.createElement('div');
        txt.className = 'turn-explain-text';
        txt.textContent = nextText;
        sec.appendChild(lab);
        sec.appendChild(txt);
        nodes.push(sec);
      }

      if (typeof bodyEl.replaceChildren === 'function') bodyEl.replaceChildren(...nodes);
      else {
        bodyEl.textContent = '';
        for (const n of nodes) bodyEl.appendChild(n);
      }

      if (footEl) {
        const left = doc.createElement('span');
        const sourceLabel = data.source === 'aux'
          ? (data.model ? `Aux · ${data.model}` : 'Aux 辅助解读')
          : '本地规则摘要';
        const stepsCount = Number(data.totalTools) || 0;
        left.textContent = stepsCount > 0 ? `${sourceLabel} · ${stepsCount} 步` : sourceLabel;
        const right = doc.createElement('span');
        const clock = formatClock(data.generatedAt);
        right.textContent = clock ? `更新于 ${clock}` : '';
        if (typeof footEl.replaceChildren === 'function') footEl.replaceChildren(left, right);
        else {
          footEl.textContent = '';
          footEl.appendChild(left);
          footEl.appendChild(right);
        }
      }
      updateHeaderTitle();
    }

    function bindDrag(headerEl) {
      if (!headerEl || typeof headerEl.addEventListener !== 'function') return;
      headerEl.addEventListener('pointerdown', (e) => {
        if (e.target?.closest?.('button')) return;
        if (e.button != null && e.button !== 0) return;
        const rect = popEl.getBoundingClientRect ? popEl.getBoundingClientRect() : { left: pos?.left || 24, top: pos?.top || 72 };
        drag = {
          pointerId: e.pointerId,
          startX: e.clientX,
          startY: e.clientY,
          origLeft: rect.left,
          origTop: rect.top,
        };
        popEl.classList.add('is-dragging');
        try { headerEl.setPointerCapture?.(e.pointerId); } catch (_) {}
      });
      headerEl.addEventListener('pointermove', (e) => {
        if (!drag || (drag.pointerId != null && e.pointerId !== drag.pointerId)) return;
        applyPosition({
          left: drag.origLeft + (e.clientX - drag.startX),
          top: drag.origTop + (e.clientY - drag.startY),
        });
      });
      const endDrag = (e) => {
        if (!drag || (drag.pointerId != null && e.pointerId !== drag.pointerId)) return;
        drag = null;
        popEl?.classList.remove('is-dragging');
        savePos(storage, pos);
      };
      headerEl.addEventListener('pointerup', endDrag);
      headerEl.addEventListener('pointercancel', endDrag);
      headerEl.addEventListener('dblclick', (e) => {
        if (e.target?.closest?.('button')) return;
        setCollapsed(!collapsed);
      });
    }

    function ensurePopup(anchorEl) {
      if (!doc) return null;
      if (popEl && popEl.parentNode) return popEl;
      const rootHost = doc.body || doc.documentElement;
      if (!rootHost) return null;

      popEl = doc.createElement('div');
      popEl.className = 'turn-explain-pop';
      popEl.dataset.testid = 'turn-explain-pop';

      const header = doc.createElement('div');
      header.className = 'turn-explain-header';
      const badge = doc.createElement('span');
      badge.className = 'turn-explain-badge';
      badge.textContent = '说人话';
      headerTitleEl = doc.createElement('span');
      headerTitleEl.className = 'turn-explain-header-title';
      headerTitleEl.textContent = '执行过程解读';

      const actions = doc.createElement('div');
      actions.className = 'turn-explain-actions';

      refreshBtn = doc.createElement('button');
      refreshBtn.type = 'button';
      refreshBtn.className = 'turn-explain-icon-btn';
      refreshBtn.textContent = '↻';
      refreshBtn.title = '重新解读最新进度';
      refreshBtn.onclick = () => requestExplain(currentTarget);

      collapseBtn = doc.createElement('button');
      collapseBtn.type = 'button';
      collapseBtn.className = 'turn-explain-icon-btn';
      collapseBtn.textContent = '—';
      collapseBtn.title = '收起';
      collapseBtn.onclick = () => setCollapsed(!collapsed);

      const closeBtn = doc.createElement('button');
      closeBtn.type = 'button';
      closeBtn.className = 'turn-explain-icon-btn';
      closeBtn.textContent = '×';
      closeBtn.title = '关闭';
      closeBtn.onclick = () => close();

      actions.appendChild(refreshBtn);
      actions.appendChild(collapseBtn);
      actions.appendChild(closeBtn);
      header.appendChild(badge);
      header.appendChild(headerTitleEl);
      header.appendChild(actions);

      bodyEl = doc.createElement('div');
      bodyEl.className = 'turn-explain-body';
      footEl = doc.createElement('div');
      footEl.className = 'turn-explain-foot';

      popEl.appendChild(header);
      popEl.appendChild(bodyEl);
      popEl.appendChild(footEl);
      rootHost.appendChild(popEl);

      bindDrag(header);
      setCollapsed(false);
      const anchorRect = anchorEl?.getBoundingClientRect ? anchorEl.getBoundingClientRect() : null;
      applyPosition(pos || defaultPosition(anchorRect));
      return popEl;
    }

    async function requestExplain(target = {}) {
      const sid = asText(target.sessionId || getSessionId()).trim();
      const seq = ++reqSeq;
      loading = true;
      if (refreshBtn) refreshBtn.disabled = true;
      renderLoading();

      if (!sid || !fetchFn) {
        loading = false;
        if (refreshBtn) refreshBtn.disabled = false;
        renderError('当前会话尚未就绪，暂时无法解读。');
        return;
      }

      try {
        const endpoint = withTokenFn(`/api/sessions/${encodeURIComponent(sid)}/explain-progress`);
        const resp = await fetchFn(endpoint, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({
            messageId: target.messageId || undefined,
            progress: target.progress || undefined,
            replyPreview: (!target.messageId && target.replyPreview) ? target.replyPreview : undefined,
          }),
        });
        const payload = await resp.json().catch(() => null);
        if (seq !== reqSeq) return;
        loading = false;
        if (refreshBtn) refreshBtn.disabled = false;
        if (!resp.ok || !payload || payload.ok === false) {
          renderError(payload?.error || `请求失败 (${resp.status})`);
          return;
        }
        renderData(payload);
      } catch (err) {
        if (seq !== reqSeq) return;
        loading = false;
        if (refreshBtn) refreshBtn.disabled = false;
        renderError(`网络请求失败：${asText(err?.message || err)}`);
      }
    }

    function open(target = {}) {
      currentTarget = {
        sessionId: target.sessionId || '',
        messageId: target.messageId || '',
        progress: target.progress || null,
        replyPreview: target.replyPreview || '',
      };
      currentData = null;
      ensurePopup(target.anchorEl || null);
      if (collapsed) setCollapsed(false);
      return requestExplain(currentTarget);
    }

    function createTriggerButton(docRef, optionsForBtn = {}) {
      const btn = (docRef || doc).createElement('button');
      btn.type = 'button';
      btn.className = 'turn-explain-btn';
      btn.textContent = '说人话';
      btn.title = '用辅助模型把当前步骤或回复翻译成大白话';
      btn.onclick = (e) => {
        e?.preventDefault?.();
        e?.stopPropagation?.();
        const resolved = optionsForBtn.contentEl
          ? resolveTargetFromElement(optionsForBtn.contentEl)
          : { sessionId: '', messageId: '', replyPreview: '' };
        const getProgress = typeof optionsForBtn.getProgress === 'function' ? optionsForBtn.getProgress : null;
        const getMessageId = typeof optionsForBtn.getMessageId === 'function' ? optionsForBtn.getMessageId : null;
        const getSessionIdOverride = typeof optionsForBtn.getSessionId === 'function' ? optionsForBtn.getSessionId : null;
        open({
          anchorEl: btn,
          sessionId: (getSessionIdOverride ? getSessionIdOverride() : '') || resolved.sessionId,
          messageId: (getMessageId ? getMessageId() : '') || resolved.messageId,
          progress: getProgress ? getProgress() : null,
          replyPreview: resolved.replyPreview,
        });
      };
      return btn;
    }

    return Object.freeze({
      configure,
      open,
      close,
      setCollapsed,
      isCollapsed: () => collapsed,
      isOpen: () => !!(popEl && popEl.parentNode),
      getElement: () => popEl,
      createTriggerButton,
      resolveTargetFromElement,
    });
  }

  let sharedInstance = null;
  function getSharedController() {
    if (!sharedInstance && typeof window !== 'undefined' && window.document) {
      sharedInstance = createTurnExplainController({ window, document: window.document });
    }
    return sharedInstance;
  }

  function configure(opts) {
    const ctrl = getSharedController();
    if (ctrl && typeof ctrl.configure === 'function') ctrl.configure(opts);
  }

  function createTriggerButton(docRef, opts) {
    const ctrl = getSharedController();
    if (ctrl) return ctrl.createTriggerButton(docRef, opts);
    return null;
  }

  return Object.freeze({
    createTurnExplainController,
    getSharedController,
    configure,
    createTriggerButton,
    resolveTargetFromElement,
  });
});

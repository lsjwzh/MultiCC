'use strict';

// Inline "详情" button + inspection modal for Auto / Smart routing system notes.
// Works in both standalone /chat.html and the /air task chat iframe.
(function attachChatAutoRouteDetail(root, factory) {
  const api = factory(root);
  if (typeof module === 'object' && module.exports) module.exports = api;
  if (root) root.MultiCCChatAutoRouteDetail = api;
})(typeof window !== 'undefined' ? window : globalThis, function createApi(global) {
  const PAYLOADS = new WeakMap();
  const BACKDROP_ID = 'auto-route-detail-backdrop';

  const FALLBACK_ZH = {
    autoRouteDetailBtn: '详细',
    autoRouteDetailBtnTitle: '查看本次路由判定的请求数据、返回数据与打分过程',
    autoRouteDetailTitle: '🧭 智能路由判定详情',
    autoRouteDetailCopyJson: '复制 JSON',
    autoRouteDetailCopy: '复制',
    autoRouteDetailCopied: '已复制 ✓',
    autoRouteDetailClose: '关闭',
    autoRouteDetailTabOverview: '判定概览',
    autoRouteDetailTabRequest: '请求数据',
    autoRouteDetailTabResponse: '返回数据',
    autoRouteDetailTabRaw: '原始 JSON',
    autoRouteDetailModeAi: 'AI 直选',
    autoRouteDetailModeRule: '规则打分',
    autoRouteDetailModeCache: '缓存锁复用',
    autoRouteDetailModeSwitch: '异常切线',
    autoRouteDetailModeJev: 'Jev 判定',
    autoRouteDetailModeFallback: '兜底选线',
    autoRouteDetailLegacyHint: '该记录产生于路由详细追踪上线之前，仅保存了判定摘要；后续新发消息会自动记录完整请求与返回数据。',
    autoRouteDetailEmpty: '无数据',
  };

  function makeTranslator(translate) {
    return (key, params) => {
      let text = '';
      if (typeof translate === 'function') {
        try { text = translate(key, params); } catch (_) { text = ''; }
      }
      if (!text || text === key) {
        text = FALLBACK_ZH[key] || key;
      }
      if (params && typeof text === 'string') {
        text = text.replace(/\{(\w+)\}/g, (_, k) => (k in params ? String(params[k]) : `{${k}}`));
      }
      return text;
    };
  }

  function asText(value, fallback = '—') {
    if (value == null || value === '') return fallback;
    return String(value);
  }

  function formatLatencyMs(ms) {
    const n = Number(ms);
    if (!Number.isFinite(n) || n < 0) return '—';
    if (n < 1000) return `${Math.round(n)} ms`;
    if (n < 60000) return `${(n / 1000).toFixed(2)} s`;
    const fmt = global?.MultiCCFormat || (typeof require === 'function' ? require('./shared/format') : null);
    return fmt?.formatDuration?.(n) || `${(n / 1000).toFixed(1)} s`;
  }

  function formatNumber(val, digits = 1) {
    const n = Number(val);
    if (!Number.isFinite(n)) return '—';
    return digits === 0 ? String(Math.round(n)) : n.toFixed(digits);
  }

  function prettyJson(value) {
    try {
      return JSON.stringify(value, null, 2);
    } catch (_) {
      return String(value ?? '');
    }
  }

  function resolveModeBadge(payload, tr) {
    const routing = payload?.routing || {};
    const trace = routing?.trace || null;
    const decisionMode = trace?.response?.decisionMode || '';
    if (routing.source === 'smart_switch' || payload?.routePhase === 'switched') {
      return { label: tr('autoRouteDetailModeSwitch'), cls: 'auto-route-modal__badge--warn' };
    }
    if (decisionMode === 'cache_locked' || routing.source === 'smart_cached' || routing.cacheLocked) {
      return { label: tr('autoRouteDetailModeCache'), cls: '' };
    }
    if (decisionMode === 'ai_direct' || trace?.response?.aiDirectPicked) {
      return { label: tr('autoRouteDetailModeAi'), cls: 'auto-route-modal__badge--ai' };
    }
    if (routing.source === 'jev') {
      return { label: tr('autoRouteDetailModeJev'), cls: '' };
    }
    if (routing.source === 'fallback') {
      return { label: tr('autoRouteDetailModeFallback'), cls: 'auto-route-modal__badge--warn' };
    }
    return { label: tr('autoRouteDetailModeRule'), cls: '' };
  }

  async function copyText(text, btn, tr) {
    const str = String(text ?? '');
    const nav = global?.navigator;
    try {
      if (nav?.clipboard?.writeText) {
        await nav.clipboard.writeText(str);
      } else {
        const doc = btn?.ownerDocument || global?.document;
        if (doc?.createElement) {
          const ta = doc.createElement('textarea');
          ta.value = str;
          ta.style.position = 'fixed';
          ta.style.opacity = '0';
          doc.body?.appendChild(ta);
          ta.select?.();
          doc.execCommand?.('copy');
          ta.remove?.();
        }
      }
      if (btn) {
        const prev = btn.textContent;
        btn.textContent = tr('autoRouteDetailCopied');
        setTimeout(() => { if (btn) btn.textContent = prev; }, 1400);
      }
    } catch (_) {
      // Ignore clipboard permission errors in restricted contexts.
    }
  }

  function el(doc, tag, className, text) {
    const node = doc.createElement(tag);
    if (className) node.className = className;
    if (text != null) node.textContent = String(text);
    return node;
  }

  function buildKvGrid(doc, items) {
    const grid = el(doc, 'div', 'auto-route-grid');
    for (const [k, v] of items) {
      if (v == null || v === '') continue;
      const card = el(doc, 'div', 'auto-route-kv');
      card.appendChild(el(doc, 'div', 'auto-route-kv__k', k));
      card.appendChild(el(doc, 'div', 'auto-route-kv__v', v));
      grid.appendChild(card);
    }
    return grid;
  }

  function buildCodeSection(doc, title, text, tr) {
    const sec = el(doc, 'div', 'auto-route-section');
    const head = el(doc, 'div', 'auto-route-section__head');
    head.appendChild(el(doc, 'h4', 'auto-route-section__title', title));
    const copyBtn = el(doc, 'button', 'auto-route-copy-mini', tr('autoRouteDetailCopy'));
    copyBtn.type = 'button';
    copyBtn.addEventListener('click', () => copyText(text, copyBtn, tr));
    head.appendChild(copyBtn);
    sec.appendChild(head);
    sec.appendChild(el(doc, 'pre', 'auto-route-pre', text));
    return sec;
  }

  function buildTable(doc, headers, rows, rowClassFn) {
    const wrap = el(doc, 'div', 'auto-route-table-wrap');
    const table = el(doc, 'table', 'auto-route-table');
    const thead = doc.createElement('thead');
    const hr = doc.createElement('tr');
    for (const h of headers) hr.appendChild(el(doc, 'th', '', h));
    thead.appendChild(hr);
    table.appendChild(thead);
    const tbody = doc.createElement('tbody');
    for (const r of rows) {
      const trEl = doc.createElement('tr');
      const cls = rowClassFn ? rowClassFn(r) : '';
      if (cls) trEl.className = cls;
      for (const cell of r.cells) {
        const td = doc.createElement('td');
        if (cell && typeof cell === 'object' && cell.nodeType) td.appendChild(cell);
        else td.textContent = asText(cell);
        trEl.appendChild(td);
      }
      tbody.appendChild(trEl);
    }
    table.appendChild(tbody);
    wrap.appendChild(table);
    return wrap;
  }

  function buildOverviewPanel(doc, payload, tr) {
    const panel = el(doc, 'div', 'auto-route-modal__panel');
    const routing = payload?.routing || {};
    const trace = routing?.trace || null;
    const req = trace?.request || {};
    const ev = trace?.evaluator || {};
    const resp = trace?.response || {};
    const demand = resp?.demand || {};

    if (!trace) {
      panel.appendChild(el(doc, 'div', 'auto-route-callout auto-route-callout--info', tr('autoRouteDetailLegacyHint')));
    }

    if (resp.aiDirectRejectedReason) {
      panel.appendChild(el(doc, 'div', 'auto-route-callout auto-route-callout--warn', `⚠️ ${resp.aiDirectRejectedReason}`));
    }

    if (routing.prevProviderName || routing.reasonCode) {
      const switchMsg = [
        routing.prevProviderName ? `原线路：${routing.prevProviderName}` : '',
        routing.reasonCode ? `切线原因码：${routing.reasonCode}` : '',
      ].filter(Boolean).join(' · ');
      if (switchMsg) {
        panel.appendChild(el(doc, 'div', 'auto-route-callout auto-route-callout--warn', `⇄ ${switchMsg}`));
      }
    }

    const tierText = demand.tierLabel || routing.tierLabel || demand.tier || routing.tier || payload?.tier || '—';
    const tierExtra = demand.tier && tierText !== demand.tier ? `${tierText} (${demand.tier})` : tierText;
    const evalModel = ev.model || routing.evaluatorModel || '—';
    const evalSrc = ev.evaluator || routing.evaluatorSource || routing.source || '—';
    const nudgeLabel = (demand.tierNudge || req.tierNudge) === 'up'
      ? '↑ 升档'
      : ((demand.tierNudge || req.tierNudge) === 'down' ? '↓ 降档' : '');

    panel.appendChild(buildKvGrid(doc, [
      ['最终线路', payload?.providerName || resp?.chosen?.providerName || '—'],
      ['选用模型', payload?.model || resp?.chosen?.model || '(默认)'],
      ['推理强度 (effort)', payload?.effort || resp?.chosen?.effort || '—'],
      ['任务档位', tierExtra],
      ['领域 / 复杂度', demand.domain || demand.complexity != null
        ? `${demand.domain || '—'} · ${formatNumber(demand.complexity, 0)} / 100`
        : ''],
      ['需求智能分 / 置信度', demand.requiredScore != null
        ? `${formatNumber(demand.requiredScore, 0)} 分 · ${demand.confidence != null ? Math.round(Number(demand.confidence) * 100) + '%' : '—'}`
        : ''],
      ['判定来源 / 模型', evalModel !== '—' ? `${evalSrc} · ${evalModel}` : evalSrc],
      ['判定耗时', formatLatencyMs(ev.latencyMs ?? routing.latencyMs)],
      ['策略偏好', req.preferenceLabel || req.preference || ''],
      ['一次性升降档', nudgeLabel],
      ['重试升级', demand.escalatedByRetry ? '是' : ''],
      ['缓存命中', ev.cacheHit ? '命中判定缓存' : (routing.cacheLocked ? '缓存锁直接复用' : '')],
    ]));

    const reasonText = routing.evalReason || demand.reason || '';
    if (reasonText) {
      const sec = el(doc, 'div', 'auto-route-section');
      sec.appendChild(el(doc, 'h4', 'auto-route-section__title', '判定理由'));
      sec.appendChild(el(doc, 'div', 'auto-route-callout', reasonText));
      panel.appendChild(sec);
    }

    const summaryText = resp.reasonSummary || routing.reasonSummary || '';
    if (summaryText) {
      const sec = el(doc, 'div', 'auto-route-section');
      sec.appendChild(el(doc, 'h4', 'auto-route-section__title', '综合说明'));
      sec.appendChild(el(doc, 'div', 'auto-route-callout', summaryText));
      panel.appendChild(sec);
    }

    // Scoring / selection table: chosen (+ local rule alternatives when rule_scored)
    const isAiDirect = resp.decisionMode === 'ai_direct' || resp.aiDirectPicked === true;
    const scoredList = [];
    if (resp.chosen) scoredList.push({ ...resp.chosen, _chosen: true });
    if (Array.isArray(resp.alternatives)) {
      for (const alt of resp.alternatives) scoredList.push({ ...alt, _chosen: false });
    }
    if (scoredList.length) {
      const sec = el(doc, 'div', 'auto-route-section');
      const secTitle = isAiDirect
        ? 'AI 直选结果（仅硬护栏校验，未运行本地规则打分）'
        : `本地规则打分与选型结果（${scoredList.length} 条）`;
      sec.appendChild(el(doc, 'h4', 'auto-route-section__title', secTitle));
      const rows = scoredList.map((item, idx) => {
        const badge = el(doc, 'span', item._chosen ? 'auto-route-pill auto-route-pill--ok' : 'auto-route-pill',
          item._chosen ? '✓ 选中' : `#${idx + 1}`);
        const modelStr = [item.model || '(默认)', item.effort ? `effort:${item.effort}` : ''].filter(Boolean).join(' · ');
        const quotaStr = item.remainingPercent != null ? `${Math.round(Number(item.remainingPercent))}%` : '未知';
        const rawScore = item.utility != null ? item.utility : item.totalScore;
        const scoreCell = isAiDirect
          ? 'AI 直选'
          : (rawScore != null ? formatNumber(rawScore, 1) : '—');
        return {
          chosen: item._chosen,
          cells: [
            badge,
            item.providerName || item.providerId || '—',
            modelStr,
            scoreCell,
            item.effectiveIntelligence != null ? `${formatNumber(item.effectiveIntelligence, 0)} 分` : '—',
            quotaStr,
            item.reason || item.healthNote || '—',
          ],
        };
      });
      sec.appendChild(buildTable(doc, ['状态', '线路', '模型 / 强度', isAiDirect ? '决策来源' : '综合分', '智能分', '余量', '说明'], rows,
        r => (r.chosen ? 'is-chosen' : '')));
      panel.appendChild(sec);
    }

    // Skipped candidates
    if (Array.isArray(resp.skipped) && resp.skipped.length) {
      const sec = el(doc, 'div', 'auto-route-section');
      sec.appendChild(el(doc, 'h4', 'auto-route-section__title', `被护栏排除的线路（${resp.skipped.length} 条）`));
      const rows = resp.skipped.map(s => ({
        cells: [
          s.providerName || s.providerId || '—',
          s.cli || '—',
          el(doc, 'span', 'auto-route-pill auto-route-pill--bad', s.reason || 'excluded'),
        ],
      }));
      sec.appendChild(buildTable(doc, ['线路', 'CLI', '排除原因'], rows));
      panel.appendChild(sec);
    }

    if (Array.isArray(resp.healthNotes) && resp.healthNotes.length) {
      const sec = el(doc, 'div', 'auto-route-section');
      sec.appendChild(el(doc, 'h4', 'auto-route-section__title', '线路健康参考'));
      sec.appendChild(el(doc, 'div', 'auto-route-callout', resp.healthNotes.join('\n')));
      panel.appendChild(sec);
    }

    return panel;
  }

  function buildRequestPanel(doc, payload, tr) {
    const panel = el(doc, 'div', 'auto-route-modal__panel');
    const trace = payload?.routing?.trace || null;
    if (!trace) {
      panel.appendChild(el(doc, 'div', 'auto-route-callout auto-route-callout--info', tr('autoRouteDetailLegacyHint')));
      return panel;
    }
    const req = trace.request || {};
    const ev = trace.evaluator || {};

    panel.appendChild(buildKvGrid(doc, [
      ['主 CLI', req.homeCli || '—'],
      ['偏好策略', req.preferenceLabel || req.preference || '—'],
      ['候选总数', req.candidateCount != null ? String(req.candidateCount) : '—'],
      ['自动强度 / 优先余量', `${req.allowAutoEffort ? '自动强度' : '固定强度'} · ${req.preferMaxQuota ? '优先大余量' : '常规余量'}`],
      ['粘性 / 跨信任 / 跨CLI', `${req.sticky ? '粘性' : '非粘性'} · ${req.allowCrossTrust ? '允许跨信任' : '同信任'} · ${req.allowCrossCli ? '允许跨CLI' : '单CLI'}`],
      ['上次线路 (sticky)', req.stickyProviderId || '—'],
      ['已重试排除', Array.isArray(req.attemptedProviderIds) && req.attemptedProviderIds.length ? req.attemptedProviderIds.join(', ') : '无'],
      ['空闲 / 保护窗', req.idleMs != null ? `${formatLatencyMs(req.idleMs)} / ${formatLatencyMs(req.reevalIntervalMs)}` : ''],
      ['超时 / MaxTokens', ev.timeoutMs ? `${ev.timeoutMs} ms${ev.maxTokens ? ' · ' + ev.maxTokens + ' tok' : ''}` : ''],
    ]));

    if (req.customRules) {
      panel.appendChild(buildCodeSection(doc, '用户自定义路由规则（customRules）', req.customRules, tr));
    }
    if (req.promptText) {
      panel.appendChild(buildCodeSection(doc, '参与判定的用户消息', req.promptText, tr));
    }
    if (ev.systemPrompt) {
      panel.appendChild(buildCodeSection(doc, '发给判定模型的 System Prompt', ev.systemPrompt, tr));
    }
    if (ev.userPrompt) {
      panel.appendChild(buildCodeSection(doc, '发给判定模型的 User Prompt（含候选模型/分数/余量表）', ev.userPrompt, tr));
    }

    if (Array.isArray(req.candidates) && req.candidates.length) {
      const sec = el(doc, 'div', 'auto-route-section');
      sec.appendChild(el(doc, 'h4', 'auto-route-section__title', `候选线路输入快照（${req.candidates.length} 条）`));
      const rows = req.candidates.map(c => {
        const models = Array.isArray(c.modelOptions) && c.modelOptions.length
          ? c.modelOptions.join(', ')
          : (c.model || '(默认)');
        const statusParts = [];
        if (c.healthState && c.healthState !== 'healthy') statusParts.push(c.healthState);
        if (c.guardBlockedReason) statusParts.push(`护栏:${c.guardBlockedReason}`);
        if (Array.isArray(c.blockedModels) && c.blockedModels.length) {
          statusParts.push(`阻断型号:${c.blockedModels.join(',')}`);
        }
        return {
          cells: [
            `#${c.index ?? ''}`,
            c.providerName || c.providerId || '—',
            c.cli || '—',
            c.remainingPercent != null ? `${Math.round(Number(c.remainingPercent))}%` : '未知',
            models,
            statusParts.length ? statusParts.join(' · ') : '正常',
          ],
        };
      });
      sec.appendChild(buildTable(doc, ['#', '线路', 'CLI', '余量', '可用模型', '状态'], rows));
      panel.appendChild(sec);
    }

    return panel;
  }

  function buildResponsePanel(doc, payload, tr) {
    const panel = el(doc, 'div', 'auto-route-modal__panel');
    const trace = payload?.routing?.trace || null;
    if (!trace) {
      panel.appendChild(el(doc, 'div', 'auto-route-callout auto-route-callout--info', tr('autoRouteDetailLegacyHint')));
      panel.appendChild(buildCodeSection(doc, '已保存的路由摘要（routing）', prettyJson(payload?.routing || {}), tr));
      return panel;
    }
    const ev = trace.evaluator || {};
    const resp = trace.response || {};

    panel.appendChild(buildKvGrid(doc, [
      ['评估器', ev.evaluator || '—'],
      ['判定模型', ev.model || '—'],
      ['评估状态', ev.ok === false ? `失败 (${ev.error || ev.code || 'error'})` : '成功'],
      ['耗时', formatLatencyMs(ev.latencyMs ?? payload?.routing?.latencyMs)],
      ['命中评估缓存', ev.cacheHit ? '是' : '否'],
      ['决策模式', resp.decisionMode || '—'],
    ]));

    if (ev.error) {
      panel.appendChild(el(doc, 'div', 'auto-route-callout auto-route-callout--warn', `评估错误：${ev.error}`));
    }
    if (ev.parsedVerdict != null) {
      panel.appendChild(buildCodeSection(doc, '解析后的判定返回（parsedVerdict）', prettyJson(ev.parsedVerdict), tr));
    }
    if (ev.rawResponse) {
      panel.appendChild(buildCodeSection(doc, '判定模型原始返回（rawResponse）', ev.rawResponse, tr));
    }
    panel.appendChild(buildCodeSection(doc, '最终选型与打分返回（response）', prettyJson(resp), tr));
    return panel;
  }

  function buildRawPanel(doc, payload, tr) {
    const panel = el(doc, 'div', 'auto-route-modal__panel');
    panel.appendChild(buildCodeSection(doc, '完整 autoRoute 数据（JSON）', prettyJson(payload), tr));
    return panel;
  }

  let activeCleanup = null;

  function closeModal(doc) {
    const targetDoc = doc || global?.document;
    if (typeof activeCleanup === 'function') {
      activeCleanup();
      activeCleanup = null;
    }
    const existing = targetDoc?.getElementById?.(BACKDROP_ID);
    if (existing) existing.remove();
  }

  function openModal(payload, options = {}) {
    const doc = options.document || global?.document;
    if (!doc || !payload) return null;
    const tr = makeTranslator(options.translate);

    closeModal(doc);

    const backdrop = el(doc, 'div', 'auto-route-modal-backdrop');
    backdrop.id = BACKDROP_ID;

    const dialog = el(doc, 'div', 'auto-route-modal');
    dialog.setAttribute('role', 'dialog');
    dialog.setAttribute('aria-modal', 'true');
    dialog.setAttribute('aria-label', tr('autoRouteDetailTitle'));

    // Header
    const header = el(doc, 'div', 'auto-route-modal__header');
    header.appendChild(el(doc, 'h3', 'auto-route-modal__title', tr('autoRouteDetailTitle')));
    const mode = resolveModeBadge(payload, tr);
    header.appendChild(el(doc, 'span', `auto-route-modal__badge ${mode.cls}`.trim(), mode.label));
    header.appendChild(el(doc, 'span', 'auto-route-modal__spacer'));

    const copyAllBtn = el(doc, 'button', 'auto-route-modal__action', tr('autoRouteDetailCopyJson'));
    copyAllBtn.type = 'button';
    copyAllBtn.addEventListener('click', () => copyText(prettyJson(payload), copyAllBtn, tr));
    header.appendChild(copyAllBtn);

    const closeBtn = el(doc, 'button', 'auto-route-modal__close', '×');
    closeBtn.type = 'button';
    closeBtn.setAttribute('aria-label', tr('autoRouteDetailClose'));
    closeBtn.addEventListener('click', () => closeModal(doc));
    header.appendChild(closeBtn);
    dialog.appendChild(header);

    // Tabs + Panels
    const tabsBar = el(doc, 'div', 'auto-route-modal__tabs');
    tabsBar.setAttribute('role', 'tablist');
    const body = el(doc, 'div', 'auto-route-modal__body');

    const tabsSpec = [
      { id: 'overview', label: tr('autoRouteDetailTabOverview'), build: () => buildOverviewPanel(doc, payload, tr) },
      { id: 'request', label: tr('autoRouteDetailTabRequest'), build: () => buildRequestPanel(doc, payload, tr) },
      { id: 'response', label: tr('autoRouteDetailTabResponse'), build: () => buildResponsePanel(doc, payload, tr) },
      { id: 'raw', label: tr('autoRouteDetailTabRaw'), build: () => buildRawPanel(doc, payload, tr) },
    ];

    const tabEls = new Map();
    const panelEls = new Map();
    const activateTab = (tabId) => {
      for (const spec of tabsSpec) {
        const active = spec.id === tabId;
        const btn = tabEls.get(spec.id);
        const panel = panelEls.get(spec.id);
        if (btn) {
          btn.classList.toggle('is-active', active);
          btn.setAttribute('aria-selected', active ? 'true' : 'false');
        }
        if (panel) panel.hidden = !active;
      }
    };

    for (const spec of tabsSpec) {
      const btn = el(doc, 'button', 'auto-route-modal__tab', spec.label);
      btn.type = 'button';
      btn.dataset.tab = spec.id;
      btn.setAttribute('role', 'tab');
      btn.addEventListener('click', () => activateTab(spec.id));
      tabsBar.appendChild(btn);
      tabEls.set(spec.id, btn);

      const panel = spec.build();
      panel.dataset.panel = spec.id;
      body.appendChild(panel);
      panelEls.set(spec.id, panel);
    }
    activateTab('overview');

    dialog.appendChild(tabsBar);
    dialog.appendChild(body);
    backdrop.appendChild(dialog);

    backdrop.addEventListener('click', (event) => {
      if (event.target === backdrop) closeModal(doc);
    });

    const onKeyDown = (event) => {
      if (event && event.key === 'Escape') closeModal(doc);
    };
    doc.addEventListener?.('keydown', onKeyDown);
    activeCleanup = () => doc.removeEventListener?.('keydown', onKeyDown);

    (doc.body || doc.documentElement)?.appendChild(backdrop);
    return backdrop;
  }

  function decorateNote(node, payload, options = {}) {
    if (!node || !payload || typeof payload !== 'object') return node;
    const doc = node.ownerDocument || options.document || global?.document;
    if (!doc) return node;
    const tr = makeTranslator(options.translate);

    PAYLOADS.set(node, payload);
    node.classList?.add('auto-route-msg');

    let textSpan = node.querySelector?.('.auto-route-note-text');
    let btn = node.querySelector?.('.auto-route-detail-btn');
    if (!textSpan) {
      const text = node.textContent || '';
      node.textContent = '';
      textSpan = el(doc, 'span', 'auto-route-note-text', text);
      node.appendChild(textSpan);
    }
    if (!btn) {
      btn = el(doc, 'button', 'auto-route-detail-btn', tr('autoRouteDetailBtn'));
      btn.type = 'button';
      btn.title = tr('autoRouteDetailBtnTitle');
      btn.addEventListener('click', (event) => {
        event?.stopPropagation?.();
        const latest = PAYLOADS.get(node) || payload;
        openModal(latest, { document: doc, translate: options.translate });
      });
      node.appendChild(btn);
    } else {
      btn.textContent = tr('autoRouteDetailBtn');
      btn.title = tr('autoRouteDetailBtnTitle');
    }
    return node;
  }

  return {
    decorateNote,
    openModal,
    closeModal,
    formatLatencyMs,
    resolveModeBadge,
  };
});

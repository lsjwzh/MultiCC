'use strict';
// 目录首页「工作台模式」（方案 B，桌面 ≥761px）。
//
// 自接线模块，不改 air.js 行数：
//   1. 桌面端处于目录首页（#directory-memo 可见、#task-layout 可见、#task-header 非聊天态）时，
//      给 body 挂 air-dir-workbench，把 .directory-toolbar 移入 #task-header 右侧、
//      把 #directory-stats 移入 #directory-task-panel-head 左侧作状态筛选 Tab，
//      把排序与总数并入同一行，任务列表全高撑满剩余视口。
//   2. 离开目录页（切控制台 / 定时任务 / 设置 / 点开任务浮层）或窗口缩窄到 ≤760px 时，
//      把所有节点原样归位，确保移动端、控制台、对话浮层行为 100% 不变。
//   3. 顶栏挂「Git · WT」状态胶囊，点击弹出原 #directory-git 卡片；
//      任务列表支持 1/2/3 列切换（记在 localStorage）；
//      行尾按钮包在 .wb-row-actions 中，桌面端 hover 原位浮现零跳动，非桌面 display:contents 零影响。
(function initAirDirectoryWorkbench(root) {
  if (!root || !root.document) return;
  const doc = root.document;
  const $ = id => doc.getElementById(id);
  const DESKTOP_QUERY = '(min-width: 761px)';
  const COLS_KEY = 'multicc.air.dirCols';
  const PAGE_SIZE_KEY = 'multicc.air.dirPageSize';
  const MAX_BACKEND_PAGE_SIZE = 50;
  const WORKBENCH_ROW_HEIGHT = 50;
  const HEIGHT_HYSTERESIS_PX = 18;
  const STAT_STATUS_BY_TONE = [
    ['green', 'running'],
    ['amber', 'needs'],
    ['red', 'error'],
    ['blue', 'today'],
    ['purple', 'all'],
  ];

  const translate = (key, fallback) => {
    if (typeof root.t === 'function') {
      const val = root.t(key);
      if (val && val !== key) return val;
    }
    return fallback;
  };
  const isZh = () => String(doc.documentElement.lang || '').toLowerCase().startsWith('zh');

  let active = false;
  let gitPill = null;
  let gitClose = null;
  let colSwitch = null;
  let fabLabel = null;
  let composerClose = null;
  let syncing = false;
  let currentCols = '2';
  let pageSizeTimer = null;
  let lastSizedH = 0;
  let lastSizedCols = 0;

  try {
    const saved = root.localStorage?.getItem(COLS_KEY);
    if (saved === '1' || saved === '2' || saved === '3') currentCols = saved;
  } catch (_) { /* ignore storage errors */ }

  function isDesktop() {
    return typeof root.matchMedia === 'function' ? root.matchMedia(DESKTOP_QUERY).matches : false;
  }

  function shouldEnable() {
    if (!isDesktop()) return false;
    const header = $('task-header');
    const layout = $('task-layout');
    const memo = $('directory-memo');
    const empty = $('empty');
    if (!header || !layout || !memo || !empty) return false;
    if (layout.hidden) return false;
    if (header.classList.contains('is-chat-header')) return false;
    if (memo.hidden) return false;
    return true;
  }

  function ensureAuxControls() {
    // 1. Git & Worktree 顶栏状态胶囊
    if (!gitPill) {
      gitPill = doc.createElement('button');
      gitPill.id = 'directory-git-pill';
      gitPill.type = 'button';
      gitPill.className = 'wb-git-pill';
      gitPill.setAttribute('aria-expanded', 'false');
      gitPill.setAttribute('aria-controls', 'directory-git');
      gitPill.textContent = '⎇ Git';
      gitPill.addEventListener('click', event => {
        event.stopPropagation();
        toggleGitPopover();
      });
    }

    // 2. Git 浮层关闭按钮
    const gitHead = doc.querySelector('#directory-git > .section-heading');
    if (gitHead && !gitClose) {
      gitClose = doc.createElement('button');
      gitClose.type = 'button';
      gitClose.className = 'wb-git-close';
      gitClose.textContent = '✕';
      gitClose.setAttribute('aria-label', translate('close', '关闭'));
      gitClose.title = translate('close', '关闭');
      gitClose.addEventListener('click', () => setGitOpen(false));
      gitHead.append(gitClose);
    }

    // 3. 任务列表列数切换（1 / 2 / 3 列）
    if (!colSwitch) {
      colSwitch = doc.createElement('div');
      colSwitch.id = 'directory-col-switch';
      colSwitch.className = 'task-sort-switch';
      colSwitch.setAttribute('role', 'group');
      colSwitch.setAttribute('aria-label', isZh() ? '任务列表列数' : 'Task list columns');
      const labels = isZh()
        ? [['2', '2列'], ['3', '3列'], ['1', '单列']]
        : [['2', '2 col'], ['3', '3 col'], ['1', '1 col']];
      for (const [val, text] of labels) {
        const btn = doc.createElement('button');
        btn.type = 'button';
        btn.dataset.cols = val;
        btn.textContent = text;
        btn.addEventListener('click', () => applyCols(val, true));
        colSwitch.append(btn);
      }
    }

    // 4. 右下角新建任务胶囊短文案（与 air-quick-fold.js 共存）
    const expandBtn = $('quick-task-expand');
    if (expandBtn && !fabLabel) {
      fabLabel = doc.createElement('span');
      fabLabel.className = 'wb-fab-label';
      fabLabel.textContent = `＋ ${translate('airNewTask', '新任务')}`;
      expandBtn.append(fabLabel);
      expandBtn.addEventListener('click', () => {
        const form = $('quick-task-form');
        if (form) form.classList.remove('wb-minimized');
      });
    }

    // 5. 展开态新建任务卡片顶部「收起」按钮
    const aux = doc.querySelector('#quick-task-form .mc-composer__aux');
    if (aux && !composerClose) {
      composerClose = doc.createElement('button');
      composerClose.type = 'button';
      composerClose.className = 'wb-composer-close';
      composerClose.textContent = `✕ ${translate('airGitCollapse', '收起')}`;
      composerClose.addEventListener('click', () => {
        const form = $('quick-task-form');
        if (!form) return;
        root.__airQuickFold?.fold?.();
        // 有草稿时 __airQuickFold.fold() 会保留展开态；工作台允许临时最小化以免挡住列表
        if (!form.classList.contains('is-folded')) {
          form.classList.add('wb-minimized');
          refreshFabLabel();
        }
      });
      aux.append(composerClose);
    }
  }

  function refreshFabLabel() {
    if (!fabLabel) return;
    const form = $('quick-task-form');
    const input = $('quick-task-input');
    const hasDraft = !!(form && form.classList.contains('wb-minimized') && input && input.value.trim());
    if (hasDraft) {
      fabLabel.textContent = isZh() ? '✎ 继续编辑草稿' : '✎ Resume draft';
    } else {
      fabLabel.textContent = `＋ ${translate('airNewTask', '新任务')}`;
    }
  }

  function effectiveCols() {
    const n = currentCols === '1' ? 1 : currentCols === '3' ? 3 : 2;
    if (n === 3 && typeof root.innerWidth === 'number' && root.innerWidth > 0 && root.innerWidth <= 1080) {
      return 2;
    }
    return n;
  }

  function computeDynamicPageSize() {
    const pager = root.MultiCCAirTaskPager;
    const defaultSize = pager?.PAGE_SIZE || 20;
    if (!active) return defaultSize;
    const list = $('directory-task-list');
    if (!list) return defaultSize;
    const availH = list.clientHeight || 0;
    if (availH < 120) return defaultSize;
    const cols = effectiveCols();
    // 工作台下常规任务行高由 CSS 锁定为稳定的 ~50px；不按当前屏随机样本动态采样，
    // 避免单条任务的 badge/摘要高度差导致行数在 N / N±1 间反复跳变闪烁。
    const rowH = WORKBENCH_ROW_HEIGHT;
    const usableH = Math.max(rowH * 4, availH - 8);
    const rows = Math.max(4, Math.floor(usableH / rowH));
    const maxAligned = Math.max(cols, Math.floor(MAX_BACKEND_PAGE_SIZE / cols) * cols);
    const minAligned = Math.max(cols * 4, Math.ceil(12 / cols) * cols);
    return Math.max(minAligned, Math.min(maxAligned, rows * cols));
  }

  function syncPageSize(immediate = false, force = false) {
    const pager = root.MultiCCAirTaskPager;
    if (!pager || typeof pager.setPageSize !== 'function') return;
    if (pageSizeTimer) { root.clearTimeout?.(pageSizeTimer); pageSizeTimer = null; }
    const apply = () => {
      pageSizeTimer = null;
      const list = $('directory-task-list');
      const availH = list?.clientHeight || 0;
      const cols = effectiveCols();
      if (!force && lastSizedH > 0 && lastSizedCols === cols && Math.abs(availH - lastSizedH) < HEIGHT_HYSTERESIS_PX) {
        return;
      }
      const target = computeDynamicPageSize();
      if (availH >= 120) {
        lastSizedH = availH;
        lastSizedCols = cols;
        try { root.localStorage?.setItem(PAGE_SIZE_KEY, String(target)); } catch (_) { /* ignore */ }
      }
      pager.setPageSize(target, { notify: true });
    };
    if (immediate || typeof root.setTimeout !== 'function') apply();
    else pageSizeTimer = root.setTimeout(apply, 140);
  }

  function applyCols(cols, triggerResize = false) {
    currentCols = cols === '1' || cols === '3' ? cols : '2';
    try { root.localStorage?.setItem(COLS_KEY, currentCols); } catch (_) { /* ignore */ }
    const list = $('directory-task-list');
    if (list) list.dataset.wbCols = currentCols;
    if (colSwitch) {
      for (const btn of colSwitch.querySelectorAll('button[data-cols]')) {
        btn.setAttribute('aria-pressed', String(btn.dataset.cols === currentCols));
      }
    }
    if (triggerResize && active) syncPageSize(true, true);
  }

  function setGitOpen(open) {
    const panel = $('directory-git');
    if (!panel || !gitPill) return;
    const next = Boolean(open && active && !panel.hidden);
    panel.classList.toggle('is-wb-open', next);
    gitPill.classList.toggle('is-open', next);
    gitPill.setAttribute('aria-expanded', String(next));
  }

  function toggleGitPopover() {
    const panel = $('directory-git');
    if (!panel) return;
    setGitOpen(!panel.classList.contains('is-wb-open'));
  }

  function syncGitPill() {
    if (!gitPill) return;
    const gitPanel = $('directory-git');
    const empty = $('empty');
    if (!active || !gitPanel || gitPanel.hidden || empty?.classList.contains('is-terminal-mode')) {
      gitPill.hidden = true;
      setGitOpen(false);
      return;
    }
    gitPill.hidden = false;

    const chips = [...doc.querySelectorAll('#directory-git-brief .directory-git-chip')];
    const hasWarn = chips.some(c => c.classList.contains('warn'));
    const warnTexts = chips.filter(c => c.classList.contains('warn')).map(c => {
      const first = c.firstElementChild ? c.firstElementChild.textContent : c.textContent;
      return (first || '').trim();
    }).filter(Boolean);

    const wtSummary = ($('directory-worktree-summary')?.textContent || '').trim();
    const parts = [];
    if (warnTexts.length) {
      parts.push(warnTexts[0]);
    } else if (chips.length) {
      parts.push((chips[0].textContent || '').trim());
    }
    if (wtSummary) {
      const m = wtSummary.match(/\d+/);
      if (m && Number(m[0]) > 0) parts.push(`${m[0]} WT`);
    }
    const joined = parts.join(' · ');
    const hasLeadingIcon = /^[⎇↑↓●✓⚠]/.test(joined);
    const label = joined ? (hasLeadingIcon ? joined : `⎇ ${joined}`) : '⎇ Git';
    if (gitPill.textContent !== label) gitPill.textContent = label;
    gitPill.classList.toggle('is-warn', hasWarn);
    gitPill.title = translate('airCodeAndWorktrees', '代码与 Worktree');
  }

  function syncStatTabs() {
    const stats = $('directory-stats');
    const select = $('directory-task-status');
    if (!stats) return;
    const activeStatus = select ? select.value : 'all';
    for (const btn of stats.querySelectorAll('.directory-stat')) {
      let status = '';
      for (const [tone, st] of STAT_STATUS_BY_TONE) {
        if (btn.classList.contains(tone)) { status = st; break; }
      }
      const isCurrent = Boolean(status && status === activeStatus);
      btn.classList.toggle('is-active', isCurrent);
      btn.setAttribute('aria-pressed', String(isCurrent));
      const small = btn.querySelector('small');
      if (small && small.textContent.trim()) {
        const base = translate('airDirStatClickFilter', '');
        const detail = small.textContent.trim();
        const nextTitle = base && !detail.includes(base) ? `${detail} · ${base}` : detail;
        if (btn.title !== nextTitle) btn.title = nextTitle;
      }
    }
  }

  function wrapRowActions() {
    const list = $('directory-task-list');
    if (!list) return;
    for (const row of list.querySelectorAll('.directory-task-row')) {
      if (row.querySelector('.wb-row-actions')) continue;
      const extras = [...row.children].filter(child => !child.classList.contains('task-row-open'));
      if (!extras.length) continue;
      const box = doc.createElement('div');
      box.className = 'wb-row-actions';
      for (const btn of extras) box.append(btn);
      row.append(box);
    }
  }

  function syncPathTooltip() {
    const state = $('task-state');
    if (!state || !active) return;
    const text = (state.textContent || '').trim();
    if (text && state.title !== text) state.title = text;
  }

  function mountWorkbench() {
    const header = $('task-header');
    const taskTools = $('task-tools');
    const empty = $('empty');
    const toolbar = doc.querySelector('.directory-toolbar');
    const stats = $('directory-stats');
    const panelHead = $('directory-task-panel-head');
    const controls = $('directory-task-controls');
    const sortEl = $('directory-task-sort');
    const countEl = $('directory-overview-count');
    if (!header || !taskTools || !empty || !toolbar || !stats || !panelHead || !controls) return;

    ensureAuxControls();

    // 1. 搬 .directory-toolbar 进 #task-header 右侧（#task-tools 之前）
    if (toolbar.parentElement !== header) {
      taskTools.before(toolbar);
    }
    // 把 Git 胶囊放进工具条（定时任务之后、删除工作区之前）
    const deleteBtn = $('directory-delete');
    const closeBtn = $('directory-layer-close');
    if (gitPill && gitPill.parentElement !== toolbar) {
      if (deleteBtn && deleteBtn.parentElement === toolbar) deleteBtn.before(gitPill);
      else if (closeBtn && closeBtn.parentElement === toolbar) closeBtn.before(gitPill);
      else toolbar.append(gitPill);
    }

    // 2. 搬 #directory-stats 进任务面板表头左侧（与搜索控件同行）
    if (stats.parentElement !== panelHead) {
      controls.before(stats);
    }

    // 3. 把列数切换、排序、计数放进 #directory-task-controls 尾部
    if (colSwitch && colSwitch.parentElement !== controls) controls.append(colSwitch);
    if (sortEl && sortEl.parentElement !== controls) controls.append(sortEl);
    if (countEl && countEl.parentElement !== controls) controls.append(countEl);

    applyCols(currentCols);
    syncStatTabs();
    syncGitPill();
    syncPathTooltip();
    wrapRowActions();
    refreshFabLabel();
    syncPageSize(false);
  }

  function unmountWorkbench() {
    setGitOpen(false);
    if (pageSizeTimer) { root.clearTimeout?.(pageSizeTimer); pageSizeTimer = null; }
    lastSizedH = 0;
    lastSizedCols = 0;
    const empty = $('empty');
    const toolbar = doc.querySelector('.directory-toolbar');
    const stats = $('directory-stats');
    const panel = $('directory-task-panel');
    const headingActions = doc.querySelector('#directory-task-real-heading .directory-task-heading-actions');
    const sortEl = $('directory-task-sort');
    const countEl = $('directory-overview-count');
    const form = $('quick-task-form');

    if (form) form.classList.remove('wb-minimized');
    if (empty && toolbar && toolbar.parentElement !== empty) {
      empty.insertBefore(toolbar, empty.firstChild);
    }
    if (panel && stats && stats.parentElement !== empty) {
      panel.before(stats);
    }
    if (headingActions) {
      if (sortEl && sortEl.parentElement !== headingActions) headingActions.append(sortEl);
      if (countEl && countEl.parentElement !== headingActions) headingActions.append(countEl);
    }
    if (gitPill) gitPill.hidden = true;

    const pager = root.MultiCCAirTaskPager;
    if (pager && typeof pager.setPageSize === 'function') {
      pager.setPageSize(pager.PAGE_SIZE || 20, { notify: true });
    }
  }

  function sync() {
    if (syncing) return;
    syncing = true;
    try {
      const next = shouldEnable();
      if (next !== active) {
        active = next;
        doc.body.classList.toggle('air-dir-workbench', active);
        if (active) mountWorkbench();
        else unmountWorkbench();
      } else if (active) {
        // 防止外部重渲染后节点错位或状态失步
        mountWorkbench();
      }
    } finally {
      syncing = false;
    }
  }

  let rafPending = false;
  function scheduleSync() {
    if (rafPending) return;
    rafPending = true;
    root.requestAnimationFrame(() => {
      rafPending = false;
      sync();
    });
  }

  function init() {
    const header = $('task-header');
    const layout = $('task-layout');
    const memo = $('directory-memo');
    const empty = $('empty');
    const stats = $('directory-stats');
    const list = $('directory-task-list');
    const statusSelect = $('directory-task-status');
    const gitPanel = $('directory-git');
    const form = $('quick-task-form');

    if (!header || !layout || !memo || !empty) return;

    const attrObs = new root.MutationObserver(scheduleSync);
    attrObs.observe(memo, { attributes: true, attributeFilter: ['hidden'] });
    attrObs.observe(layout, { attributes: true, attributeFilter: ['hidden'] });
    attrObs.observe(header, { attributes: true, attributeFilter: ['class'] });
    attrObs.observe(empty, { attributes: true, attributeFilter: ['class'] });

    if (stats) {
      new root.MutationObserver(() => {
        syncStatTabs();
      }).observe(stats, { childList: true });
    }
    if (list) {
      // 列表内容更新时仅包裹行尾操作按钮，绝不重算 pageSize（避免任务状态刷新引发底行跳动）
      new root.MutationObserver(() => {
        wrapRowActions();
      }).observe(list, { childList: true });
      if (typeof root.ResizeObserver === 'function') {
        new root.ResizeObserver(() => {
          if (active) syncPageSize(false);
        }).observe(list);
      }
    }
    if (statusSelect) {
      statusSelect.addEventListener('change', syncStatTabs);
    }
    if (gitPanel) {
      new root.MutationObserver(() => {
        syncGitPill();
      }).observe(gitPanel, { childList: true, subtree: true, characterData: true, attributes: true, attributeFilter: ['hidden'] });
    }
    const taskState = $('task-state');
    if (taskState) {
      new root.MutationObserver(() => {
        syncPathTooltip();
      }).observe(taskState, { childList: true, characterData: true, subtree: true });
    }
    if (form) {
      form.addEventListener('air:quick-task-created', () => {
        form.classList.remove('wb-minimized');
        refreshFabLabel();
      });
      const input = $('quick-task-input');
      if (input) input.addEventListener('input', refreshFabLabel);
      const slot = $('quick-task-slot');
      if (slot) {
        new root.MutationObserver(() => {
          if (slot.contains(form)) {
            form.classList.remove('wb-minimized');
            refreshFabLabel();
          }
        }).observe(slot, { childList: true });
      }
    }

    // 翻页时自动把桌面内滚列表滚回顶部
    for (const id of ['directory-task-prev', 'directory-task-next']) {
      const btn = $(id);
      if (btn) {
        btn.addEventListener('click', () => {
          if (active && list) root.requestAnimationFrame(() => { list.scrollTop = 0; });
        });
      }
    }

    // 点击外部或按 Esc 关闭 Git 浮层
    doc.addEventListener('click', event => {
      const panel = $('directory-git');
      if (!panel || !panel.classList.contains('is-wb-open')) return;
      if (panel.contains(event.target) || (gitPill && gitPill.contains(event.target))) return;
      setGitOpen(false);
    });
    doc.addEventListener('keydown', event => {
      if (event.key === 'Escape') {
        const panel = $('directory-git');
        if (panel && panel.classList.contains('is-wb-open')) {
          setGitOpen(false);
        }
      }
    });

    root.addEventListener('resize', () => {
      scheduleSync();
      if (active) syncPageSize(false);
    });
    sync();
  }

  root.MultiCCAirDirectoryWorkbench = { computeDynamicPageSize, syncPageSize };

  if (doc.readyState === 'loading') doc.addEventListener('DOMContentLoaded', init, { once: true });
  else init();
})(typeof window !== 'undefined' ? window : null);

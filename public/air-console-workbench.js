'use strict';
// 控制台「工作台模式」（桌面 ≥761px）。
//
// 自接线模块，不改 air.js / air-admin.js：
//   1. 当处于控制台（#console-center 可见、#task-header 非聊天态、无首次引导卡 #setup-card）且屏宽 ≥761px 时，
//      给 body 挂 air-console-workbench：
//      · 把 .console-home-top 搬入 #task-header 合并为单行顶栏（快照重建时自动替换旧节点并保留搜索焦点）；
//      · 隐藏桌面端重复的独立 .console-priority 卡片墙（列表顶部第一个快速筛选 Tab 即是「等我处理」）；
//      · 把 #console-task-filters 与 .admin-task-controls 合包在 .wb-console-head 固定表头，
//        把 #console-task-list 与 #console-task-more 包在 .wb-console-scroll 内部滚动区，
//        使任务列表撑满剩余视口且保留 IntersectionObserver 自动加载下一页；
//      · 增加任务 1/2/3 列切换与目录 卡片/列表 切换（localStorage 持久化）；
//      · 把任务行尾操作按钮包进 .wb-row-actions，hover 原位浮显零跳动。
//   2. 离开控制台、打开任务浮层或缩窄到移动端（≤760px）时，原样归位并清理顶栏节点。
(function initAirConsoleWorkbench(root) {
  if (!root || !root.document) return;
  const doc = root.document;
  const $ = id => doc.getElementById(id);
  const DESKTOP_QUERY = '(min-width: 761px)';
  const COLS_KEY = 'multicc.air.consoleCols';
  const DIR_LAYOUT_KEY = 'multicc.air.consoleDirLayout';
  const isZh = () => String(doc.documentElement.lang || '').toLowerCase().startsWith('zh');

  let active = false;
  let syncing = false;
  let currentCols = '2';
  let currentDirLayout = 'grid';
  let mountedTop = null;
  let listObserver = null;
  let observedList = null;

  try {
    const savedCols = root.localStorage?.getItem(COLS_KEY);
    if (savedCols === '1' || savedCols === '2' || savedCols === '3') currentCols = savedCols;
    const savedLayout = root.localStorage?.getItem(DIR_LAYOUT_KEY);
    if (savedLayout === 'grid' || savedLayout === 'table') currentDirLayout = savedLayout;
  } catch (_) { /* ignore storage errors */ }

  function isDesktop() {
    return typeof root.matchMedia === 'function' ? root.matchMedia(DESKTOP_QUERY).matches : false;
  }

  function shouldEnable() {
    if (!isDesktop()) return false;
    const header = $('task-header');
    const center = $('console-center');
    const home = $('console-home');
    const setup = $('setup-card');
    if (!header || !center || !home) return false;
    if (center.hidden) return false;
    if (header.classList.contains('is-chat-header')) return false;
    if (setup && !setup.hidden) return false;
    return true;
  }

  function applyCols(cols) {
    currentCols = cols === '1' || cols === '3' ? cols : '2';
    try { root.localStorage?.setItem(COLS_KEY, currentCols); } catch (_) { /* ignore */ }
    const list = $('console-task-list');
    if (list) list.dataset.wbCols = currentCols;
    const sw = $('console-col-switch');
    if (sw) {
      for (const btn of sw.querySelectorAll('button[data-cols]')) {
        btn.setAttribute('aria-pressed', String(btn.dataset.cols === currentCols));
      }
    }
  }

  function applyDirLayout(layout) {
    currentDirLayout = layout === 'table' ? 'table' : 'grid';
    try { root.localStorage?.setItem(DIR_LAYOUT_KEY, currentDirLayout); } catch (_) { /* ignore */ }
    const grid = $('console-directory-grid');
    if (grid) grid.dataset.wbDirLayout = currentDirLayout;
    const sw = $('console-dir-layout-switch');
    if (sw) {
      for (const btn of sw.querySelectorAll('button[data-dir-layout]')) {
        btn.setAttribute('aria-pressed', String(btn.dataset.dirLayout === currentDirLayout));
      }
    }
  }

  function makeColSwitch() {
    const sw = doc.createElement('div');
    sw.id = 'console-col-switch';
    sw.className = 'task-sort-switch';
    sw.setAttribute('role', 'group');
    sw.setAttribute('aria-label', isZh() ? '任务列表列数' : 'Task list columns');
    const labels = isZh()
      ? [['2', '2列'], ['3', '3列'], ['1', '单列']]
      : [['2', '2 col'], ['3', '3 col'], ['1', '1 col']];
    for (const [val, text] of labels) {
      const btn = doc.createElement('button');
      btn.type = 'button';
      btn.dataset.cols = val;
      btn.textContent = text;
      btn.addEventListener('click', () => applyCols(val));
      sw.append(btn);
    }
    return sw;
  }

  function makeDirLayoutSwitch() {
    const sw = doc.createElement('div');
    sw.id = 'console-dir-layout-switch';
    sw.className = 'task-sort-switch';
    sw.setAttribute('role', 'group');
    sw.setAttribute('aria-label', isZh() ? '目录布局' : 'Directory layout');
    const labels = isZh()
      ? [['grid', '卡片'], ['table', '列表']]
      : [['grid', 'Cards'], ['table', 'List']];
    for (const [val, text] of labels) {
      const btn = doc.createElement('button');
      btn.type = 'button';
      btn.dataset.dirLayout = val;
      btn.textContent = text;
      btn.addEventListener('click', () => applyDirLayout(val));
      sw.append(btn);
    }
    return sw;
  }

  function wrapConsoleRowActions() {
    const list = $('console-task-list');
    if (!list) return;
    for (const row of list.querySelectorAll('.admin-recent-row')) {
      if (row.querySelector('.wb-row-actions')) continue;
      const extras = [...row.children].filter(child => !child.classList.contains('task-row-open'));
      if (!extras.length) continue;
      const box = doc.createElement('div');
      box.className = 'wb-row-actions';
      for (const btn of extras) box.append(btn);
      row.append(box);
    }
  }

  function bindListObserver(list) {
    if (!list || observedList === list) return;
    if (listObserver) listObserver.disconnect();
    observedList = list;
    if (typeof root.MutationObserver === 'function') {
      listObserver = new root.MutationObserver(() => wrapConsoleRowActions());
      listObserver.observe(list, { childList: true });
    }
    wrapConsoleRowActions();
  }

  function mountWorkbench() {
    const header = $('task-header');
    const taskTools = $('task-tools');
    const home = $('console-home');
    if (!header || !taskTools || !home) return;

    // 1. 搬 .console-home-top 进 #task-header；若快照重绘产生了新 top，先保留搜索焦点再替换旧节点
    const freshTop = home.querySelector('.console-home-top');
    if (freshTop) {
      let restoreCaret = null;
      if (mountedTop && mountedTop !== freshTop) {
        const activeEl = doc.activeElement;
        if (activeEl && mountedTop.contains(activeEl) && activeEl.id === 'console-home-search') {
          restoreCaret = typeof activeEl.selectionStart === 'number' ? activeEl.selectionStart : 0;
        }
        if (mountedTop.parentElement === header) mountedTop.remove();
      }
      taskTools.before(freshTop);
      mountedTop = freshTop;
      if (restoreCaret !== null) {
        const nextSearch = $('console-home-search');
        try {
          nextSearch?.focus();
          nextSearch?.setSelectionRange?.(restoreCaret, restoreCaret);
        } catch (_) { /* noop */ }
      }
    }

    // 2. 任务面板表头合一 + 列表与「加载更多」共享内部滚动容器
    const panel = $('console-task-panel');
    if (panel) {
      const filters = $('console-task-filters');
      const controls = panel.querySelector('.admin-task-controls');
      const list = $('console-task-list');
      const more = $('console-task-more');

      let head = panel.querySelector('.wb-console-head');
      if (!head && filters && controls) {
        head = doc.createElement('div');
        head.className = 'wb-console-head';
        panel.insertBefore(head, panel.firstChild);
      }
      if (head) {
        if (filters && filters.parentElement !== head) head.append(filters);
        if (controls && controls.parentElement !== head) head.append(controls);
      }

      if (controls && !$('console-col-switch')) {
        const sortEl = $('console-task-sort');
        const colSw = makeColSwitch();
        if (sortEl && sortEl.parentElement === controls) sortEl.before(colSw);
        else controls.append(colSw);
      }

      let scroller = panel.querySelector('.wb-console-scroll');
      if (!scroller && list) {
        scroller = doc.createElement('div');
        scroller.className = 'wb-console-scroll';
        panel.append(scroller);
      }
      if (scroller) {
        if (list && list.parentElement !== scroller) scroller.append(list);
        if (more && more.parentElement !== scroller) scroller.append(more);
      }

      applyCols(currentCols);
      bindListObserver(list);
    }

    // 3. 按目录视图：挂入卡片/列表切换器
    const dirHead = home.querySelector('.console-directories > .admin-panel-head');
    if (dirHead && !$('console-dir-layout-switch')) {
      dirHead.append(makeDirLayoutSwitch());
    }
    applyDirLayout(currentDirLayout);
  }

  function unmountWorkbench() {
    const header = $('task-header');
    const home = $('console-home');
    if (mountedTop) {
      if (home && home.isConnected && !home.querySelector('.console-home-top')) {
        home.insertBefore(mountedTop, home.firstChild);
      } else if (mountedTop.parentElement === header) {
        mountedTop.remove();
      }
      mountedTop = null;
    }

    const panel = $('console-task-panel');
    if (panel) {
      const head = panel.querySelector('.wb-console-head');
      if (head) {
        while (head.firstChild) panel.insertBefore(head.firstChild, head);
        head.remove();
      }
      const scroller = panel.querySelector('.wb-console-scroll');
      if (scroller) {
        while (scroller.firstChild) panel.insertBefore(scroller.firstChild, scroller);
        scroller.remove();
      }
    }
  }

  function sync() {
    if (syncing) return;
    syncing = true;
    try {
      const next = shouldEnable();
      if (next !== active) {
        active = next;
        doc.body.classList.toggle('air-console-workbench', active);
        if (active) mountWorkbench();
        else unmountWorkbench();
      } else if (active) {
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
    const center = $('console-center');
    const content = $('console-content');
    const setup = $('setup-card');
    if (!header || !center || !content) return;

    const attrObs = new root.MutationObserver(scheduleSync);
    attrObs.observe(center, { attributes: true, attributeFilter: ['hidden'] });
    attrObs.observe(header, { attributes: true, attributeFilter: ['class'] });
    if (setup) attrObs.observe(setup, { attributes: true, attributeFilter: ['hidden'] });

    // 控制台快照重绘会整块 replaceChildren(#console-home)，这里即时同步接管（不延迟一帧以防闪烁）
    new root.MutationObserver(() => sync()).observe(content, { childList: true });

    root.addEventListener('resize', scheduleSync);
    sync();
  }

  if (doc.readyState === 'loading') doc.addEventListener('DOMContentLoaded', init, { once: true });
  else init();
})(typeof window !== 'undefined' ? window : null);

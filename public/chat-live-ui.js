(function attachMultiCCChatLiveUi(global) {
  'use strict';

  // 数字格式的唯一来源（shared/format.js，页面里先于本文件加载）。Node 侧的沙箱里
  // 没有页面全局，也没有 require，所以三种取法都留着 —— 测试要么注入
  // MultiCCFormat，要么让它落到 require 上。
  const FMT = (typeof window !== 'undefined' && window.MultiCCFormat)
    || (typeof globalThis !== 'undefined' && globalThis.MultiCCFormat)
    || (typeof require === 'function' ? require('./shared/format.js') : null);

  const errorModel = global.MultiCCErrorEnvelope
    || (typeof module === 'object' && module.exports ? require('./error-envelope') : null);
  const tokenReadout = global.MultiCCChatTokenReadout
    || (typeof require === 'function' ? require('./chat-token-readout.js') : null);

  // 文案走 i18n：浏览器里用 i18n.js 的 t()（就是 global.t），Node 测试或还在用旧
  // 目录时回落到中文默认值——断言正是按中文写的。两条路径都插值，结果一致。
  function tt(key, fallback, params) {
    const out = typeof global.t === 'function' ? global.t(key, params) : '';
    if (out && out !== key) return out;
    return Object.keys(params || {}).reduce((text, name) => (
      text.split(`{${name}}`).join(String(params[name]))
    ), fallback);
  }

  // 模型归属行（页脚最后一行，「由 X 产出」）的两个显示名都取自
  // public/provider-catalog.js —— 它是车道显示名与内置官方线路名翻译的**唯一**副本
  // （app 侧由 cli_display.dart 镜像，别再在这里造第三张表）。目录查不到就退回原始
  // id：把不认识的车道显示成别的产品名比显示 id 更糟。
  function providerCatalog() {
    return global.MultiCCProviderCatalog
      || (typeof require === 'function' ? require('./provider-catalog.js') : null)
      || null;
  }

  // [车道显示名, 线路显示名, 模型] 里非空的三段。归属字段本体由服务端清洗过
  // （空串 / `_default_` 不会出现），这里只负责显示。
  function modelAttributionSegments(attribution) {
    const source = attribution && typeof attribution === 'object' ? attribution : {};
    // `_default_` 是服务端的「没显式选线路」哨兵，服务端本该已经丢掉它 —— 这里再兜
    // 一道，因为两端面对同一份输入必须显示相同的东西（App 侧 ModelAttribution 也丢），
    // 否则一条 `_default_` 就会在 Web 上被当成线路名念出来。
    const text = value => {
      const out = value == null ? '' : String(value).trim();
      return out === '_default_' ? '' : out;
    };
    const catalog = providerCatalog();
    const cli = text(source.cli);
    const providerName = text(source.providerName);
    const providerId = text(source.providerId);
    const lane = cli && catalog && catalog.cliDisplayName ? catalog.cliDisplayName(cli) : cli;
    // 内置官方线路名（'Codex 官方'）是记录里的数据，按身份翻译；普通线路名原样。
    const official = providerName && catalog && catalog.providerDisplayName
      ? catalog.providerDisplayName(providerName) : '';
    const route = official || providerName || providerId;
    return [lane, route, text(source.model)].filter(Boolean);
  }

  function bindHeaderMoreMenu(options) {
    const opts = options || {};
    const win = opts.window || global;
    const doc = opts.document || win.document;
    const button = opts.button;
    const menu = opts.menu;
    const wrap = opts.wrap;
    const ids = opts.ids || [];
    let backdrop = null;
    let savedStyle = null;

    function close() {
      if (typeof menu?.hidePopover === 'function' && menu.matches(':popover-open')) menu.hidePopover();
      menu?.classList.remove('open');
      button?.setAttribute('aria-expanded', 'false');
      if (savedStyle !== null) { menu.style.cssText = savedStyle; savedStyle = null; }
      if (menu && wrap && menu.parentElement !== wrap) wrap.appendChild(menu);
      backdrop?.remove();
      backdrop = null;
    }

    function open() {
      close();
      if (!menu) return;
      savedStyle = menu.style.cssText;
      // The header can be inside a backdrop-filter/transform stacking context.
      // The browser top layer puts the menu above tool cards regardless of it.
      const topLayer = typeof menu.showPopover === 'function';
      doc.body.appendChild(menu);
      if (topLayer) menu.setAttribute('popover', 'manual');
      // Air moves the trigger into the host page's task header and hides the
      // in-frame button. With no visible trigger rect, anchor the dropdown to
      // the frame's top-right so it still reads as opening from that header.
      const visibleButton = button && button.getClientRects().length > 0 ? button : null;
      const rect = visibleButton ? visibleButton.getBoundingClientRect() : null;
      if (win.innerWidth <= 760) {
        menu.style.cssText += ';margin:0;bottom:auto;';
        backdrop = doc.createElement('div');
        backdrop.style.cssText = 'position:fixed;inset:0;z-index:9999;background:var(--chat-overlay);display:flex;align-items:center;justify-content:center;padding:16px;';
        backdrop.appendChild(menu);
        doc.body.appendChild(backdrop);
        backdrop.addEventListener('click', event => { if (event.target === backdrop) close(); });
      } else {
        const top = rect ? rect.bottom + 6 : 10;
        menu.style.cssText += `;position:fixed;margin:0;transform:none;right:12px;left:auto;top:${top}px;max-width:calc(100vw - 24px);max-height:calc(100dvh - ${top + 12}px);overflow-y:auto;z-index:10000;`;
      }
      menu?.classList.add('open');
      if (topLayer) menu.showPopover();
      if (win.innerWidth > 760) {
        const width = menu.getBoundingClientRect().width;
        const anchorRight = rect ? rect.right : win.innerWidth - 12;
        menu.style.left = `${Math.max(12, Math.min(anchorRight - width, win.innerWidth - width - 12))}px`;
        menu.style.right = 'auto';
      }
      button?.setAttribute('aria-expanded', 'true');
    }

    // 聊天页的所有入口共用 Air 布局；各宽度下都把这些操作收进「更多」。
    function sync() {
      if (!menu || !wrap || !doc.getElementById('header')) return;
      for (const id of new Set(ids)) {
        const element = doc.getElementById(id);
        if (element && element.parentElement !== menu) menu.appendChild(element);
      }
    }

    button?.addEventListener('click', event => {
      event.stopPropagation();
      if (!menu?.classList.contains('open')) open();
      else close();
    });
    menu?.addEventListener('click', event => { if (event.target.closest('.hdr-btn')) close(); });
    doc.addEventListener('click', event => {
      if (wrap && !wrap.contains(event.target) && !menu?.contains(event.target)
          && (!backdrop || !backdrop.contains(event.target))) close();
    });
    doc.addEventListener('keydown', event => {
      if (event.key === 'Escape' && menu?.classList.contains('open')) { close(); button?.focus(); }
    });
    win.addEventListener('resize', sync);
    win.setTimeout(sync, 0);
    return Object.freeze({ sync, open, close, isOpen: () => !!menu?.classList.contains('open') });
  }

  function mergeRequestUsage(current, usage) {
    const hasInput = typeof usage.input_tokens === 'number';
    const hasWrite = typeof usage.cache_creation_input_tokens === 'number';
    const hasRead = typeof usage.cache_read_input_tokens === 'number';
    const hasOutput = typeof usage.output_tokens === 'number';
    const rawFresh = hasInput ? usage.input_tokens : 0;
    const rawWrite = hasWrite ? usage.cache_creation_input_tokens : 0;
    const rawRead = hasRead ? usage.cache_read_input_tokens : 0;
    const rawOutput = hasOutput ? usage.output_tokens : 0;
    const prevCache = current.cacheWrite + current.cacheRead;
    const newCache = rawWrite + rawRead;
    const newPrompt = rawFresh + newCache;
    if (newPrompt > 0 && newCache > prevCache) {
      if (hasInput) current.inputTokens = rawFresh;
      if (hasWrite) current.cacheWrite = rawWrite;
      if (hasRead) current.cacheRead = rawRead;
    } else {
      if (hasInput && rawFresh > current.inputTokens && (prevCache === 0 || newCache === prevCache)) {
        current.inputTokens = rawFresh;
      }
      if (hasWrite && rawWrite > current.cacheWrite) current.cacheWrite = rawWrite;
      if (hasRead && rawRead > current.cacheRead) current.cacheRead = rawRead;
    }
    if (hasOutput && rawOutput > current.outputTokens) current.outputTokens = rawOutput;
  }

  function accumulateLiveUsage(usage, bucket, phase) {
    if (!usage) return bucket;
    const next = bucket || {
      inputTokens: 0, outputTokens: 0, cacheWrite: 0, cacheRead: 0,
      _committed: { inputTokens: 0, outputTokens: 0, cacheWrite: 0, cacheRead: 0 },
      _current: null,
    };
    if (tokenReadout?.isWeb2ApiEstimate?.(usage)) {
      next.breakdownKnown = false;
      next.usageSource = usage.usageSource;
    }
    if (!next._committed) {
      next._committed = {
        inputTokens: next.inputTokens || 0,
        outputTokens: next.outputTokens || 0,
        cacheWrite: next.cacheWrite || 0,
        cacheRead: next.cacheRead || 0,
      };
      next._current = null;
    }
    if (phase === 'start') {
      if (next._current) {
        next._committed.inputTokens += next._current.inputTokens;
        next._committed.outputTokens += next._current.outputTokens;
        next._committed.cacheWrite += next._current.cacheWrite;
        next._committed.cacheRead += next._current.cacheRead;
      }
      next._current = {
        inputTokens: typeof usage.input_tokens === 'number' ? usage.input_tokens : 0,
        outputTokens: typeof usage.output_tokens === 'number' ? usage.output_tokens : 0,
        cacheWrite: typeof usage.cache_creation_input_tokens === 'number' ? usage.cache_creation_input_tokens : 0,
        cacheRead: typeof usage.cache_read_input_tokens === 'number' ? usage.cache_read_input_tokens : 0,
      };
    } else if (phase === 'delta') {
      if (!next._current) {
        next._current = { inputTokens: 0, outputTokens: 0, cacheWrite: 0, cacheRead: 0 };
      }
      mergeRequestUsage(next._current, usage);
    } else {
      if (typeof usage.input_tokens === 'number') next._committed.inputTokens += usage.input_tokens;
      if (typeof usage.output_tokens === 'number' && usage.output_tokens > next._committed.outputTokens) {
        next._committed.outputTokens = usage.output_tokens;
      }
      if (typeof usage.cache_creation_input_tokens === 'number') next._committed.cacheWrite += usage.cache_creation_input_tokens;
      if (typeof usage.cache_read_input_tokens === 'number') next._committed.cacheRead += usage.cache_read_input_tokens;
    }
    const cur = next._current;
    next.inputTokens = next._committed.inputTokens + (cur ? cur.inputTokens : 0);
    next.outputTokens = next._committed.outputTokens + (cur ? cur.outputTokens : 0);
    next.cacheWrite = next._committed.cacheWrite + (cur ? cur.cacheWrite : 0);
    next.cacheRead = next._committed.cacheRead + (cur ? cur.cacheRead : 0);
    return next;
  }

  // 一段测出来的墙钟时间走全站唯一那份（shared/format.js）。原来这一份少一个空格
  // （「1m3s」），跟对话记录里那份（「1m 3s」）同一个意思却长得不一样。
  function fmtDuration(ms) {
    return FMT.formatDuration(ms);
  }

  function createLiveUi(options) {
    const opts = options || {};
    const doc = opts.document || global.document;
    const win = opts.window || global;
    const messagesEl = opts.messagesEl;
    const translate = opts.translate || (key => key);
    const maybeScroll = opts.maybeScrollToBottom || (() => {});
    const retryTransport = opts.retryTransport || (() => {});
    const onManualRetry = typeof opts.onManualRetry === 'function' ? opts.onManualRetry : null;
    const isRestarting = opts.isRestarting || (() => false);
    const debug = opts.debug || (() => {});
    const setTimer = opts.setTimeout || global.setTimeout.bind(global);
    const clearTimer = opts.clearTimeout || global.clearTimeout.bind(global);
    // Optional host hook: when the user manually dismisses a background-task
    // danmaku row, notify the host with its task id so it can (best-effort)
    // request a real cancel. Absent → the ✕ button just clears the row locally.
    const onDanmakuDismiss = opts.onDanmakuDismiss || null;
    // Placement store for the danmaku floating dock — bare localStorage keys,
    // following the project convention (e.g. voiceOutputEnabled). Hosts may
    // inject opts.storage; without one (and without a real localStorage, as in
    // unit tests) persistence is simply disabled.
    function dockStore() {
      if (opts.storage) return opts.storage;
      try { return global.localStorage || null; } catch (_) { return null; }
    }
    // Optional host hook: manually declare this waiting turn succeeded. This is
    // a turn outcome, not a TaskBoard lifecycle mutation.
    const onMarkTurnSucceeded = opts.onMarkTurnSucceeded || null;
    // Optional host hook: declare a 「需要交互」 succeeded turn 「达成目标」 by hand
    // (goalState only; the letter stays D, the TaskBoard lifecycle untouched).
    const onMarkGoalAchieved = opts.onMarkGoalAchieved || null;
    const onCancelTask = opts.onCancelTask || null;
    // Live streaming predicate owned by the host turn lifecycle: classifyState
    // 'P' alone can persist during assessing, Aux outage, or stranded schedule
    // recovery when no turn is actually running. The cancel pill only acts on
    // a live in-flight turn.
    const isStreamingFn = typeof opts.isStreaming === 'function' ? opts.isStreaming : null;
    // 「需要交互」→「达成目标」不占状态条位置：桌面悬停、触屏长按状态标签，
    // 浮出一个确认小窗（#ac-goal-pop，position:fixed 挂在 body 下，不被状态条
    // 的 overflow 裁掉），点「确认」才改。只在 bar 带 can-mark-goal 时生效。
    const goalPop = (() => {
      const stateEl = doc.getElementById('ac-state');
      const pop = doc.getElementById('ac-goal-pop');
      const okBtn = doc.getElementById('ac-goal-pop-ok');
      if (!stateEl || !pop || !okBtn) return { sync() {} };
      const bar = () => doc.getElementById('aux-classify-bar');
      const enabled = () => !!bar()?.classList.contains('can-mark-goal')
        && !doc.body?.classList.contains('chat-read-only');
      let showTimer = null, hideTimer = null, pressTimer = null, pressed = false;
      const clear = () => { clearTimeout(showTimer); clearTimeout(hideTimer); };
      function place() {
        const r = stateEl.getBoundingClientRect();
        const vw = global.innerWidth || doc.documentElement.clientWidth || 0;
        pop.style.top = `${Math.round(r.bottom + 6)}px`;
        const w = pop.offsetWidth || 0;
        pop.style.left = `${Math.max(8, Math.min(Math.round(r.left), vw - w - 8))}px`;
      }
      function show() {
        clear();
        if (!enabled()) return;
        okBtn.disabled = false;
        pop.hidden = false;
        place();
      }
      function hide() { clear(); pop.hidden = true; }
      const hideSoon = () => { clearTimeout(hideTimer); hideTimer = setTimeout(hide, 220); };
      // 桌面：鼠标悬停（只认 mouse，触屏的模拟 hover 交给长按分支）。
      stateEl.addEventListener('pointerenter', e => {
        if (e.pointerType !== 'mouse' || !enabled()) return;
        clearTimeout(hideTimer); clearTimeout(showTimer); showTimer = setTimeout(show, 250);
      });
      stateEl.addEventListener('pointerleave', e => { if (e.pointerType === 'mouse') { clearTimeout(showTimer); hideSoon(); } });
      pop.addEventListener('pointerenter', e => { if (e.pointerType === 'mouse') clearTimeout(hideTimer); });
      pop.addEventListener('pointerleave', e => { if (e.pointerType === 'mouse') hideSoon(); });
      // 触屏：长按 500ms 浮出；移动/松手提前则取消。长按不能顺带弹系统菜单或选中文字。
      stateEl.addEventListener('touchstart', () => {
        if (!enabled()) return;
        pressed = false; clearTimeout(pressTimer);
        pressTimer = setTimeout(() => { pressed = true; show(); }, 500);
      }, { passive: true });
      for (const type of ['touchend', 'touchmove', 'touchcancel']) {
        stateEl.addEventListener(type, e => {
          clearTimeout(pressTimer);
          if (type === 'touchend' && pressed && e.cancelable) e.preventDefault();
        });
      }
      stateEl.addEventListener('contextmenu', e => { if (enabled()) e.preventDefault(); });
      // 键盘：可聚焦的标签上按 Enter/空格同样浮出。
      stateEl.addEventListener('keydown', e => {
        if (!enabled() || (e.key !== 'Enter' && e.key !== ' ')) return;
        e.preventDefault(); show(); okBtn.focus?.();
      });
      // 点浮窗外 / Esc / 滚动：收起。
      doc.addEventListener('pointerdown', e => {
        if (!pop.hidden && !pop.contains(e.target) && !stateEl.contains(e.target)) hide();
      }, true);
      doc.addEventListener('keydown', e => { if (e.key === 'Escape' && !pop.hidden) hide(); });
      global.addEventListener?.('scroll', () => { if (!pop.hidden) hide(); }, true);
      okBtn.addEventListener('click', () => {
        okBtn.disabled = true;
        hide();
        try { if (onMarkGoalAchieved) onMarkGoalAchieved(); } catch (_) {}
      });
      return {
        sync(can) {
          stateEl.classList.toggle('ac-state-editable', can);
          if (can) {
            stateEl.tabIndex = 0;
            stateEl.title = translate('markGoalAchievedHint');
          } else {
            stateEl.removeAttribute('tabindex');
            stateEl.removeAttribute('title');
            hide();
          }
        },
      };
    })();
    const _markDoneBtn = doc.getElementById('ac-mark-done');
    if (_markDoneBtn) {
      _markDoneBtn.addEventListener('click', () => {
        _markDoneBtn.disabled = true;
        try { if (onMarkTurnSucceeded) onMarkTurnSucceeded(); } catch (_) {}
      });
    }
    const _cancelTaskBtn = doc.getElementById('ac-cancel-task');
    if (_cancelTaskBtn) {
      _cancelTaskBtn.addEventListener('click', () => {
        _cancelTaskBtn.disabled = true;
        try { if (onCancelTask) onCancelTask(); } catch (_) {}
      });
    }

    const danmaku = {
      collapsed: false,
      hideTimer: null,
      fadeTimer: null,
      initialized: false,
      rows: new Map(),
    };
    const DANMAKU_MAX_ROWS = 8;
    const DANMAKU_AUTOHIDE_MS = 5000;
    const DANMAKU_STALE_MS = 180000;
    // Draggable floating entry for the danmaku panel (web parity of the App's
    // BackgroundTasksFloatingDock): a compact fab that only exists while task
    // rows do, expands the anchored panel on tap, and snaps to the nearest
    // screen edge on drag release. Placement persists as side + vertical
    // fraction, written exactly once per release.
    const danmakuDock = {
      expanded: false,
      sideRight: false,
      dy: 1,             // 0 = top of the band, 1 = bottom (near the input bar)
      drag: null,        // live pointer drag; null when snapped
      suppressClick: false,
      initialized: false,
    };
    const DANMAKU_DOCK_SIZE = 48;
    const DANMAKU_DOCK_MARGIN = 10;
    const DANMAKU_DOCK_TOP = 54;     // below the chat header
    const DANMAKU_DOCK_BOTTOM = 120; // clears the input bar / voice controls
    const DANMAKU_DOCK_DRAG_SLOP = 6;
    let thinkingEl = null;
    let disconnectBannerEl = null;
    let titleTimer = null;
    let titleDots = 0;

    function metric(parent, className, text, title) {
      const span = doc.createElement('span');
      span.className = className;
      span.textContent = text;
      if (title) span.title = title;
      parent.appendChild(span);
      return span;
    }

    // Every per-message token line uses one format: a 主 row (fresh ↑入 / ↓出 plus
    // ♻读 / ♻写 cache), and a 辅 row in the same shape only when the sub-agents
    // ran on a separately configured provider/model. Sub-agent work on the main
    // model is the main model's usage and folds into 主. Plain `usage` (history
    // turns without a split) is the 主 row.
    function tokenBucket(value) {
      return value ? {
        input: value.inputTokens || 0, output: value.outputTokens || 0,
        cacheRead: value.cacheRead || 0, cacheWrite: value.cacheWrite || 0,
        cacheUnknown: value.breakdownKnown === false,
        estimated: tokenReadout?.isWeb2ApiEstimate?.(value),
      } : null;
    }
    function bucketTotal(part) { return part ? part.input + part.output + part.cacheRead + part.cacheWrite : 0; }
    function hasSeparateSubModel(roleBreakdown) {
      const subs = roleBreakdown.subByProvider || [];
      const mains = roleBreakdown.mainByProvider || [];
      if (!subs.length || !mains.length) return true;
      const key = entry => `${entry.providerId || ''}|${entry.model || ''}`;
      const mainKeys = new Set(mains.map(key));
      return subs.some(entry => !mainKeys.has(key(entry)));
    }
    function splitUsageRoles(usage, roleBreakdown) {
      let main = roleBreakdown ? tokenBucket(roleBreakdown.main) : null;
      let sub = roleBreakdown ? tokenBucket(roleBreakdown.sub) : null;
      if (!bucketTotal(main) && usage) {
        main = {
          input: usage.input_tokens || 0, output: usage.output_tokens || 0,
          cacheRead: usage.cache_read_input_tokens || 0, cacheWrite: usage.cache_creation_input_tokens || 0,
        };
      }
      if (main && tokenReadout?.isWeb2ApiEstimate?.(usage)) {
        main.estimated = true;
        main.cacheUnknown = true;
      }
      if (!bucketTotal(sub)) sub = null;
      if (sub && !hasSeparateSubModel(roleBreakdown)) {
        main = main || tokenBucket({});
        for (const field of ['input', 'output', 'cacheRead', 'cacheWrite']) main[field] += sub[field];
        main.cacheUnknown ||= sub.cacheUnknown;
        main.estimated ||= sub.estimated;
        sub = null;
      }
      return { main: bucketTotal(main) ? main : null, sub };
    }

    function buildUsageLine(usage, roleBreakdown) {
      const { main, sub } = splitUsageRoles(usage, roleBreakdown);
      if (!main && !sub) return null;
      const number = value => FMT.groupedNumber(Number(value || 0));
      // token 数的紧凑写法与用量面板同一份（shared/format.js）。
      const short = value => FMT.formatTokenCount(value);
      const line = doc.createElement('div');
      line.className = 'msg-usage';
      const tokenLine = (key, fallback, part) => {
        if (part.cacheUnknown) {
          const prefix = part.estimated ? '≈' : '';
          const label = part === main ? tt('usageRoleMain', '主') : tt('usageRoleSub', '辅');
          return label + ' · ' + tt('usageNoCacheDetail', '输入 {input} · 输出 {output} · 缓存未上报', {
            input: prefix + number(part.input), output: prefix + number(part.output),
          });
        }
        return tt(key, fallback, {
          input: number(part.input), output: number(part.output),
          read: number(part.cacheRead), write: number(part.cacheWrite),
        });
      };
      let tooltip = tt('usageMsgTokenTitle', '本条消息 token 用量（非会话累计）') + '\n';
      if (main) tooltip += tokenLine('usageMsgTokenMainLine', '— 主 — 输入 {input} 输出 {output} 缓存读 {read} 缓存写 {write}', main) + '\n';
      if (sub) {
        tooltip += tokenLine('usageMsgTokenSubLine', '— 辅 — 输入 {input} 输出 {output} 缓存读 {read} 缓存写 {write}', sub) + '\n';
        for (const provider of (roleBreakdown.subByProvider || [])) {
          const prefix = tokenReadout?.isWeb2ApiEstimate?.(provider) ? '≈' : '';
          tooltip += `    · ${tt('usageMsgTokenProviderLine', '{name} / {model}: ↑入 {input} ↓出 {output}', {
            name: provider.name || provider.providerId, model: provider.model || '?',
            input: prefix + number(provider.inputTokens), output: prefix + number(provider.outputTokens),
          })}\n`;
        }
      }
      line.title = tooltip.trim();
      const row = (labelKey, fallback, part) => {
        const group = doc.createElement('span');
        group.className = 'u-row';
        metric(group, 'u-role', tt(labelKey, fallback));
        const prefix = part.estimated ? '≈' : '';
        metric(group, 'u-in', tt('usageBadgeIn', '↑入 {n}', { n: prefix + short(part.input) }));
        metric(group, 'u-out', tt('usageBadgeOut', '↓出 {n}', { n: prefix + short(part.output) }));
        if (part.cacheUnknown) {
          metric(group, 'u-cache', tt('usageCacheUnreported', '缓存未上报'));
        } else {
          metric(group, 'u-cache', tt('usageBadgeCacheRead', '♻读 {n}', { n: short(part.cacheRead) }));
          metric(group, 'u-cache', tt('usageBadgeCacheWrite', '♻写 {n}', { n: short(part.cacheWrite) }));
        }
        line.appendChild(group);
      };
      if (main) row('usageRoleMain', '主', main);
      if (sub) row('usageRoleSub', '辅', sub);
      return line;
    }

    function buildTimingLine(message) {
      const timestamp = Number(message && message.ts);
      const hasTimestamp = Number.isFinite(timestamp) && timestamp > 0;
      const duration = Number(message && message.durationMs);
      const hasDuration = Number.isFinite(duration) && duration >= 0;
      if (!hasTimestamp && !hasDuration) return null;
      const line = doc.createElement('div');
      line.className = 'msg-timing';
      // flex-wrap mirrors .msg-usage: the clock and the duration wrap onto a
      // second line on a narrow bubble instead of being pushed past its edge.
      // Color stays in CSS (.msg-timing / .msg.user > .msg-timing) so themes
      // and bubble surfaces own contrast without !important overrides.
      line.style.cssText = 'font-size:11px;display:flex;flex-wrap:wrap;gap:10px;padding:1px 0;';
      if (hasTimestamp) {
        const date = new Date(timestamp);
        const clock = [date.getHours(), date.getMinutes(), date.getSeconds()]
          .map(value => String(value).padStart(2, '0')).join(':');
        const today = new Date();
        const sameDay = date.getFullYear() === today.getFullYear()
          && date.getMonth() === today.getMonth() && date.getDate() === today.getDate();
        const sameYear = date.getFullYear() === today.getFullYear();
        const day = [date.getMonth() + 1, date.getDate()]
          .map(value => String(value).padStart(2, '0')).join('-');
        const shown = sameDay ? clock : `${sameYear ? '' : `${date.getFullYear()}-`}${day} ${clock}`;
        const clockTip = message && message.role === 'user'
          ? tt('usageTimingTooltipSend', '发送时间')
          : tt('usageTimingTooltipReply', '回复时间');
        metric(line, '', `🕰 ${shown}`, clockTip);
      }
      if (hasDuration) metric(line, '', `⏱ ${fmtDuration(duration)}`, tt('usageTimingTooltipDuration', '本次交互耗时'));
      return line;
    }

    function attachUsageLine(bubbleEl, usage, roleBreakdown) {
      if (!bubbleEl) return;
      const content = bubbleEl.querySelector('.msg-content');
      if (!content) return;
      content.querySelector('.msg-usage')?.remove();
      const line = buildUsageLine(usage, roleBreakdown);
      if (line) content.appendChild(line);
    }

    // 模型归属：一小段淡淡的小字，贴在**时间行的最右端**，不额外占一行（页脚本来就
    // 有一行写着这轮跑了多久，右边是空的）。服务端只在真的有归属信息时才发这个字段，
    // 所以「没有字段 → 不渲染」是调用方的判断；这里没有可显示的三段时同样返回 null，
    // 绝不留一个空壳。用 span：它要落进别的行里当一个 flex 项。
    function buildModelAttributionLine(attribution) {
      const segments = modelAttributionSegments(attribution);
      if (!segments.length) return null;
      const line = doc.createElement('span');
      line.className = 'msg-model-attribution';
      line.textContent = tt('chatModelAttribution', '由 {what} 产出', { what: segments.join(' · ') });
      line.title = tt('chatModelAttributionHint',
        '这条消息由哪个模型产出。同一段会话里可以换过多次，所以逐条标注。');
      return line;
    }

    // ── 流式状态行（消息最底部那一行）──
    // [动态点] [状态文字] ……………… [由 X 产出]
    // · 动态点：这条回复还在生成。
    // · 状态文字：有后台任务时显示后台任务（chat-bg-activity 写 'bg'），没有时显示主
    //   流程最近一次工具调用（chat-event-controller 写 'tool'）。两路各写各的槽位，
    //   这里按「后台优先」挑一个显示，谁都不用知道对方。
    // · 归属：自动选线时提前挂上的「由 X 产出」，贴最右端；窄了缩宽并跑马灯。
    // 它始终是 .msg-content 的最后一个子节点：流式期间正文 / 工具卡片不断 append，
    // MutationObserver 把它推回末尾。轮次结束（finishStreaming）整行摘掉，归属由
    // result 挂回「N tools · 时长」行最右端。
    function contentOf(target) {
      if (!target) return null;
      if ((target.classList && target.classList.contains('msg-content'))
        || String(target.className || '').split(/\s+/).includes('msg-content')) return target;
      return target.querySelector ? target.querySelector('.msg-content') : null;
    }

    function removeStreamTail(target) {
      const content = contentOf(target);
      if (!content) return;
      const tail = content.querySelector('.msg-stream-tail');
      if (tail) {
        tail._mcObserver?.disconnect?.();
        tail._mcResize?.disconnect?.();
        tail.remove();
      }
      content.classList?.remove('has-stream-tail');
      content.classList?.remove('has-bg-task');
    }

    function updateTailMarquee(clip) {
      const line = clip && clip.firstElementChild;
      if (!clip || !line || !clip.isConnected) return;
      const overflow = Math.ceil((line.scrollWidth || 0) - (clip.clientWidth || 0));
      if (overflow > 2) {
        clip.style.setProperty('--mc-marquee-shift', `${-overflow}px`);
        clip.style.setProperty('--mc-marquee-duration', `${Math.max(4, Math.round(overflow / 25) + 3)}s`);
        clip.classList.add('marquee');
      } else {
        clip.classList.remove('marquee');
        clip.style.removeProperty('--mc-marquee-shift');
      }
    }

    // 生成中的气泡（content 带 streaming-dot）总是能建；已结束的气泡只有后台任务
    // 状态行（allowFinished）才建 —— 「任务还在跑」比「这一轮说完了」更值得可见。
    function ensureStreamTail(target, options = {}) {
      const content = contentOf(target);
      if (!content || !content.classList) return null;
      const streaming = content.classList.contains('streaming-dot');
      if (!streaming && options.allowFinished !== true) return null;
      const existing = content.querySelector('.msg-stream-tail');
      if (existing) return existing;
      if (!streaming) content.classList.add('has-bg-task');
      const tail = doc.createElement('div');
      tail.className = 'msg-stream-tail';
      const dot = doc.createElement('span');
      dot.className = 'msg-stream-tail-dot';
      const status = doc.createElement('span');
      status.className = 'msg-stream-tail-status';
      const clip = doc.createElement('span');
      clip.className = 'msg-stream-tail-clip';
      tail.append(dot, status, clip);
      tail._mcStatus = { bg: null, tool: null };
      content.appendChild(tail);
      content.classList.add('has-stream-tail');
      const MO = win && win.MutationObserver;
      if (typeof MO === 'function') {
        const observer = new MO(() => {
          if (!tail.parentNode || !content.classList.contains('streaming-dot')) { observer.disconnect(); return; }
          if (tail.nextSibling) content.appendChild(tail);
        });
        observer.observe(content, { childList: true });
        tail._mcObserver = observer;
      }
      const RO = win && win.ResizeObserver;
      if (typeof RO === 'function') {
        const ro = new RO(() => updateTailMarquee(clip));
        ro.observe(clip);
        tail._mcResize = ro;
      }
      return tail;
    }

    function paintStreamStatus(tail) {
      const status = tail.querySelector('.msg-stream-tail-status');
      if (!status) return;
      const slots = tail._mcStatus || {};
      const pick = (slots.bg && slots.bg.text) ? slots.bg : (slots.tool && slots.tool.text ? slots.tool : null);
      const text = pick ? pick.text : '';
      if (status.textContent !== text) status.textContent = text;
      status.title = pick ? (pick.title || pick.text) : '';
      status.dataset.source = pick ? (pick === slots.bg ? 'bg' : 'tool') : '';
    }

    // source: 'bg'（后台任务）| 'tool'（主流程最新工具调用）。text 为空即清掉该槽。
    // allowFinished：允许写进已经结束的气泡（后台任务跑完之前那条状态行一直在）。
    // 返回 true 表示写进了状态行，false 表示没有可写的状态行。
    function setStreamStatus(target, source, text, title, options = {}) {
      const tail = ensureStreamTail(target, options);
      if (!tail) return false;
      tail._mcStatus[source] = text ? { text: String(text), title: title ? String(title) : '' } : null;
      paintStreamStatus(tail);
      // 已结束的气泡只为后台任务借这一行；任务收完就把整行摘掉，不留空壳。
      if (!text && source === 'bg') {
        const content = contentOf(target);
        if (content && !content.classList.contains('streaming-dot')) removeStreamTail(content);
      }
      return true;
    }

    function placeAttributionInTail(tail, line) {
      const clip = tail.querySelector('.msg-stream-tail-clip');
      clip.replaceChildren(line);
      const raf = win && typeof win.requestAnimationFrame === 'function' ? win.requestAnimationFrame.bind(win) : null;
      if (raf) raf(() => updateTailMarquee(clip));
    }

    // 同一轮里模型可能换过，所以归属是「这条消息」的，不是会话的：活体气泡在 result
    // 事件落地时挂一次，历史回放由 renderAssistant 走同一条路（chat.js 把它接进
    // createHistoryView），两边落点必须一致。
    //
    // 落点规则（两端一致）：贴在那一行写着「N tools · 时长 wall-clock」的轨迹文案最右端
    // —— 那是页脚里最像「这轮多久」的一行；工具不足两个（轨迹条本身不渲染）时退回
    // 🕐/⏱ 那行；两行都没有（比如老历史缺时间戳）才自占一行。前两种情况下这一行右侧
    // 本来就是空的，所以不需要多一行，也不会挤掉原有内容。
    function attachModelAttribution(target, attribution) {
      const content = target && target.classList && target.classList.contains('msg-content')
        ? target
        : (target && target.querySelector ? target.querySelector('.msg-content') : null);
      if (!content) return null;
      content.querySelector('.msg-model-attribution')?.remove();
      content.querySelector('.msg-model-attribution-row')?.remove();
      const line = buildModelAttributionLine(attribution);
      if (!line) return null;
      // 还在生成：放进底部状态行最右端（与轮末贴时间行最右端同一摆法）。
      const tail = ensureStreamTail(content);
      if (tail) { placeAttributionInTail(tail, line); return line; }
      const host = content.querySelector('.tool-trajectory-label') || content.querySelector('.msg-timing');
      if (host) { host.appendChild(line); return line; }
      // 没有可搭的车（老历史缺时间戳，那一行根本不建）：自占一行，但仍贴右 ——
      // `.msg-content` 是普通块，`margin-left:auto` 在那儿不成立（那需要一个 flex
      // 父级），所以要自己带一层推右的容器。App 侧同一条兜底用 Align.centerRight。
      const row = doc.createElement('div');
      row.className = 'msg-model-attribution-row';
      row.appendChild(line);
      content.appendChild(row);
      return line;
    }

    // Shared status registry (public/status-presentation.js). Resolved lazily so
    // this module still loads in Node tests and in a page that has not reached the
    // script tag yet.
    function statusRegistry() {
      return global.MultiCCStatusPresentation
        || (typeof require === 'function' ? require('./status-presentation.js') : null);
    }

    // Shared outcome-copy table (public/shared/notification-copy.js). Resolved
    // lazily, exactly like the status registry above.
    function outcomeCopy() {
      return global.MultiCCNotificationCopy
        || (typeof require === 'function' ? require('./shared/notification-copy.js') : null);
    }

    // Which label/voice/ding a classify outcome gets. The TABLE is shared with
    // every other notification surface (client.js / pwa.js / chat-event-
    // controller.js / chat-notifications.js) so the bar cannot say 「等待用户」
    // about the outcome a lock-screen notification calls 「等待操作」; this
    // function only localizes it and folds in the canonical status. A caller may
    // pass a classify LETTER (D/W/B/E/P/C) or the coarse push TYPE
    // (succeeded/waiting/error) — both resolve to the same row.
    function classifyDisplay(classifyState) {
      const copy = outcomeCopy().notificationCopy(classifyState);
      const status = statusRegistry().classifyStatus(copy.letter);
      return {
        label: translate(copy.labelKey),
        voice: copy.voiceKey ? translate(copy.voiceKey) : null,
        ding: copy.ding,
        status,
        // barTint is kept for callers that still read it; it now equals the
        // canonical status rather than a second, hand-maintained vocabulary.
        barTint: status,
      };
    }

    // The verdict currently on the bar, and whether Aux is still revising it.
    // Aux can go down — or come back — while a page sits open, and the judgement
    // it stops producing is exactly the thing the user is staring at, so the bar
    // must be repaintable from a freshness-only event (`aux_verdict_staleness`).
    // See src/classify/aux-verdict-health.js.
    let verdictStaleness = { auxUnhealthy: false, auxUnhealthySince: null };
    let lastVerdict = null;

    function readStaleness(source) {
      return {
        auxUnhealthy: !!source.auxUnhealthy,
        auxUnhealthySince: source.auxUnhealthySince || null,
      };
    }

    function isUserManualCancel(source) {
      if (!source?.cancelledAt) return false;
      const reason = String(source.cancelReason || '').trim();
      return !reason || reason === 'user_cancelled';
    }

    // Repaint in place when only the freshness changed: the goal/phase/state the
    // bar was last given are still the ones to show.
    function applyAuxVerdictStaleness(source) {
      verdictStaleness = readStaleness(source || {});
      if (!lastVerdict) return;
      renderAuxClassify(lastVerdict.goal, lastVerdict.phase, lastVerdict.classifyState, lastVerdict.code, {
        goalState: lastVerdict.goalState,
        cancelledAt: lastVerdict.cancelledAt,
        cancelReason: lastVerdict.cancelReason,
        // The repaint freshness must restate the staleness just applied —
        // renderAuxClassify re-reads freshness wholesale, so omitting it here
        // would immediately wipe the marker this event exists to paint.
        ...verdictStaleness,
      });
    }

    function renderAuxClassify(goal, phase, classifyState, code, freshness) {
      lastVerdict = { goal, phase, classifyState, code, goalState: freshness?.goalState || null,
        cancelledAt: freshness?.cancelledAt || null,
        cancelReason: freshness?.cancelReason || null };
      if (freshness && typeof freshness === 'object') verdictStaleness = readStaleness(freshness);
      const bar = doc.getElementById('aux-classify-bar');
      if (!bar) return;
      const normalizedGoal = String(goal || '').trim();
      if (!normalizedGoal) {
        bar.classList.remove('show', 'can-mark-done', 'can-mark-goal', 'can-cancel-task', 'aux-stale');
        if (_cancelTaskBtn) _cancelTaskBtn.disabled = false;
        return;
      }
      const goalEl = doc.getElementById('ac-goal');
      const phaseEl = doc.getElementById('ac-phase');
      const stateEl = doc.getElementById('ac-state');
      // Outward task handle: prefix the registry-minted short code so the bar
      // matches the manage cards / Commander roster (`#7K2M · title`).
      const shortCode = String(code || '').trim();
      const displayGoal = shortCode ? `#${shortCode} · ${normalizedGoal}` : normalizedGoal;
      if (goalEl) { goalEl.textContent = displayGoal; goalEl.title = displayGoal; }
      const phaseLabels = {
        planning: translate('phasePlanning'), implementing: translate('phaseImplementing'),
        verifying: translate('phaseVerifying'), wrapping: translate('phaseWrapping'), done: translate('phaseDone'),
      };
      const phaseLabel = phaseLabels[String(phase || '').toLowerCase()] || '';
      if (phaseEl) { phaseEl.textContent = phaseLabel; phaseEl.style.display = phaseLabel ? '' : 'none'; }
      const display = classifyDisplay(classifyState || 'P');
      // 仅用户主动停止的轮次把 E 徽标改成「已取消」；服务重启/上游异常中断
      // （cancelReason 为 server_restart / provider_cancelled 等）保持 error。
      if (String(classifyState || '') === 'E' && isUserManualCancel(freshness)) {
        display.status = 'cancelled';
        display.barTint = 'cancelled';
        display.label = translate('statusCancelled');
      }
      // ✅ 的子状态词（达成目标 / 需要交互）与 Air 任务行同源（status-presentation
      // 的 succeededSubLabel），聊天窗口不再只能说「执行成功」；非 D 或没有子状态时
      // 该函数返回 ''，退回 display.label 原词。
      const subLabel = statusRegistry().succeededSubLabel?.(display.status, freshness?.goalState, translate) || '';
      const statusLabel = subLabel || display.label;
      bar.classList.remove('lc-running', 'lc-completed', 'lc-waiting', 'lc-interrupted',
        'st-running', 'st-completed', 'st-succeeded', 'st-waiting', 'st-error', 'st-done', 'st-idle',
        'st-blocked', 'st-cancelled', 'st-unknown');
      if (stateEl) {
        // Idempotent badge: an E turn drops the spinner and gains ✖ + an
        // accessible name here exactly as it does on the cards.
        statusRegistry().applyStatusBadge(stateEl, 'session', display.status, {
          translate: global.t, label: statusLabel, document: doc,
          // 颜色与文案同源：达成目标绿、需要交互黄、未判定灰，和任务卡一致。
          toneOverride: statusRegistry().succeededGoalTone?.(display.status, freshness?.goalState) || '',
          stale: verdictStaleness.auxUnhealthy,
        });
        stateEl.style.display = '';
      }
      bar.classList.add(`st-${display.status}`);
      // Keep the last verdict visible, but mark it as potentially stale after
      // the latest Aux failure. This is presentation only, never admission.
      bar.classList.toggle('aux-stale', verdictStaleness.auxUnhealthy);
      const staleEl = doc.getElementById('ac-stale');
      if (staleEl) {
        const since = verdictStaleness.auxUnhealthySince;
        staleEl.textContent = verdictStaleness.auxUnhealthy ? translate('auxVerdictPaused') : '';
        staleEl.title = verdictStaleness.auxUnhealthy
          ? [translate('auxVerdictPausedHint'), since ? `(${new Date(since).toLocaleString()})` : '']
            .filter(Boolean).join(' ')
          : '';
      }
      bar.classList.toggle('can-mark-done', (classifyState || 'P') === 'W');
      // 「需要交互」那一格才给手动「达成目标」：同源判定，与黄色 ✅ 同时出现。
      const canMarkGoal = statusRegistry().succeededGoalTone?.(display.status, freshness?.goalState) === 'interact';
      bar.classList.toggle('can-mark-goal', canMarkGoal);
      goalPop.sync(canMarkGoal);
      syncClassifyCancelAffordance();
      bar.classList.add('show');
    }

    function syncClassifyCancelAffordance() {
      const bar = doc.getElementById('aux-classify-bar');
      if (!bar) return;
      const goal = String(lastVerdict?.goal || '').trim();
      const isP = (lastVerdict?.classifyState || 'P') === 'P';
      const streaming = isStreamingFn ? Boolean(isStreamingFn()) : false;
      const canCancel = Boolean(goal) && isP && streaming;
      bar.classList.toggle('can-cancel-task', canCancel);
      if (!canCancel && _cancelTaskBtn) _cancelTaskBtn.disabled = false;
    }

    // Persistent transport-level liveness pill in the chat header. `verdict` is
    // the JSON from GET /api/sessions/:id/liveness. A falsy verdict hides it.
    function renderLiveness(verdict) {
      const pill = doc.getElementById('liveness-pill');
      if (!pill) return;
      // The liveness indicator is an interruption affordance, not a second
      // always-on status bar. Only surface it when the server has confirmed a
      // stalled turn; any fresh activity (working/idle) removes the prompt.
      if (!verdict || verdict.state !== 'stalled') {
        pill.style.display = 'none';
        pill.onclick = null;
        return;
      }
      const disp = livenessDisplay(verdict.state, verdict);
      const dotEl = doc.getElementById('liveness-pill-dot');
      const labelEl = doc.getElementById('liveness-pill-label');
      let label = translate(disp.labelKey);
      // Show the silent duration on a stalled/quiet turn so "stuck for 3m" reads
      // at a glance instead of a bare state word.
      const silentMs = Number(verdict.silentMs);
      if ((verdict.state === 'stalled' || verdict.state === 'working') && Number.isFinite(silentMs) && silentMs >= 5000) {
        label += ` · ${fmtDuration(silentMs)}`;
      }
      if (labelEl) labelEl.textContent = label;
      if (dotEl) {
        dotEl.classList.remove('lv-working', 'lv-idle', 'lv-stalled', 'lv-unknown');
        dotEl.classList.add(`lv-${disp.dot}`);
      }
      pill.title = verdict.reason ? `liveness: ${verdict.state} (${verdict.reason})` : `liveness: ${verdict.state}`;
      pill.onclick = () => options.onStalled?.(verdict);
      pill.onkeydown = event => {
        if (event.key === 'Enter' || event.key === ' ') {
          event.preventDefault();
          options.onStalled?.(verdict);
        }
      };
      pill.style.display = '';
    }

    function danmakuElements() {
      return {
        panel: doc.getElementById('danmaku-panel'), head: doc.getElementById('danmaku-head'),
        body: doc.getElementById('danmaku-body'), title: doc.getElementById('danmaku-title'),
        count: doc.getElementById('danmaku-count'), dot: doc.getElementById('danmaku-dot'),
        button: doc.getElementById('danmaku-collapse-btn'),
      };
    }

    // ── Danmaku floating dock ─────────────────────────────────────────────
    // Mirrors the App's FloatingDock: the fab is the persistent compact entry
    // (badge = running count), the panel only exists expanded, anchored to the
    // fab. Pages without the fab DOM (older hosts / reduced fixtures) keep the
    // legacy standalone-panel behaviour everywhere below.
    function danmakuDockElements() {
      return {
        fab: doc.getElementById('danmaku-fab'),
        badge: doc.getElementById('danmaku-fab-badge'),
        scrim: doc.getElementById('danmaku-scrim'),
      };
    }

    function dockBand() {
      const width = win.innerWidth || 0;
      const height = win.innerHeight || 0;
      if (!width || !height) return null;
      const top = DANMAKU_DOCK_TOP;
      const bottom = Math.max(top, height - DANMAKU_DOCK_BOTTOM - DANMAKU_DOCK_SIZE);
      return { width, height, top, bottom };
    }

    function runningDanmakuCount() {
      let running = 0;
      for (const row of danmaku.rows.values()) if (row.state === 'start') running += 1;
      return running;
    }

    function clampNumber(value, min, max) {
      return Math.min(max, Math.max(min, value));
    }

    // Snap position from side + fraction. Re-clamped on every call so a
    // resize / rotation always keeps the fab inside the usable band.
    function positionDanmakuFab() {
      const { fab } = danmakuDockElements();
      const band = dockBand();
      if (!fab || !band) return;
      const top = clampNumber(
        band.top + clampNumber(danmakuDock.dy, 0, 1) * (band.bottom - band.top),
        band.top, band.bottom,
      );
      fab.style.left = `${danmakuDock.sideRight
        ? band.width - DANMAKU_DOCK_MARGIN - DANMAKU_DOCK_SIZE
        : DANMAKU_DOCK_MARGIN}px`;
      fab.style.top = `${Math.round(top)}px`;
    }

    // Anchor the expanded panel to the fab: left-snapped opens rightwards,
    // right-snapped opens leftwards; when the fab sits low the panel flips
    // above it. The width budget keeps the panel on screen on narrow viewports.
    function positionDanmakuPanel() {
      const elements = danmakuElements();
      const { fab } = danmakuDockElements();
      const band = dockBand();
      if (!elements.panel || !fab || !band) return;
      const fabLeft = Number.parseFloat(fab.style.left) || DANMAKU_DOCK_MARGIN;
      const fabTop = Number.parseFloat(fab.style.top) || band.top;
      const gap = 8;
      const budget = Math.min(300, Math.max(220, band.width - 36));
      let left = danmakuDock.sideRight
        ? fabLeft - gap - budget
        : fabLeft + DANMAKU_DOCK_SIZE + gap;
      left = clampNumber(left, 8, Math.max(8, band.width - budget - 8));
      elements.panel.style.left = `${Math.round(left)}px`;
      elements.panel.style.right = 'auto';
      elements.panel.style.maxWidth = `${budget}px`;
      const panelHeight = 260; // head + max body height, conservative
      const flipAbove = fabTop + panelHeight > band.height - DANMAKU_DOCK_MARGIN;
      if (flipAbove) {
        elements.panel.style.top = 'auto';
        elements.panel.style.bottom = `${Math.round(band.height - fabTop + gap)}px`;
      } else {
        elements.panel.style.bottom = 'auto';
        elements.panel.style.top = `${Math.round(fabTop)}px`;
      }
    }

    function persistDanmakuDock() {
      const store = dockStore();
      if (!store) return;
      try {
        store.setItem('danmakuDockSide', danmakuDock.sideRight ? 'right' : 'left');
        store.setItem('danmakuDockDy', String(danmakuDock.dy));
      } catch (_) {}
    }

    // Drag release: pick the nearest horizontal edge from the live centre,
    // renormalise the vertical fraction against the band, persist once.
    function settleDanmakuDock() {
      const drag = danmakuDock.drag;
      danmakuDock.drag = null;
      const band = dockBand();
      const { fab } = danmakuDockElements();
      if (fab) fab.classList.remove('dm-dragging');
      if (!drag || !band) { positionDanmakuFab(); return; }
      const centreX = drag.left + DANMAKU_DOCK_SIZE / 2;
      danmakuDock.sideRight = centreX > band.width / 2;
      const top = clampNumber(drag.top, band.top, band.bottom);
      const span = band.bottom - band.top;
      danmakuDock.dy = span > 0 ? clampNumber((top - band.top) / span, 0, 1) : 1;
      persistDanmakuDock();
      positionDanmakuFab();
      if (danmakuDock.expanded) positionDanmakuPanel();
    }

    function expandDanmakuDock() {
      const elements = danmakuElements();
      const { fab, scrim } = danmakuDockElements();
      if (!fab || danmakuDock.expanded || !danmaku.rows.size) return;
      danmakuDock.expanded = true;
      fab.setAttribute('aria-expanded', 'true');
      if (scrim) scrim.style.display = 'block';
      if (elements.panel) {
        elements.panel.style.display = 'flex';
        elements.panel.style.opacity = '1';
        elements.panel.classList.remove('dm-collapsed');
        danmaku.collapsed = false;
        if (elements.button) elements.button.textContent = '▾';
      }
      refreshDanmakuMeta();
      positionDanmakuPanel();
    }

    function collapseDanmakuDock() {
      const elements = danmakuElements();
      const { fab, scrim } = danmakuDockElements();
      if (!fab || !danmakuDock.expanded) return;
      danmakuDock.expanded = false;
      fab.setAttribute('aria-expanded', 'false');
      if (scrim) scrim.style.display = 'none';
      if (elements.panel) elements.panel.style.display = 'none';
    }

    function toggleDanmakuDock() {
      if (danmakuDock.expanded) collapseDanmakuDock();
      else expandDanmakuDock();
    }

    function initDanmakuDock() {
      if (danmakuDock.initialized) return;
      const { fab } = danmakuDockElements();
      if (!fab) return;
      danmakuDock.initialized = true;
      const store = dockStore();
      if (store) {
        try {
          const side = store.getItem('danmakuDockSide');
          const dy = Number.parseFloat(store.getItem('danmakuDockDy'));
          danmakuDock.sideRight = side === 'right';
          if (Number.isFinite(dy)) danmakuDock.dy = clampNumber(dy, 0, 1);
        } catch (_) {}
      }
      positionDanmakuFab();
      refreshDanmakuMeta();

      fab.addEventListener('pointerdown', event => {
        if (event.button !== undefined && event.button !== 0) return;
        const band = dockBand();
        if (!band) return;
        const left = Number.parseFloat(fab.style.left) || DANMAKU_DOCK_MARGIN;
        const top = Number.parseFloat(fab.style.top) || band.top;
        danmakuDock.drag = {
          pointerId: event.pointerId,
          startX: event.clientX,
          startY: event.clientY,
          left,
          top,
          moved: false,
        };
        try { if (typeof fab.setPointerCapture === 'function') fab.setPointerCapture(event.pointerId); } catch (_) {}
      });
      fab.addEventListener('pointermove', event => {
        const drag = danmakuDock.drag;
        if (!drag || event.pointerId !== undefined && event.pointerId !== drag.pointerId) return;
        const band = dockBand();
        if (!band) return;
        const dx = (event.clientX || 0) - (drag.startX || 0);
        const dy = (event.clientY || 0) - (drag.startY || 0);
        if (!drag.moved) {
          if (Math.hypot(dx, dy) < DANMAKU_DOCK_DRAG_SLOP) return;
          drag.moved = true;
          fab.classList.add('dm-dragging');
        }
        // Incremental move with the pointer base rolled forward each event,
        // clamped to the viewport so the fab tracks the finger without jumps.
        drag.left = clampNumber(drag.left + dx, DANMAKU_DOCK_MARGIN, band.width - DANMAKU_DOCK_MARGIN - DANMAKU_DOCK_SIZE);
        drag.top = clampNumber(drag.top + dy, band.top, band.bottom);
        drag.startX = event.clientX || drag.startX;
        drag.startY = event.clientY || drag.startY;
        fab.style.left = `${Math.round(drag.left)}px`;
        fab.style.top = `${Math.round(drag.top)}px`;
      });
      const finishDrag = event => {
        const drag = danmakuDock.drag;
        if (!drag || event.pointerId !== undefined && event.pointerId !== drag.pointerId) return;
        try { if (typeof fab.releasePointerCapture === 'function' && event.pointerId !== undefined) fab.releasePointerCapture(event.pointerId); } catch (_) {}
        if (drag.moved) {
          // A finished drag must not toggle the panel — the click that the
          // browser fires after pointerup on the same element is suppressed.
          settleDanmakuDock();
          danmakuDock.suppressClick = true;
          setTimer(() => { danmakuDock.suppressClick = false; }, 0);
        } else {
          danmakuDock.drag = null;
        }
      };
      fab.addEventListener('pointerup', finishDrag);
      fab.addEventListener('pointercancel', () => {
        if (danmakuDock.drag) settleDanmakuDock();
      });
      // Keyboard parity: Enter/Space come through as click on a <button>.
      fab.addEventListener('click', () => {
        if (danmakuDock.suppressClick) return;
        toggleDanmakuDock();
      });
      const onEscape = event => {
        if (event && event.key !== 'Escape') return;
        if (danmakuDock.drag) settleDanmakuDock();
        else if (danmakuDock.expanded) collapseDanmakuDock();
      };
      fab.addEventListener('keydown', onEscape);
      const elements = danmakuElements();
      if (elements.panel) elements.panel.addEventListener('keydown', onEscape);
      const { scrim } = danmakuDockElements();
      if (scrim) scrim.addEventListener('click', () => collapseDanmakuDock());
      // Interrupted drags (alt-tab etc.) settle instead of hanging mid-air;
      // resizes re-clamp the fab and re-anchor an open panel.
      win.addEventListener('blur', () => { if (danmakuDock.drag) settleDanmakuDock(); });
      win.addEventListener('resize', () => {
        positionDanmakuFab();
        if (danmakuDock.expanded) positionDanmakuPanel();
      });
    }

    function hasRunningDanmaku() {
      for (const row of danmaku.rows.values()) if (row.state === 'start') return true;
      return false;
    }

    function refreshDanmakuMeta() {
      const elements = danmakuElements();
      if (!elements.panel) return;
      elements.dot.className = hasRunningDanmaku() ? 'dm-dot-running' : 'dm-dot-idle';
      elements.count.textContent = (danmaku.collapsed || !danmaku.rows.size) ? '' : String(danmaku.rows.size);
      elements.title.textContent = danmaku.collapsed ? `${danmaku.rows.size} 后台任务` : '后台任务';
      // Dock parity: the fab badge counts running rows only, and the label
      // carries the count so state never rides on colour alone.
      const { fab, badge } = danmakuDockElements();
      const running = runningDanmakuCount();
      if (fab) {
        fab.classList.toggle('dm-running', running > 0);
        const label = `后台任务 · ${running} 个进行中`;
        fab.setAttribute('aria-label', label);
        fab.setAttribute('title', label);
      }
      if (badge) {
        if (running > 0) {
          badge.textContent = running > 99 ? '99+' : String(running);
          badge.style.display = 'block';
        } else {
          badge.textContent = '';
          badge.style.display = 'none';
        }
      }
    }

    function showDanmaku() {
      const elements = danmakuElements();
      const { fab } = danmakuDockElements();
      if (!elements.panel && !fab) return;
      clearTimer(danmaku.fadeTimer);
      // With the dock present the fab is the persistent surface; the panel is
      // only shown expanded. Without one, the legacy standalone panel shows.
      if (fab) {
        fab.style.display = 'flex';
        positionDanmakuFab();
      } else {
        elements.panel.style.display = 'flex';
        elements.panel.style.opacity = '1';
      }
    }

    function scheduleDanmakuHide() {
      clearTimer(danmaku.hideTimer);
      danmaku.hideTimer = null;
      if (danmaku.collapsed || hasRunningDanmaku()) return;
      danmaku.hideTimer = setTimer(() => {
        const elements = danmakuElements();
        const { fab, scrim } = danmakuDockElements();
        if (!elements.panel && !fab) return;
        // All rows terminal → the whole dock folds away (fab included), the
        // same convergence the legacy panel had with its own card.
        danmakuDock.expanded = false;
        if (fab) {
          fab.setAttribute('aria-expanded', 'false');
          fab.style.display = 'none';
          fab.style.opacity = '1';
        } else {
          elements.panel.style.opacity = '0';
        }
        if (scrim) scrim.style.display = 'none';
        danmaku.fadeTimer = setTimer(() => {
          if (elements.panel) elements.panel.style.display = 'none';
          for (const row of danmaku.rows.values()) clearTimer(row.staleTimer);
          danmaku.rows.clear();
          if (elements.body) elements.body.textContent = '';
          refreshDanmakuMeta();
        }, 320);
      }, DANMAKU_AUTOHIDE_MS);
    }

    function setDanmakuRowState(row, state) {
      clearTimer(row.staleTimer);
      row.staleTimer = null;
      row.state = state;
      row.element.className = `dm-row dm-${state}`;
      row.icon.className = 'dm-ic';
      row.icon.textContent = '';
      if (state === 'start') {
        const spinner = doc.createElement('span');
        spinner.className = 'dm-spin';
        row.icon.appendChild(spinner);
        row.staleTimer = setTimer(() => {
          if (row.state !== 'start') return;
          setDanmakuRowState(row, 'stale');
          refreshDanmakuMeta();
          scheduleDanmakuHide();
        }, DANMAKU_STALE_MS);
      } else if (state === 'stale') row.icon.textContent = '·';
      else row.icon.textContent = state === 'fail' ? '✗' : '✓';
    }

    function toggleDanmakuCollapse() {
      const elements = danmakuElements();
      if (!elements.panel) return;
      // Dock mode: the ▾ affordance folds the panel back into the fab.
      if (danmakuDockElements().fab) { collapseDanmakuDock(); return; }
      danmaku.collapsed = !danmaku.collapsed;
      elements.panel.classList.toggle('dm-collapsed', danmaku.collapsed);
      elements.button.textContent = danmaku.collapsed ? '▸' : '▾';
      refreshDanmakuMeta();
      if (danmaku.collapsed) { clearTimer(danmaku.hideTimer); showDanmaku(); }
      else scheduleDanmakuHide();
    }

    function initDanmaku() {
      initDanmakuDock();
      if (danmaku.initialized) return;
      const elements = danmakuElements();
      if (!elements.panel) return;
      danmaku.initialized = true;
      elements.button.addEventListener('click', event => { event.stopPropagation(); toggleDanmakuCollapse(); });
      elements.head.addEventListener('click', () => { if (danmaku.collapsed) toggleDanmakuCollapse(); });
    }

    function updateDanmakuDetails(row, metadata) {
      const fields = ['parent_task_id', 'parent_description', 'run_id', 'subagent_type', 'task_type'];
      for (const field of fields) {
        if (typeof metadata?.[field] === 'string' && metadata[field].trim()) {
          row.metadata[field] = metadata[field].trim().slice(0, 240);
        }
      }
      const data = row.metadata;
      const types = {
        Explore: tt('backgroundTypeExplore', '代码探索'), Plan: tt('backgroundTypePlan', '方案规划'),
        'general-purpose': tt('backgroundTypeGeneral', '通用助手'),
        'main-session': tt('backgroundTypeMain', '主会话'),
        'code-reviewer': tt('backgroundTypeReview', '代码审查'), Bash: tt('backgroundTypeBash', '命令执行'),
        local_agent: tt('backgroundTypeAgent', '子助手'), local_bash: tt('backgroundTypeCommand', '后台命令'),
        local_workflow: tt('backgroundTypeWorkflow', '工作流'), local_monitor: tt('backgroundTypeMonitor', '后台监控'),
        mcp_task: tt('backgroundTypeTool', '工具任务'),
      };
      const short = value => value.length > 16 ? `${value.slice(0, 8)}…${value.slice(-6)}` : value;
      const parts = [];
      const type = data.subagent_type || data.task_type;
      if (type) parts.push(tt('backgroundTaskType', '类型：{value}', { value: Object.hasOwn(types, type) ? types[type] : type }));
      if (data.parent_task_id) parts.push(tt('backgroundTaskParent', '父任务：{value}', { value: data.parent_description || short(data.parent_task_id) }));
      if (data.run_id) parts.push(tt('backgroundTaskRun', '运行：{value}', { value: short(data.run_id) }));
      row.details.textContent = parts.join(' · ');
      row.details.style.display = parts.length ? 'block' : 'none';
      row.details.title = [data.subagent_type || data.task_type,
        data.parent_task_id && tt('backgroundTaskParent', '父任务：{value}', { value: data.parent_task_id }),
        data.run_id && tt('backgroundTaskRun', '运行：{value}', { value: data.run_id })].filter(Boolean).join('\n');
    }

    function pushDanmaku(kind, description, taskId, metadata) {
      initDanmaku();
      const elements = danmakuElements();
      if (!elements.panel) return;
      const text = String(description || '').trim() || '后台任务';
      const key = taskId ? `t:${taskId}` : `d:${text}`;
      const rowState = kind === 'progress' ? 'start' : kind;
      const existing = danmaku.rows.get(key);
      if (existing) {
        const previousRun = existing.metadata.run_id;
        if (metadata?.run_id && previousRun && metadata.run_id < previousRun) return;
        const newRun = metadata?.run_id && previousRun !== metadata.run_id;
        updateDanmakuDetails(existing, metadata);
        if (kind === 'start' && !newRun) { showDanmaku(); return; }
        setDanmakuRowState(existing, rowState);
        existing.text.textContent = text;
        refreshDanmakuMeta(); showDanmaku(); scheduleDanmakuHide();
        return;
      }
      if (danmaku.rows.size >= DANMAKU_MAX_ROWS) {
        const oldestKey = danmaku.rows.keys().next().value;
        const oldest = danmaku.rows.get(oldestKey);
        if (oldest) { clearTimer(oldest.staleTimer); oldest.element.remove(); }
        danmaku.rows.delete(oldestKey);
      }
      const rowEl = doc.createElement('div');
      const icon = doc.createElement('span');
      const textEl = doc.createElement('span');
      const content = doc.createElement('span');
      const details = doc.createElement('span');
      content.className = 'dm-content';
      details.className = 'dm-details';
      textEl.className = 'dm-txt';
      textEl.textContent = text;
      // Manual dismiss: a ✕ the user can click to stop/hide a stuck row without
      // waiting out the 180s stale timer. It also asks the host to cancel the
      // underlying task when one is known.
      const closeBtn = doc.createElement('button');
      closeBtn.className = 'dm-close';
      closeBtn.type = 'button';
      closeBtn.textContent = '✕';
      closeBtn.title = '停掉这条后台任务提示';
      closeBtn.addEventListener('click', event => { event.stopPropagation(); dismissDanmakuRow(key); });
      content.append(textEl, details);
      rowEl.append(icon, content, closeBtn);
      const row = { element: rowEl, icon, text: textEl, details, metadata: {}, key, state: rowState, staleTimer: null, confirmedBg: false };
      updateDanmakuDetails(row, metadata);
      setDanmakuRowState(row, rowState);
      elements.body.prepend(rowEl);
      danmaku.rows.set(key, row);
      showDanmaku(); refreshDanmakuMeta(); scheduleDanmakuHide();
    }

    function danmakuOnDisconnect() {
      let changed = false;
      for (const row of danmaku.rows.values()) {
        if (row.state === 'start') { setDanmakuRowState(row, 'stale'); changed = true; }
      }
      if (changed) { refreshDanmakuMeta(); scheduleDanmakuHide(); }
    }

    // User-initiated dismiss of a single danmaku row (the ✕ button). Clears its
    // timers, removes it, and — if it is a task-keyed row — asks the host to
    // cancel the underlying background task. Always local-safe: with no host
    // hook it simply stops showing the row.
    function dismissDanmakuRow(key) {
      const row = danmaku.rows.get(key);
      if (!row) return;
      clearTimer(row.staleTimer);
      row.staleTimer = null;
      try { row.element.remove(); } catch (_) {}
      danmaku.rows.delete(key);
      if (typeof onDanmakuDismiss === 'function' && key.startsWith('t:')) {
        try { onDanmakuDismiss(key.slice(2)); } catch (_) {}
      }
      refreshDanmakuMeta();
      scheduleDanmakuHide();
    }

    // Reconcile spinning rows against the authoritative active-task set from the
    // server's `background_tasks` snapshot. A task-keyed row seen in the snapshot
    // is confirmed as a real background task; once it later drops out of the set
    // (i.e. it finished) we settle it, so a lost `monitor_done` can't leave the
    // spinner running forever.
    function reconcileDanmakuTasks(activeTaskIds) {
      const active = new Set();
      for (const task of activeTaskIds || []) {
        const id = typeof task === 'object' && task ? task.task_id || task.id : task;
        if (!id) continue;
        active.add(String(id));
        // 重连快照恢复任务行，也补齐断线期间丢失的开始事件。
        if (typeof task === 'object' && task) {
          const row = danmaku.rows.get(`t:${id}`);
          if (row?.state !== 'start' || (task.run_id && task.run_id !== row.metadata.run_id)) {
            pushDanmaku('progress', task.description, String(id), task);
          } else updateDanmakuDetails(row, task);
        }
      }
      let changed = false;
      for (const [key, row] of danmaku.rows) {
        if (!key.startsWith('t:')) continue;
        const taskId = key.slice(2);
        if (active.has(taskId)) { row.confirmedBg = true; continue; }
        if (row.confirmedBg && row.state === 'start') { setDanmakuRowState(row, 'stale'); changed = true; }
      }
      if (changed) { refreshDanmakuMeta(); scheduleDanmakuHide(); }
    }

    // Called when a chat turn fully ends. Any row still spinning that was never
    // confirmed as a real background task is a turn-scoped/synchronous tool (or
    // one whose `monitor_done` was lost); settle it now instead of waiting out
    // the 180s stale timer. Confirmed background tasks legitimately outlive the
    // turn and are left untouched (they re-arm on their next progress event).
    function settleTurnScopedDanmaku() {
      let changed = false;
      for (const row of danmaku.rows.values()) {
        if (row.state === 'start' && !row.confirmedBg) { setDanmakuRowState(row, 'stale'); changed = true; }
      }
      if (changed) { refreshDanmakuMeta(); scheduleDanmakuHide(); }
    }

    function showThinking(label) {
      const hasLabel = typeof label === 'string' && label.trim().length > 0;
      const text = hasLabel ? label.trim() : 'Thinking...';
      if (thinkingEl) {
        if (hasLabel) {
          const currentLabel = thinkingEl.querySelector('.thinking-label');
          if (currentLabel) currentLabel.textContent = text;
        }
        if (messagesEl) {
          const children = messagesEl.children;
          const last = children && children.length ? children[children.length - 1] : null;
          if (thinkingEl.parentNode !== messagesEl || last !== thinkingEl) {
            thinkingEl.remove?.();
            messagesEl.appendChild(thinkingEl);
          }
        }
        debug('think', 'showThinking() — 更新阶段文案');
        maybeScroll();
        return;
      }
      thinkingEl = doc.createElement('div');
      thinkingEl.className = 'thinking-bubble';
      const dots = doc.createElement('div');
      dots.className = 'thinking-dots';
      dots.append(doc.createElement('span'), doc.createElement('span'), doc.createElement('span'));
      const thinkingLabel = doc.createElement('span');
      thinkingLabel.className = 'thinking-label';
      thinkingLabel.textContent = text;
      thinkingEl.append(dots, thinkingLabel);
      messagesEl.appendChild(thinkingEl);
      maybeScroll();
      debug('think', 'showThinking() — 气泡已显示');
    }

    function hideThinking() {
      if (!thinkingEl) return;
      thinkingEl.remove();
      thinkingEl = null;
      debug('think', 'hideThinking() — 气泡已移除');
    }

    // Upstream API error state from the centralized api-error policy. Same
    // content contract as the App's ChatRuntimeNoticePanel api-error row:
    // provider · category · HTTP status · remedy. Amber while a controlled
    // retry is scheduled, red once the turn has terminally failed.
    function renderApiError(message) {
      const bar = doc.getElementById('api-error-bar');
      if (!bar) return;
      const retryScheduled = message.state === 'retry_wait' || message.action === 'retry';
      const envelope = errorModel ? errorModel.normalize(message, {
        source: 'provider_policy',
        scope: 'turn',
        status: message.httpStatus,
        detail: message.rootCause,
      }) : null;
      const parts = [
        String(message.provider || '?'),
        String(message.category || 'unknown'),
      ];
      if (message.httpStatus != null) parts.push(`HTTP ${message.httpStatus}`);
      // The server message contains the redacted root cause plus the recovery
      // decision. Prefer it in both retrying and terminal states; using only
      // userAction on terminal failures previously hid ENOTFOUND/TLS/etc.
      const remedy = String(message.message || message.userAction || '');
      const rootCause = String(message.rootCause || '').trim();
      if (rootCause) {
        const visible = envelope && envelope.code
          ? errorModel.visibleMessage({ ...envelope, message: rootCause }) : rootCause;
        parts.push(visible);
      }
      if (remedy && remedy !== rootCause) parts.push(remedy);
      bar.replaceChildren();
      const label = doc.createElement('span');
      label.className = 'mc-error-summary';
      label.textContent = `API ${parts.join(' · ')}`;
      bar.appendChild(label);
      if (envelope) {
        const details = errorModel.createDetails(doc, envelope);
        if (details) bar.appendChild(details);
      }
      bar.title = envelope ? errorModel.diagnosticText(envelope) : String(message.message || '');
      if (onManualRetry) bar.appendChild(manualRetryButton());
      bar.style.color = retryScheduled ? 'var(--chat-warning)' : 'var(--chat-danger)';
      bar.style.display = '';
    }

    // 异常对话的手动重试：断掉当前这一轮 → 等几秒 → 把原数据重新提交。按钮只负责
    // 表态和倒计时，真正的断开/重发在 composer（它手里有最后一次发出的原始负载）。
    function lastUserText() {
      const nodes = messagesEl ? messagesEl.querySelectorAll('.msg.user:not(.system-inject)') : [];
      const node = nodes.length ? nodes[nodes.length - 1] : null;
      if (node && node.dataset && node.dataset.rawText) return String(node.dataset.rawText).trim();
      const first = node && node.firstChild;
      return first && first.nodeType === 3 ? String(first.nodeValue || '').trim() : '';
    }

    function manualRetryButton() {
      const button = doc.createElement('button');
      button.type = 'button';
      button.className = 'api-error-retry';
      button.textContent = '↻ 重试';
      button.title = '断开当前这一轮，等 3 秒后把原消息重新提交给接口';
      button.style.cssText = 'margin-left:8px;padding:2px 10px;border:1px solid currentColor;border-radius:6px;background:transparent;color:inherit;font-size:12px;cursor:pointer;';
      button.addEventListener('click', async (event) => {
        event.preventDefault();
        event.stopPropagation();
        if (button.disabled) return;
        button.disabled = true;
        const result = await Promise.resolve(onManualRetry({
          fallbackText: lastUserText(),
          onTick: seconds => { button.textContent = `${seconds}s 后重新提交…`; },
        })).catch(() => ({ ok: false, reason: 'error' }));
        if (result && result.ok) { button.textContent = '已重新提交'; return; }
        button.disabled = false;
        button.textContent = result && result.reason === 'nothing_to_retry' ? '没有可重发的消息'
          : result && result.reason === 'disconnected' ? '连接未恢复，再试一次' : '↻ 重试';
      });
      return button;
    }

    function clearApiError() {
      const bar = doc.getElementById('api-error-bar');
      if (!bar) return;
      bar.style.display = 'none';
      bar.title = '';
      if (typeof bar.replaceChildren === 'function') bar.replaceChildren();
    }

    function showDisconnectBanner(seconds, error) {
      if (isRestarting()) return;
      if (!disconnectBannerEl) {
        disconnectBannerEl = doc.createElement('div');
        disconnectBannerEl.className = 'msg system-msg disconnect-banner';
        disconnectBannerEl.addEventListener('click', (event) => {
          if (event && event.target && typeof event.target.closest === 'function'
              && event.target.closest('.mc-error-details')) return;
          retryTransport();
        });
        messagesEl.appendChild(disconnectBannerEl);
      }
      disconnectBannerEl.replaceChildren();
      const envelope = error && error.version === 'v1' ? error
        : errorModel && error ? errorModel.normalize(error, { source: 'websocket', scope: 'session' }) : null;
      const label = doc.createElement('span');
      label.className = 'mc-error-summary';
      if (envelope) {
        const view = errorModel.presentation(envelope, { retrySeconds: seconds });
        label.textContent = `⚠️ ${view.headline}：${view.message}（点此立即重试）`;
      } else {
        label.textContent = `⚠️ 连接断开，${seconds}s 后自动重连（点此立即重试）`;
      }
      disconnectBannerEl.appendChild(label);
      if (envelope) {
        const details = errorModel.createDetails(doc, envelope);
        if (details) disconnectBannerEl.appendChild(details);
      }
      maybeScroll();
    }

    function clearDisconnectBanner() {
      if (!disconnectBannerEl) return false;
      disconnectBannerEl.remove();
      disconnectBannerEl = null;
      return true;
    }

    function startTitleAnimation() {
      if (titleTimer) return;
      titleDots = 0;
      titleTimer = global.setInterval(() => {
        titleDots = (titleDots % 3) + 1;
        doc.title = `${opts.getBaseTitle?.() || 'MultiCC Chat'} ${'.'.repeat(titleDots)}`;
      }, 500);
    }

    function stopTitleAnimation() {
      if (titleTimer) { global.clearInterval(titleTimer); titleTimer = null; }
      doc.title = opts.getBaseTitle?.() || 'MultiCC Chat';
    }

    function renderDiff(container, text) {
      if (!container) return;
      container.textContent = '';
      const source = String(text || '');
      if (!source.trim()) {
        const empty = doc.createElement('div');
        empty.className = 'diff-line diff-meta';
        empty.style.cssText = 'text-align:center;padding:24px;';
        empty.textContent = '（无变更）';
        container.appendChild(empty);
        return;
      }
      const lines = source.split('\n');
      const visible = lines.slice(0, 5000);
      for (const raw of visible) {
        const line = doc.createElement('span');
        line.className = 'diff-line';
        if (/^[+\- ]*(<<<<<<<|=======|>>>>>>>)/.test(raw)) line.classList.add('diff-conflict');
        else if (/^(diff --git|diff --cc|index |\+\+\+ |--- |new file|deleted file|rename |similarity )/.test(raw)) line.classList.add('diff-head');
        else if (raw.startsWith('@@')) line.classList.add('diff-hunk');
        else if (raw.startsWith('+')) line.classList.add('diff-add');
        else if (raw.startsWith('-')) line.classList.add('diff-del');
        line.textContent = raw || '\u00a0';
        container.appendChild(line);
      }
      if (lines.length > visible.length) {
        const omitted = doc.createElement('span');
        omitted.className = 'diff-line diff-meta';
        omitted.textContent = `… 行数过多已截断（${lines.length - visible.length} 行省略）`;
        container.appendChild(omitted);
      }
    }

    function dialog(message, dialogOptions, alertOnly) {
      const settings = dialogOptions || {};
      return new Promise(resolve => {
        const overlay = doc.createElement('div');
        overlay.className = 'chat-dialog-backdrop';
        overlay.style.cssText = 'position:fixed;inset:0;background:var(--chat-overlay);z-index:99999;display:flex;align-items:center;justify-content:center;padding:16px;';
        const box = doc.createElement('div');
        // Long messages must not push the buttons past the viewport edge on phones.
        box.style.cssText = 'background:var(--chat-surface);border:1px solid var(--chat-line);border-radius:12px;padding:20px;width:420px;max-width:94vw;color:var(--chat-text);box-shadow:var(--chat-shadow);'
          + 'max-height:calc(100vh - 32px);max-height:calc(100dvh - 32px);overflow-y:auto;-webkit-overflow-scrolling:touch;';
        if (settings.title) {
          const heading = doc.createElement('div');
          heading.style.cssText = 'font-size:15px;font-weight:700;margin-bottom:10px;color:var(--chat-heading);';
          heading.textContent = String(settings.title);
          box.appendChild(heading);
        }
        const text = doc.createElement('div');
        text.style.cssText = 'font-size:14px;line-height:1.6;white-space:pre-wrap;margin-bottom:12px;';
        text.textContent = String(message || '');
        const actions = doc.createElement('div');
        actions.style.cssText = 'display:flex;gap:8px;justify-content:flex-end;';
        const cancel = alertOnly ? null : doc.createElement('button');
        if (cancel) { cancel.className = 'btn'; cancel.textContent = settings.cancelText || translate('cancel'); actions.appendChild(cancel); }
        const ok = doc.createElement('button');
        ok.className = settings.danger ? 'btn btn-red' : 'btn btn-green';
        ok.textContent = settings.okText || (alertOnly ? translate('acknowledge') : translate('confirm'));
        actions.appendChild(ok);
        box.append(text, actions); overlay.appendChild(box); doc.body.appendChild(overlay);
        const finish = result => {
          doc.removeEventListener('keydown', onKey, true);
          overlay.remove();
          resolve(result);
        };
        function onKey(event) {
          if (event.key === 'Escape') { event.preventDefault(); finish(alertOnly ? undefined : false); }
          else if (alertOnly && event.key === 'Enter') { event.preventDefault(); finish(); }
          else if (!alertOnly && settings.enterConfirms && event.key === 'Enter') { event.preventDefault(); finish(true); }
        }
        if (cancel) cancel.addEventListener('click', () => finish(false));
        ok.addEventListener('click', () => finish(alertOnly ? undefined : true));
        overlay.addEventListener('click', event => {
          if (event.target === overlay) finish(alertOnly ? undefined : false);
        });
        doc.addEventListener('keydown', onKey, true);
        setTimer(() => ok.focus(), 0);
      });
    }

    function prompt(title, defaultValue, promptOptions) {
      const settings = promptOptions || {};
      return new Promise(resolve => {
        const backdrop = doc.createElement('div');
        backdrop.style.cssText = 'position:fixed;inset:0;z-index:12000;background:var(--chat-overlay);display:flex;align-items:center;justify-content:center;padding:18px;';
        const card = doc.createElement('div');
        card.style.cssText = 'width:min(92vw,440px);background:var(--chat-canvas);border:1px solid var(--chat-line);border-radius:10px;box-shadow:var(--chat-shadow);color:var(--chat-text);overflow:hidden auto;'
          + 'max-height:calc(100vh - 36px);max-height:calc(100dvh - 36px);-webkit-overflow-scrolling:touch;';
        const heading = doc.createElement('div');
        heading.textContent = String(title || '');
        heading.style.cssText = 'padding:14px 16px;border-bottom:1px solid var(--chat-line);font-size:15px;font-weight:700;color:var(--chat-heading);';
        const body = doc.createElement('div');
        body.style.cssText = 'padding:16px;';
        const input = doc.createElement('input');
        input.type = 'text';
        input.value = defaultValue || '';
        input.maxLength = settings.maxLength || 80;
        input.placeholder = settings.placeholder || '';
        input.style.cssText = 'width:100%;box-sizing:border-box;background:var(--chat-canvas);border:1px solid var(--chat-line);border-radius:7px;padding:9px 11px;font-size:14px;color:var(--chat-text);outline:none;';
        body.appendChild(input);
        const actions = doc.createElement('div');
        actions.style.cssText = 'display:flex;justify-content:flex-end;gap:8px;padding:12px 16px;border-top:1px solid var(--chat-line);';
        const cancel = doc.createElement('button');
        cancel.textContent = settings.cancelText || translate('cancel');
        cancel.style.cssText = 'border:1px solid var(--chat-line);background:var(--chat-surface);color:var(--chat-text);border-radius:7px;padding:7px 13px;font-weight:700;cursor:pointer;';
        const ok = doc.createElement('button');
        ok.textContent = settings.okText || translate('save');
        ok.style.cssText = 'border:1px solid var(--chat-blue);background:#1f6feb;color:#fff;border-radius:7px;padding:7px 13px;font-weight:700;cursor:pointer;';
        actions.append(cancel, ok);
        card.append(heading, body, actions);
        backdrop.appendChild(card);
        doc.body.appendChild(backdrop);
        const finish = value => { doc.removeEventListener('keydown', onKey); backdrop.remove(); resolve(value); };
        function onKey(event) {
          if (event.key === 'Escape') { event.preventDefault(); finish(null); }
          else if (event.key === 'Enter') { event.preventDefault(); finish(input.value.trim()); }
        }
        cancel.addEventListener('click', () => finish(null));
        ok.addEventListener('click', () => finish(input.value.trim()));
        backdrop.addEventListener('click', event => { if (event.target === backdrop) finish(null); });
        doc.addEventListener('keydown', onKey);
        setTimer(() => { input.focus(); input.select(); }, 0);
      });
    }

    function showCliSwitchPicker(currentCli, states, availability, cliMeta, hooks) {
      const hk = hooks || {};
      const hasHooks = !!(hk.fetchSpecs && hk.installCli && hk.pollInstall);
      // cliMeta is keyed by canonical lane id, but a persisted session can still
      // carry a retired alias (codex-exp) as its current lane or in cliStates.
      const laneCatalog = providerCatalog();
      const canonicalCli = id => (laneCatalog && laneCatalog.cliCanonical ? laneCatalog.cliCanonical(id) : id);
      const current = canonicalCli(currentCli);
      const stateOf = cli => {
        if (!states) return undefined;
        if (states[cli]) return states[cli];
        const alias = Object.keys(states).find(key => canonicalCli(key) === cli);
        return alias ? states[alias] : undefined;
      };
      return new Promise(resolve => {
        // 本地可用性快照: 安装完成后就地更新, 既刷新 option 文案也放行确认切换
        const availLocal = Object.assign({}, availability || {});
        const optionMap = {};
        let specs = null;            // {<cli>:{auto,command?,display?,manual?}}
        let specsLoading = false;
        let installJob = null;       // {cli, jobId, status, logTail, error, command}
        let pollTimer = null;
        let closed = false;          // 弹窗关闭后阻止 in-flight 安装/轮询回调再排定时器

        const overlay = doc.createElement('div');
        overlay.style.cssText = 'position:fixed;inset:0;background:var(--chat-overlay);z-index:10000;display:flex;align-items:center;justify-content:center;padding:16px;';
        const box = doc.createElement('div');
        // Tall on phones (select + reset row + warning + install log), so the box
        // scrolls and the action row sticks to its bottom edge — otherwise 「切换」
        // ends up below the viewport with no way to reach it.
        box.style.cssText = 'background:var(--chat-surface);border:1px solid var(--chat-line);border-radius:12px;padding:20px;width:460px;max-width:94vw;color:var(--chat-text);box-shadow:var(--chat-shadow);'
          + 'max-height:calc(100vh - 32px);max-height:calc(100dvh - 32px);overflow-y:auto;-webkit-overflow-scrolling:touch;';
        const title = doc.createElement('div');
        title.style.cssText = 'font-size:17px;font-weight:700;margin-bottom:8px;';
        title.textContent = '切换 CLI';
        const description = doc.createElement('div');
        description.style.cssText = 'font-size:12px;color:var(--chat-muted);line-height:1.65;margin-bottom:14px;';
        description.textContent = '切换后，目标 CLI 会接着当前任务继续工作。每个 CLI 的原对话都会单独保留。';
        const select = doc.createElement('select');
        select.style.cssText = 'width:100%;background:var(--chat-canvas);border:1px solid var(--chat-line);border-radius:7px;color:var(--chat-text);font-size:14px;padding:9px 10px;outline:none;margin-bottom:10px;';
        // 兜底车道的标记由 cliMeta 带进来（catalog 从服务端 DISPLAY 的 deprecated 列
        // 生成）: 名字后面直接说出来, 选到它时下面还会再解释一句。
        const DEPRECATED_NOTE = tt('cliLaneDeprecatedNote', '兜底线路，计划淘汰');
        const cliLabelText = (value, meta) => meta?.label || value;
        // 选中兜底车道时在详情里再说一句, 并指出该用哪条 —— 列表里的角标只是
        // 提示, 这里才是「你正要切到一条过渡线路」的说明。
        const deprecationNoteNode = meta => {
          if (!meta?.deprecated) return null;
          const note = doc.createElement('div');
          note.id = 'cli-deprecation-note';
          note.style.cssText = 'color:var(--chat-warning);margin-top:4px;';
          const replacement = meta.replacedBy ? (cliMeta?.[meta.replacedBy]?.label || meta.replacedBy) : '';
          note.textContent = `${meta.label} · ${DEPRECATED_NOTE}${replacement ? ` → ${replacement}` : ''}`;
          return note;
        };
        for (const [value, meta] of Object.entries(cliMeta || {})) {
          // 只提供当前 chat 线路；旧会话在下方仍按产品名显示当前 CLI。
          const kinds = (meta && meta.kinds) || ['chat', 'terminal'];
          if (kinds.indexOf('chat') === -1) continue;
          const sessionState = stateOf(value);
          const installed = availLocal[value]?.available !== false;
          const option = doc.createElement('option');
          option.value = value;
          // hooks 缺省时退化为旧行为: 未安装 option 禁用; 有 hooks 时可选, 文案仍带 "· 未安装"
          option.disabled = !installed && value !== current && !hasHooks;
          option.textContent = `${cliLabelText(value, meta)}${value === current ? '（当前）' : ''}${installed ? (sessionState?.hasNativeSession ? ' · 继续上次对话' : ' · 开始新对话') : ' · 未安装'}`;
          optionMap[value] = option;
          select.appendChild(option);
        }
        // Retired ids are never offered again; `current` is already folded to
        // the lane that replaced it.
        select.value = current;
        const targetInfo = doc.createElement('div');
        targetInfo.style.cssText = 'min-height:34px;font-size:12px;color:var(--chat-muted);line-height:1.5;margin-bottom:8px;';
        const resetRow = doc.createElement('label');
        resetRow.style.cssText = 'display:flex;align-items:flex-start;gap:8px;font-size:12px;color:var(--chat-text);background:var(--chat-canvas);border:1px solid var(--chat-line);border-radius:7px;padding:9px;margin-bottom:14px;cursor:pointer;';
        const reset = doc.createElement('input');
        reset.type = 'checkbox';
        reset.style.marginTop = '2px';
        const resetText = doc.createElement('span');
        resetText.textContent = '重新开始目标 CLI（仅在切换后无法继续时勾选，当前任务信息会保留）';
        resetRow.append(reset, resetText);
        const warning = doc.createElement('div');
        warning.style.cssText = 'font-size:12px;color:var(--chat-warning);line-height:1.55;margin-bottom:14px;';
        warning.textContent = '运行中也可以保存：本轮继续使用当前 CLI，下轮开始时切换，保留排队消息与任务上下文。';
        const actions = doc.createElement('div');
        actions.style.cssText = 'display:flex;gap:8px;justify-content:flex-end;'
          + 'position:sticky;bottom:-20px;background:var(--chat-surface);padding:12px 0 20px;margin-bottom:-20px;';
        const cancel = doc.createElement('button');
        cancel.textContent = '取消';
        cancel.style.cssText = 'background:var(--chat-soft);border:1px solid var(--chat-line);border-radius:6px;color:var(--chat-text);font-size:13px;padding:7px 15px;cursor:pointer;';
        const ok = doc.createElement('button');
        ok.textContent = '确认切换';
        ok.style.cssText = 'background:#238636;border:1px solid #2ea043;border-radius:6px;color:#fff;font-size:13px;padding:7px 15px;cursor:pointer;';
        actions.append(cancel, ok);

        const stopPolling = () => { if (pollTimer) { clearTimer(pollTimer); pollTimer = null; } };
        const isInstalled = cli => availLocal[cli]?.available !== false
          || (installJob && installJob.cli === cli && installJob.status === 'done');
        const setOkEnabled = on => {
          ok.disabled = !on;
          ok.style.opacity = on ? '1' : '0.55';
          ok.style.cursor = on ? 'pointer' : 'not-allowed';
        };
        const refreshOptionLabel = cli => {
          const option = optionMap[cli];
          if (!option) return;
          const meta = cliMeta?.[cli];
          const sessionState = stateOf(cli);
          const installed = isInstalled(cli);
          option.textContent = `${cliLabelText(cli, meta)}${cli === current ? '（当前）' : ''}${installed ? (sessionState?.hasNativeSession ? ' · 继续上次对话' : ' · 开始新对话') : ' · 未安装'}`;
        };

        // 渲染进行中/完成/失败状态的安装面板(写入 targetInfo)
        const renderInstallState = () => {
          const job = installJob;
          const meta = cliMeta?.[job.cli];
          const label = meta?.label || job.cli;
          if (job.status === 'done') {
            setOkEnabled(true);
            const done = doc.createElement('div');
            done.style.cssText = 'color:var(--chat-success);';
            done.textContent = `安装完成, 可以切换到 ${label}。`;
            targetInfo.appendChild(done);
            return;
          }
          if (job.status === 'error') {
            setOkEnabled(false);
            const err = doc.createElement('div');
            err.style.cssText = 'color:var(--chat-danger);white-space:pre-wrap;margin-bottom:6px;';
            err.textContent = job.error || '安装失败。';
            targetInfo.appendChild(err);
            if (job.hint) {
              const hint = doc.createElement('div');
              hint.style.cssText = 'color:var(--chat-warning);white-space:pre-wrap;margin-bottom:6px;';
              hint.textContent = job.hint;
              targetInfo.appendChild(hint);
            }
            if (job.logTail) {
              const log = doc.createElement('div');
              log.style.cssText = 'font-family:ui-monospace,monospace;font-size:11px;color:var(--chat-muted);white-space:pre-wrap;max-height:140px;overflow:auto;background:var(--chat-canvas);border:1px solid var(--chat-line);border-radius:6px;padding:6px;margin-bottom:6px;';
              log.textContent = job.logTail;
              targetInfo.appendChild(log);
            }
            const spec = specs?.[job.cli];
            const cmdText = spec?.display || spec?.command || job.command || '';
            if (cmdText) {
              const cmd = doc.createElement('div');
              cmd.style.cssText = 'font-family:ui-monospace,monospace;font-size:11px;color:var(--chat-muted);white-space:pre-wrap;margin-bottom:6px;word-break:break-all;';
              cmd.textContent = cmdText;
              targetInfo.appendChild(cmd);
            }
            const retry = doc.createElement('button');
            retry.textContent = '重试';
            retry.style.cssText = 'background:var(--chat-soft);border:1px solid var(--chat-line);border-radius:6px;color:var(--chat-text);font-size:12px;padding:5px 11px;cursor:pointer;';
            retry.addEventListener('click', () => startInstall(job.cli));
            targetInfo.appendChild(retry);
            return;
          }
          // running: spinner + 状态 + 最近 logTail
          setOkEnabled(false);
          const row = doc.createElement('div');
          row.style.cssText = 'display:flex;align-items:center;gap:8px;margin-bottom:6px;';
          const spinner = doc.createElement('span');
          spinner.textContent = '⏳';
          const status = doc.createElement('span');
          status.style.cssText = 'color:var(--chat-text);';
          status.textContent = '安装中...';
          row.append(spinner, status);
          targetInfo.appendChild(row);
          if (job.logTail) {
            const log = doc.createElement('div');
            log.style.cssText = 'font-family:ui-monospace,monospace;font-size:11px;color:var(--chat-muted);white-space:pre-wrap;max-height:120px;overflow:auto;background:var(--chat-canvas);border:1px solid var(--chat-line);border-radius:6px;padding:6px;';
            log.textContent = job.logTail;
            targetInfo.appendChild(log);
            log.scrollTop = log.scrollHeight;
          }
        };

        const updateInfo = () => {
          targetInfo.textContent = '';
          const cli = select.value;
          const meta = cliMeta?.[cli];
          const label = meta?.label || cli;
          // 有进行中/已完成/失败的安装任务: 优先展示其状态面板(done 也显示"安装完成, 可以切换")
          if (installJob && installJob.cli === cli) {
            renderInstallState();
            return;
          }
          if (isInstalled(cli)) {
            const sessionState = stateOf(cli);
            targetInfo.textContent = sessionState?.hasNativeSession
              ? `将继续 ${label} 上次的对话，并带上切换后新增的内容。`
              : `将打开新的 ${label} 对话，并带上当前任务信息。`;
            const note = deprecationNoteNode(meta);
            if (note) targetInfo.appendChild(note);
            setOkEnabled(true);
            return;
          }
          // 未安装: 暂不允许确认切换
          setOkEnabled(false);
          if (!hasHooks) {
            targetInfo.textContent = `${label} 未安装。`;
            return;
          }
          if (specsLoading) {
            targetInfo.textContent = '正在加载安装信息...';
            return;
          }
          // 选中态是**车道**，而 specs 是**家族**键（升级/安装的对象是家族的 CLI 制品）:
          // 先落到家族。chat-only 的 bundled 车道（引擎随 MultiCC 走）没有制品可装
          // —— 拿家族的命令去装会让人以为修好了，所以如实说去哪儿升。`claude` 这类
          // 同一 id 还拥有终端制品的车道仍按家族制品处理。
          const catalog = window.MultiCCProviderCatalog;
          const hasOwnArtifact = catalog && (catalog.cliHasOwnArtifact
            ? catalog.cliHasOwnArtifact(cli)
            : !catalog.cliIsBundled(cli));
          if (catalog && !hasOwnArtifact) {
            const engines = catalog.cliBundledEnginesOf(cli).map(e => e.engine).join(' / ');
            targetInfo.textContent = `${label} 的引擎${engines ? `（${engines}）` : ''}随 MultiCC 一起发布，请升级 MultiCC 本身。`;
            return;
          }
          const spec = specs?.[(catalog && catalog.cliFamilyOf && catalog.cliFamilyOf(cli)) || cli];
          if (!spec) {
            targetInfo.textContent = `${label} 暂无可用的安装信息。`;
            return;
          }
          if (spec.auto === false) {
            const manual = doc.createElement('div');
            manual.style.cssText = 'white-space:pre-wrap;color:var(--chat-text);';
            manual.textContent = spec.manual || '需要手动安装。';
            targetInfo.appendChild(manual);
            return;
          }
          // auto: 一键安装按钮 + 将执行的命令
          const row = doc.createElement('div');
          row.style.cssText = 'display:flex;align-items:center;gap:10px;';
          const btn = doc.createElement('button');
          btn.textContent = '一键安装';
          btn.style.cssText = 'background:#1f6feb;border:1px solid #388bfd;border-radius:6px;color:#fff;font-size:12px;padding:6px 12px;cursor:pointer;white-space:nowrap;';
          const cmd = doc.createElement('div');
          cmd.style.cssText = 'flex:1;min-width:0;font-family:ui-monospace,monospace;color:var(--chat-muted);white-space:nowrap;overflow:hidden;text-overflow:ellipsis;';
          const cmdText = spec.display || spec.command || '';
          cmd.textContent = cmdText;
          cmd.title = cmdText;
          row.append(btn, cmd);
          targetInfo.appendChild(row);
          btn.addEventListener('click', () => startInstall(cli));
        };

        const startInstall = async cli => {
          if (!hasHooks) return;
          installJob = { cli, jobId: null, status: 'running', logTail: '', error: null, command: '' };
          updateInfo();
          try {
            const res = await hk.installCli(cli);
            if (closed) return;
            if (res && res.alreadyInstalled) {
              installJob = { cli, jobId: null, status: 'done', logTail: '', error: null, command: '' };
              availLocal[cli] = { available: true };
              if (hk.onAvailabilityChange) { try { hk.onAvailabilityChange(cli); } catch (_) {} }
              refreshOptionLabel(cli);
              stopPolling();
              updateInfo();
              return;
            }
            if (res && res.jobId) {
              // 202 新任务 / 409 已有 running 任务: 都拿 jobId 直接接管轮询
              installJob = { cli, jobId: res.jobId, status: 'running', logTail: '', error: null, command: '' };
              startPolling(cli);
              updateInfo();
              return;
            }
            installJob = { cli, jobId: null, status: 'error', logTail: '', error: (res && res.error) || '安装失败。', command: '' };
            updateInfo();
          } catch (e) {
            installJob = { cli, jobId: null, status: 'error', logTail: '', error: (e && e.message) || '安装失败。', command: '' };
            updateInfo();
          }
        };

        const startPolling = cli => {
          stopPolling();
          const tick = async () => {
            const job = installJob;
            if (!job || job.cli !== cli || !job.jobId) return;
            try {
              const res = await hk.pollInstall(job.jobId);
              if (closed) return;
              if (res && res.transient) { pollTimer = setTimer(tick, 2000); return; }
              const j = res && res.job;
              if (!j) {
                // 404/未知 jobId: 终态, 当失败处理, 不再轮询
                installJob = { cli, jobId: job.jobId, status: 'error', logTail: job.logTail || '', error: (res && res.error) || '安装任务已失效。', command: job.command || '' };
                stopPolling();
                updateInfo();
                return;
              }
              installJob = {
                cli, jobId: job.jobId,
                status: j.status || 'running',
                logTail: j.logTail || job.logTail || '',
                error: j.error || null,
                command: j.command || job.command || '',
              };
              if (installJob.status === 'done') {
                availLocal[cli] = { available: true };
                if (hk.onAvailabilityChange) { try { hk.onAvailabilityChange(cli); } catch (_) {} }
                refreshOptionLabel(cli);
                stopPolling();
                updateInfo();
                return;
              }
              if (installJob.status === 'error') {
                stopPolling();
                updateInfo();
                return;
              }
              updateInfo();
              pollTimer = setTimer(tick, 2000);
            } catch (_) {
              // 瞬时网络错误: 继续轮询, 不打断
              if (closed) return;
              pollTimer = setTimer(tick, 2000);
            }
          };
          pollTimer = setTimer(tick, 2000);
        };

        select.addEventListener('change', updateInfo);
        updateInfo();
        box.append(title, description, select, targetInfo, resetRow, warning, actions);
        overlay.appendChild(box);
        doc.body.appendChild(overlay);
        // 弹窗关闭(取消/确认/遮罩)一律停轮询; 置 closed 阻断 in-flight 回调重排
        const close = value => { closed = true; stopPolling(); overlay.remove(); resolve(value); };
        cancel.addEventListener('click', () => close(null));
        ok.addEventListener('click', () => { if (ok.disabled) return; close({ cli: select.value, fresh: reset.checked }); });
        overlay.addEventListener('click', event => { if (event.target === overlay) close(null); });

        // 打开弹窗即拉取安装规格; 仅在 hooks 可用时
        if (hasHooks) {
          specsLoading = true;
          Promise.resolve().then(() => hk.fetchSpecs()).then(res => {
            specs = (res && res.specs) ? res.specs : res;
          }).catch(() => { specs = null; }).then(() => {
            specsLoading = false;
            if (doc.body.contains(overlay)) updateInfo();
          });
        }
      });
    }

    // Task-keyed rows still spinning: what the panel shows as running background
    // work. The token-rate chip trusts this over its own timers, so the chip and
    // the panel can never disagree about whether background work is in flight.
    function danmakuRunningCount() {
      let count = 0;
      for (const [key, row] of danmaku.rows) {
        if (key.startsWith('t:') && row.state === 'start') count++;
      }
      return count;
    }

    return Object.freeze({
      accumulateLiveUsage,
      fmtDuration,
      buildUsageLine,
      buildTimingLine,
      buildModelAttributionLine,
      attachUsageLine,
      attachModelAttribution,
      ensureStreamTail,
      setStreamStatus,
      removeStreamTail,
      classifyDisplay,
      renderAuxClassify,
      syncClassifyCancelAffordance,
      applyAuxVerdictStaleness,
      renderLiveness,
      pushDanmaku,
      danmakuRunningCount,
      danmakuOnDisconnect,
      reconcileDanmakuTasks,
      settleTurnScopedDanmaku,
      dismissDanmakuRow,
      toggleDanmakuCollapse,
      showThinking,
      hideThinking,
      getThinkingElement: () => thinkingEl,
      renderApiError,
      clearApiError,
      showDisconnectBanner,
      clearDisconnectBanner,
      startTitleAnimation,
      stopTitleAnimation,
      renderDiff,
      confirm: (message, settings) => dialog(message, settings, false),
      alert: (message, settings) => dialog(message, settings, true),
      prompt,
      showCliSwitchPicker,
    });
  }

  // Pure liveness-state → display descriptor. Mirrors classifyDisplay but for the
  // transport-level liveness verdict (working / idle / stalled) from
  // GET /api/sessions/:id/liveness. Kept module-level and translate-free so it is
  // unit-testable; the label is localized at render time.
  // Working may be refined by the turn stage (request / thinking / tool) the
  // server derives from the per-lane turn timeline; `stagePrecise === false`
  // means the lane never streams frame-level reasoning, so `request` is
  // "requesting / thinking" rather than a pure network wait.
  const LIVENESS_STAGE_KEYS = Object.freeze({
    request: 'livenessRequesting', thinking: 'livenessThinking', tool: 'livenessToolRunning',
  });
  function livenessDisplay(state, verdict) {
    switch (state) {
      case 'working': {
        let stage = verdict && verdict.stage;
        if (!stage && verdict && verdict.proxyPhase === 'request') stage = 'request';
        let labelKey = LIVENESS_STAGE_KEYS[stage] || 'livenessWorking';
        if (stage === 'request' && verdict.stagePrecise === false) labelKey = 'livenessRequestingOrThinking';
        // The proxy already saw the last request end while the CLI sits in its
        // own retry backoff: more actionable than "thinking", which reads as a
        // deadlock during the (measured ~5min) silent window.
        if (verdict && verdict.awaitingRetryMs != null) labelKey = 'livenessAwaitingRetry';
        return { tint: 'running', dot: 'working', labelKey };
      }
      case 'stalled': return { tint: 'error', dot: 'stalled', labelKey: 'livenessStalled' };
      case 'idle': return { tint: 'idle', dot: 'idle', labelKey: 'livenessIdle' };
      default: return { tint: 'idle', dot: 'unknown', labelKey: 'livenessUnknown' };
    }
  }

  const api = Object.freeze({ createLiveUi, accumulateLiveUsage, fmtDuration, bindHeaderMoreMenu, livenessDisplay });
  if (typeof module !== 'undefined' && module.exports) module.exports = api;
  global.MultiCCChatLiveUi = api;
})(typeof window !== 'undefined' ? window : globalThis);

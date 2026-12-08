'use strict';

// Build sentinel — bump when shipping voice/HUD changes so users hitting a
// stale cache immediately see a mismatch in devtools.
window.__multiccClientBuild = 'voice-task-label-2026-08-20';
console.log('[multicc] client.js build', window.__multiccClientBuild);

// Simple HTML escape helper — canonical copy in shared/dom-helpers.js.

// 字节数/相对时间的唯一来源（shared/format.js，index.html 里先于本文件加载）。这是普通
// 脚本，没有自己的 require，也拿不到别的模块的局部别名 —— 文件面板和上传上限这两处
// 一直在用 FMT 却没人定义过它，一画到文件大小就是 ReferenceError。取法同 air-push.js。
const FMT = (typeof window !== 'undefined' && window.MultiCCFormat)
  || (typeof globalThis !== 'undefined' && globalThis.MultiCCFormat)
  || null;

// 画进 DOM 的每一句都走这里：i18n.js 的 t() 取不到词条就把 key 原样返回，那会把
// termCwdUnknown 这种东西印到屏幕上。中文原样留在调用点当兜底，词典没加载时页面
// 至少还是中文。（本文件是普通脚本，t 就是页面全局那个。）
function tr(key, fallback, params) {
  const value = typeof t === 'function' ? t(key, params) : key;
  return value === key && fallback !== undefined ? fallback : value;
}

// Open the project memo (stored in multicc, not in the project) as a popup.
async function openMemo() {
  const mm = document.getElementById('memo-modal');
  if (!mm) return;
  if (mm.style.display === 'flex') { closeMemo(); return; }

  // Resolve dirId from session info
  let dirId = _memoDirId;
  if (!dirId && currentSessionId) {
    try {
      const r = await fetch(withToken(`/api/sessions/${encodeURIComponent(currentSessionId)}`));
      if (r.ok) {
        const s = await r.json();
        dirId = s.dirId || (s.persisted && s.persisted.dirId) || '';
      }
    } catch (_) {}
    if (!dirId) {
      // Fallback: scan all sessions
      try {
        const all = await (await fetch(withToken('/api/sessions'))).json();
        const found = (Array.isArray(all) ? all : []).find(x => x.id === currentSessionId);
        if (found) dirId = found.dirId || '';
      } catch (_) {}
    }
    _memoDirId = dirId || '';
  }

  if (!dirId) {
    const statusEl = document.getElementById('memo-status');
    if (statusEl) statusEl.textContent = t('termMemoNoDir');
    mm.style.display = 'flex';
    return;
  }

  await loadMemo();
  mm.style.display = 'flex';
  const ta = document.getElementById('memo-text');
  if (ta) setTimeout(() => ta.focus(), 100);
}
let _memoDirId = '';

function closeMemo() {
  const mm = document.getElementById('memo-modal');
  if (mm) mm.style.display = 'none';
  const picker = document.getElementById('memo-picker');
  if (picker) picker.style.display = 'none';
}

async function loadMemo() {
  const dirId = _memoDirId;
  if (!dirId) return;
  const statusEl = document.getElementById('memo-status');
  try {
    const r = await fetch(withToken(`/api/directories/${encodeURIComponent(dirId)}/memo`));
    if (!r.ok) { if (statusEl) statusEl.textContent = t('termLoadFailed', { msg: 'HTTP ' + r.status }); return; }
    const data = await r.json();
    const ta = document.getElementById('memo-text');
    if (ta) ta.value = data.text || '';
    const subEl = document.getElementById('memo-subtitle');
    if (subEl) subEl.textContent = data.path || (data.exists ? '' : t('termMemoNotCreated'));
    try {
      const dirs = await (await fetch(withToken('/api/directories'))).json();
      const d = (dirs || []).find(x => x.id === dirId);
      if (d) {
        const titleEl = document.getElementById('memo-title');
        if (titleEl) titleEl.textContent = t('termMemoTitleNamed', { name: d.name });
      }
    } catch (_) {}
  } catch (e) { if (statusEl) statusEl.textContent = t('termLoadFailed', { msg: e.message }); }
}

async function saveMemo() {
  const dirId = _memoDirId;
  if (!dirId) return;
  const text = document.getElementById('memo-text')?.value;
  if (text === undefined) return;
  const statusEl = document.getElementById('memo-status');
  if (statusEl) statusEl.textContent = t('termSaving');
  try {
    const r = await fetch(withToken(`/api/directories/${encodeURIComponent(dirId)}/memo`), {
      method: 'PUT', headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ text }),
    });
    if (!r.ok) { const e = await r.json().catch(() => ({})); if (statusEl) statusEl.textContent = t('termSaveFailed', { msg: e.error || r.status }); return; }
    if (statusEl) statusEl.textContent = t('termSavedAt', { time: new Date().toLocaleTimeString(getLocale()) });
  } catch (e) { if (statusEl) statusEl.textContent = t('termSaveFailed', { msg: e.message }); }
}

function memoCurrentLineText() {
  const ta = document.getElementById('memo-text');
  if (!ta) return '';
  const v = ta.value;
  const pos = ta.selectionStart;
  const before = v.lastIndexOf('\n', Math.max(0, pos - 1));
  const after = v.indexOf('\n', pos);
  const start = before === -1 ? 0 : before + 1;
  const end = after === -1 ? v.length : after;
  let line = v.slice(start, end);
  line = line.replace(/^\s*[-*+]\s+\[[ xX]\]\s*/, '');
  line = line.replace(/^\s*[-*+]\s+/, '');
  line = line.replace(/^\s*\d+\.\s+/, '');
  line = line.replace(/^\s*#+\s+/, '');
  return line.trim();
}

async function memoOpenPicker() {
  const dirId = _memoDirId;
  if (!dirId) return;
  const text = memoCurrentLineText();
  if (!text) {
    const statusEl = document.getElementById('memo-status');
    if (statusEl) statusEl.textContent = t('termMemoEmptyLine');
    return;
  }
  try {
    const all = await (await fetch(withToken('/api/sessions'))).json();
    const sessions = (Array.isArray(all) ? all : [])
      .filter(s => s.dirId === dirId && s.kind === 'chat' && s.type !== 'aux' && s.type !== 'gateway');
    if (!sessions.length) {
      const statusEl = document.getElementById('memo-status');
      if (statusEl) statusEl.textContent = t('termMemoNoSessions');
      return;
    }
    const preview = document.getElementById('memo-picker-preview');
    if (preview) preview.textContent = text.length > 200 ? text.slice(0, 200) + '…' : text;
    const list = document.getElementById('memo-picker-list');
    if (list) {
      list.innerHTML = sessions.map(s => {
        const label = s.label && s.label !== s.id
          ? `${escapeHtml(s.label)} <span style="color:#6e7681;">${escapeHtml(s.id)}</span>`
          : escapeHtml(s.id);
        return `<button class="hdr-btn" data-id="${escapeHtml(s.id)}" style="width:100%;justify-content:space-between;"><span style="overflow:hidden;text-overflow:ellipsis;text-align:left;">${label}</span><span style="color:#6e7681;font-size:11px;flex-shrink:0;">chat</span></button>`;
      }).join('');
      for (const btn of list.querySelectorAll('button')) {
        btn.onclick = () => memoConfirmSend(btn.getAttribute('data-id'));
      }
    }
    const picker = document.getElementById('memo-picker');
    if (picker) picker.style.display = 'flex';
  } catch (e) {
    const statusEl = document.getElementById('memo-status');
    if (statusEl) statusEl.textContent = t('termLoadSessionsFailed', { msg: e.message });
  }
}

function memoPickerClose() {
  const picker = document.getElementById('memo-picker');
  if (picker) picker.style.display = 'none';
}

async function memoConfirmSend(sessionId) {
  memoPickerClose();
  const dirId = _memoDirId;
  const text = memoCurrentLineText();
  if (!text || !dirId) return;
  const statusEl = document.getElementById('memo-status');
  if (statusEl) statusEl.textContent = t('termSendingTo', { id: sessionId });
  try {
    const r = await fetch(withToken(`/api/directories/${encodeURIComponent(dirId)}/memo/send`), {
      method: 'POST', headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ text, sessionId }),
    });
    if (!r.ok) { const e = await r.json().catch(() => ({})); if (statusEl) statusEl.textContent = t('termSendFailed', { msg: e.error || r.status }); return; }
    if (statusEl) statusEl.textContent = t('termSentTo', { id: sessionId, time: new Date().toLocaleTimeString(getLocale()) });
  } catch (e) { if (statusEl) statusEl.textContent = t('termSendFailed', { msg: e.message }); }
}

// Bind memo popup events
(function initMemo() {
  const mm = document.getElementById('memo-modal');
  if (!mm) return;
  mm.addEventListener('click', (e) => { if (e.target === mm) closeMemo(); });
  const closeBtn = document.getElementById('memo-close-btn');
  if (closeBtn) closeBtn.addEventListener('click', closeMemo);
  const saveBtn = document.getElementById('memo-save-btn');
  if (saveBtn) saveBtn.addEventListener('click', saveMemo);
  const sendBtn = document.getElementById('memo-send-btn');
  if (sendBtn) sendBtn.addEventListener('click', memoOpenPicker);
  const ta = document.getElementById('memo-text');
  if (ta) {
    ta.addEventListener('keydown', (e) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 's') {
        e.preventDefault();
        saveMemo();
      }
      if (e.key === 'Escape') closeMemo();
    });
  }
})();

/* ── Terminal setup ── */
const _isMobile = /Mobi|Android|iPhone|iPad/i.test(navigator.userAgent) || window.innerWidth <= 768;

/* ── Mobile layout fix: use fixed px instead of vh, track visualViewport ── */
const _initialHeight = window.innerHeight;  // capture once, before keyboard

function fixMobileLayout() {
  if (!_isMobile) return;
  // Terminal = 1/3 of the initial screen height (fixed px, immune to keyboard)
  const termWrap = document.getElementById('terminal-wrap');
  if (termWrap) termWrap.style.height = Math.floor(_initialHeight / 3) + 'px';

  // Body height = visual viewport (shrinks when keyboard opens → no black gap)
  const vh = window.visualViewport?.height ?? window.innerHeight;
  document.body.style.height = vh + 'px';
}

fixMobileLayout();
if (_isMobile && window.visualViewport) {
  window.visualViewport.addEventListener('resize', () => {
    const vh = window.visualViewport.height;
    document.body.style.height = vh + 'px';
  });
}

// 字号：10–24，记在 localStorage（刷新/重连后保持）。改完必须 fit + 把新的 cols/rows
// 报给服务端，否则 tmux 那边还是旧宽度，行会折得乱七八糟。
const FONT_MIN = 10, FONT_MAX = 24, FONT_KEY = 'multicc-terminal-font-size';
let fontSize = (() => {
  const saved = Number(localStorage.getItem(FONT_KEY));
  return Number.isFinite(saved) && saved >= FONT_MIN && saved <= FONT_MAX ? saved : 14;
})();

const term = new Terminal({
  cursorBlink: true,
  allowProposedApi: true,
  scrollback: _isMobile ? 1000 : 5000,
  fontFamily: '"Cascadia Code", "Fira Code", "Jetbrains Mono", Consolas, "Courier New", monospace',
  fontSize,
  lineHeight: 1.25,
  theme: {
    background:          '#0d1117',
    foreground:          '#c9d1d9',
    cursor:              '#f78166',
    cursorAccent:        '#0d1117',
    selectionBackground: '#264f78',
    black:   '#484f58', red:     '#ff7b72', green:   '#3fb950', yellow:  '#d29922',
    blue:    '#58a6ff', magenta: '#bc8cff', cyan:    '#39c5cf', white:   '#b1bac4',
    brightBlack:   '#6e7681', brightRed:     '#ffa198', brightGreen:   '#56d364',
    brightYellow:  '#e3b341', brightBlue:    '#79c0ff', brightMagenta: '#d2a8ff',
    brightCyan:    '#56d4dd', brightWhite:   '#f0f6fc',
  },
});

const fitAddon     = new FitAddon.FitAddon();
const webLinksAddon = new WebLinksAddon.WebLinksAddon();
const searchAddon  = new SearchAddon.SearchAddon();

term.loadAddon(fitAddon);
term.loadAddon(webLinksAddon);
term.loadAddon(searchAddon);
term.open(document.getElementById('terminal'));
fitAddon.fit();

/* ── Find in the buffer (⌘F / Ctrl+F) ──
   终端输出动辄几千行，肉眼滚是找不动东西的。命中计数走 addon 自己的结果回调，
   所以「3/17」这种数字是搜索项的真实命中数，不是我们另算的一份。 */
const FIND_DECORATIONS = {
  matchOverviewRuler: '#58a6ff', activeMatchColorOverviewRuler: '#f78166',
  matchBackground: '#1f6feb55', activeMatchBackground: '#f7816655',
};
const findBar   = document.getElementById('find-bar');
const findInput = document.getElementById('find-input');
const findCount = document.getElementById('find-count');
const findCase  = document.getElementById('find-case');
let findCaseSensitive = false;

function runFind(incremental, backwards) {
  const query = findInput.value;
  if (!query) { findCount.textContent = ''; searchAddon.clearDecorations?.(); return; }
  const options = { incremental, caseSensitive: findCaseSensitive, decorations: FIND_DECORATIONS };
  if (backwards) searchAddon.findPrevious(query, options);
  else searchAddon.findNext(query, options);
}

function openFind() {
  findBar.hidden = false;
  findInput.focus();
  findInput.select();
  runFind(true, false);
}

function closeFind() {
  findBar.hidden = true;
  findCount.textContent = '';
  if (document.activeElement === findInput) term.focus();
}

searchAddon.onDidChangeResults?.(({ resultIndex, resultCount }) => {
  findCount.textContent = resultCount ? `${resultIndex + 1}/${resultCount}` : tr('termFindNoMatch', '无匹配');
});
document.getElementById('find-btn').onclick = () => (findBar.hidden ? openFind() : closeFind());
document.getElementById('find-prev').onclick = () => runFind(false, true);
document.getElementById('find-next').onclick = () => runFind(false, false);
document.getElementById('find-close').onclick = closeFind;
findCase.onclick = () => {
  findCaseSensitive = !findCaseSensitive;
  findCase.setAttribute('aria-pressed', String(findCaseSensitive));
  findCase.style.color = findCaseSensitive ? '#f78166' : '';
  runFind(false, false);
};
findInput.addEventListener('input', () => runFind(true, false));
findInput.addEventListener('keydown', event => {
  if (event.key === 'Enter') { event.preventDefault(); runFind(false, event.shiftKey); }
  else if (event.key === 'Escape') { event.preventDefault(); closeFind(); }
});

/* ── Font size (A-/A+ 与 ⌘± / Ctrl±) ── */
function applyFontSize(next) {
  const size = Math.min(FONT_MAX, Math.max(FONT_MIN, Math.round(next)));
  if (size === fontSize) return size;
  fontSize = size;
  term.options.fontSize = size;
  try { localStorage.setItem(FONT_KEY, String(size)); } catch (_) {}
  fitAddon.fit();   // cols/rows 变了 → term.onResize → 自动发一次 {type:'resize'}
  return size;
}
document.getElementById('font-up-btn').onclick = () => applyFontSize(fontSize + 1);
document.getElementById('font-down-btn').onclick = () => applyFontSize(fontSize - 1);

/* ── 快捷键：在 xterm 之前拦一道（返回 false = xterm 不处理，也不发给 PTY） ──
   只用**平台的主修饰键**：macOS 认 ⌘、其它认 Ctrl。这样 mac 上 Ctrl+K（shell 的
   kill-line）照旧发给 CLI，只有 ⌘K 才是清屏。 */
const IS_MAC = /Mac|iPhone|iPad/i.test(navigator.platform || navigator.userAgent || '');
term.attachCustomKeyEventHandler(event => {
  if (event.type !== 'keydown') return true;
  const mod = IS_MAC ? event.metaKey : event.ctrlKey;
  const key = (event.key || '').toLowerCase();
  if (key === 'escape' && !findBar.hidden) { closeFind(); return false; }
  if (!mod || event.altKey) return true;
  if (key === 'f') { event.preventDefault(); openFind(); return false; }
  if (key === 'g') { event.preventDefault(); runFind(false, event.shiftKey); return false; }
  if (key === '=' || key === '+') { event.preventDefault(); applyFontSize(fontSize + 1); return false; }
  if (key === '-') { event.preventDefault(); applyFontSize(fontSize - 1); return false; }
  if (key === '0') { event.preventDefault(); applyFontSize(14); return false; }
  if (key === 'k') { event.preventDefault(); term.clear(); return false; }
  return true;
});

/* ── Status helpers ── */
const dot          = document.getElementById('status-dot');
const label        = document.getElementById('status-label');
const reconnBtn    = document.getElementById('reconnect-btn');
const sessionLabel = document.getElementById('session-label');

function setStatus(state, text) {
  dot.className    = state;
  label.textContent = text;
  reconnBtn.style.display = state === 'disconnected' ? 'block' : 'none';
}

/** Check if terminal is scrolled to (near) bottom */
function isAtBottom() {
  const buf = term.buffer.active;
  return buf.viewportY >= buf.baseY - 2;
}

/* ── Session ID ── */
let currentSessionId = new URLSearchParams(location.search).get('id') || '';
const _urlToken = new URLSearchParams(location.search).get('token') || '';

/** Identity shim: URL-token auth was replaced by cookie/session auth. Kept as the
 *  single seam every API URL still flows through (see public/chat.js). */
function withToken(url) { return url; }

/* ── Dynamic favicon + title from session ID ── */
/* _hashColor (session-name → tab colour) lives in shared/dom-helpers.js, so
   the standalone client page and the chat page agree on the same palette. */
function updateTabIdentity(id) {
  if (!id) return;
  document.title = `${id} — MultiCC`;
  const letter = id.charAt(0).toUpperCase();
  const color = _hashColor(id);
  const svg = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64"><rect width="64" height="64" rx="14" fill="#161b22"/><text x="32" y="45" text-anchor="middle" font-family="system-ui,sans-serif" font-size="38" font-weight="700" fill="${color}">${letter}</text></svg>`;
  let link = document.querySelector('link[rel="icon"]');
  if (!link) { link = document.createElement('link'); link.rel = 'icon'; document.head.appendChild(link); }
  link.type = 'image/svg+xml';
  link.href = 'data:image/svg+xml,' + encodeURIComponent(svg);
}

function updateSessionLabel(id) {
  if (!sessionLabel) return;
  sessionLabel.textContent = `#${id}`;
  sessionLabel.title = `Session ID: ${id} — click to copy URL`;
}

if (currentSessionId) { updateSessionLabel(currentSessionId); updateTabIdentity(currentSessionId); }

if (sessionLabel) {
  sessionLabel.addEventListener('click', () => {
    navigator.clipboard.writeText(location.href).then(() => {
      const prev = sessionLabel.textContent;
      sessionLabel.textContent = 'Copied!';
      setTimeout(() => { sessionLabel.textContent = prev; }, 1500);
    });
  });
}

/* ── 信息条 + 同目录终端切换 ──
   这一页认识自己的唯一途径是一条 WS 帧（session_id: {id, cli}）：cwd、分支、
   provider·model 一概不知道，而在同目录几个终端之间跳来跳去时，「现在这条开在哪个
   worktree、哪个模型上、落后基分支几个提交」正是要看的东西。
   数据一次 `GET /api/sessions` 就够（列表里每条都带 cwd / mergeState / provider /
   model / dirId），顺带把同目录的终端算出来 —— 不再逐条问详情。
   也不轮询：终端页是长期挂着的，分支不会自己动；真要动，relocate 帧和切回前台各刷一次。 */
const infoBar      = document.getElementById('term-info');
const infoCwd      = document.getElementById('term-info-cwd');
const infoWorktree = document.getElementById('term-info-worktree');
const infoBranch   = document.getElementById('term-info-branch');
const infoModel    = document.getElementById('term-info-model');
const switchBox    = document.getElementById('term-switch');
const switchPos    = document.getElementById('term-switch-pos');
const termPrevBtn  = document.getElementById('term-prev');
const termNextBtn  = document.getElementById('term-next');

let _termCtx = null;    // 上屏的那份事实（也是测试读的口子）
let _termCtxGen = 0;    // 只让最后一次刷新的结果上屏：慢的旧请求不该盖掉新的

/** 托管 worktree 一律住在 `<repo>/.multicc-worktrees/<name>`（agent 的是
 *  `.claude/worktrees/<name>`）。读不出来就是主检出 —— 不硬编一个名字。 */
function worktreeNameOf(cwd) {
  const match = /\/\.(?:multicc-worktrees|claude\/worktrees)\/([^/]+)/.exec(String(cwd || ''));
  return match ? match[1] : null;
}

function _stamp(value) {
  const n = typeof value === 'number' ? value : Date.parse(value);
  return Number.isFinite(n) ? n : 0;
}

/** mergeState 有好几种「没有分支可说」的形状，各有各的实话：`{reason:'loading'}` 是
 *  还没算出来（不等于没有分支）、`no-worktree` 是这条会话就没有 worktree、
 *  `worktreeMissing` 是有记录但目录已被回收、`conflict` 是合不进去。一律不猜分支名。 */
function describeMerge(state) {
  const ms = (state && typeof state === 'object') ? state : {};
  const said = {
    branch: typeof ms.branch === 'string' && ms.branch ? ms.branch : null,
    baseBranch: typeof ms.baseBranch === 'string' && ms.baseBranch ? ms.baseBranch : null,
    behind: Number.isFinite(ms.behind) ? ms.behind : 0,
    ahead: Number.isFinite(ms.ahead) ? ms.ahead : 0,
    note: null,
  };
  // hibernated 也带 worktreeMissing:true（src/git/service/），所以它得先判：
  // 休眠是可恢复的，别说成「已回收」。
  if (ms.reason === 'hibernated') said.note = tr('termMergeHibernated', '工作区已休眠');
  else if (ms.worktreeMissing) said.note = tr('termMergeReclaimed', 'worktree 已回收');
  else if (ms.reason === 'no-worktree') said.note = tr('termMergeNoWorktree', '无 worktree');
  else if (ms.conflict) said.note = tr('termMergeConflict', '有冲突');
  return said;
}

function buildTermContext(self, merge, rows, id) {
  const said = describeMerge(merge);
  const dirId = self.dirId || null;
  const sameDir = new Map();
  for (const row of rows) {
    if (!row || row.kind !== 'terminal' || ['aux', 'gateway'].includes(row.type)) continue;
    // 自己这条连 dirId 都没有（老记录）：那就只认它自己，别把别的目录的终端塞进切换器。
    if (dirId ? row.dirId !== dirId : row.id !== id) continue;
    sameDir.set(row.id, { id: row.id, label: row.label || null, at: _stamp(row.createdAt) });
  }
  if (!sameDir.has(id)) sameDir.set(id, { id, label: self.label || null, at: _stamp(self.createdAt) });
  const siblings = [...sameDir.values()]
    .sort((a, b) => a.at - b.at || String(a.id).localeCompare(String(b.id)))
    .map(entry => ({ id: entry.id, label: entry.label }));
  return {
    id,
    cwd: typeof self.cwd === 'string' && self.cwd ? self.cwd : null,
    dirId,
    cli: self.cli || null,
    worktree: worktreeNameOf(self.cwd),
    worktreeNote: said.note,
    branch: said.branch,
    baseBranch: said.baseBranch,
    behind: said.behind,
    ahead: said.ahead,
    provider: self.provider || null,
    model: self.effectiveModel || self.model || null,
    siblings,
    index: siblings.findIndex(entry => entry.id === id),
  };
}

function setChip(el, text, { warn = false, title = '' } = {}) {
  if (!el) return;
  if (!text) { el.hidden = true; el.textContent = ''; el.title = ''; return; }
  el.hidden = false;
  el.textContent = text;
  el.classList.toggle('warn', warn);
  el.title = title || text;
}

function paintTermSwitch(ctx) {
  if (!switchBox) return;
  const list = (ctx && ctx.siblings) || [];
  // 只有一条终端时不给切换器：切不出去的两颗按钮是噪音。
  if (list.length < 2 || !ctx || ctx.index < 0) { switchBox.hidden = true; return; }
  switchBox.hidden = false;
  if (switchPos) {
    switchPos.textContent = `${ctx.index + 1}/${list.length}`;
    const name = entry => entry.label || entry.id;
    switchPos.title = list.map((entry, i) => `${i === ctx.index ? '›' : ' '} ${name(entry)}`).join('\n');
  }
  const prev = siblingEntry(-1), next = siblingEntry(1);
  if (termPrevBtn) termPrevBtn.title = tr('termPrevTerminal', '上一个终端：{name}', { name: prev ? (prev.label || prev.id) : '' });
  if (termNextBtn) termNextBtn.title = tr('termNextTerminal', '下一个终端：{name}', { name: next ? (next.label || next.id) : '' });
}

function paintTermInfo(ctx) {
  _termCtx = ctx;
  if (!infoBar) return;
  if (!ctx) {
    infoBar.hidden = true;
    if (switchBox) switchBox.hidden = true;
    return;
  }
  infoBar.hidden = false;
  setChip(infoCwd, ctx.cwd || tr('termCwdUnknown', '未知目录'), {
    warn: !ctx.cwd,
    title: ctx.cwd
      ? tr('termCwdTitle', '工作目录：{path}', { path: ctx.cwd })
      : tr('termCwdMissing', '服务端没报上来这条会话的工作目录'),
  });
  setChip(infoWorktree, ctx.worktree ? `worktree ${ctx.worktree}` : ctx.worktreeNote, {
    warn: !ctx.worktree && !!ctx.worktreeNote,
    title: ctx.worktree
      ? tr('termWorktreeTitle', '托管 worktree：{path}', { path: ctx.cwd })
      : (ctx.worktreeNote || ''),
  });
  const branch = ctx.branch
    ? `⎇ ${ctx.branch}${ctx.behind ? ` ↓${ctx.behind}` : ''}${ctx.ahead ? ` ↑${ctx.ahead}` : ''}`
    : null;
  // 基分支那句和没有基分支那句是两条词条：中英文的括号和语序没法用一次拼接糊过去。
  const branchTitle = ctx.baseBranch
    ? tr('termBranchTitleBase', '分支 {branch}（基分支 {base}）：落后 {behind}、领先 {ahead}',
      { branch: ctx.branch, base: ctx.baseBranch, behind: ctx.behind, ahead: ctx.ahead })
    : tr('termBranchTitle', '分支 {branch}：落后 {behind}、领先 {ahead}',
      { branch: ctx.branch, behind: ctx.behind, ahead: ctx.ahead });
  setChip(infoBranch, branch, {
    warn: ctx.behind > 0,
    title: branch ? branchTitle : '',
  });
  setChip(infoModel, [ctx.provider, ctx.model].filter(Boolean).join(' · '), {
    title: tr('termModelTitle', 'provider：{provider} · 模型：{model}', {
      provider: ctx.provider || tr('termNotSpecified', '未指定'),
      model: ctx.model || tr('termNotSpecified', '未指定'),
    }),
  });
  paintTermSwitch(ctx);
}

/** 环形走位：同目录终端就那几条，走到头再走一圈比按不动更符合手感。 */
function siblingEntry(delta) {
  const list = _termCtx ? _termCtx.siblings : [];
  if (!_termCtx || _termCtx.index < 0 || list.length < 2) return null;
  return list[(_termCtx.index + delta + list.length) % list.length] || null;
}

function siblingTarget(delta) {
  const entry = siblingEntry(delta);
  return entry ? entry.id : null;
}

function gotoSibling(delta) {
  const id = siblingTarget(delta);
  if (!id) return;
  const params = new URLSearchParams(location.search);
  params.set('id', id);
  location.href = `${location.pathname}?${params.toString()}`;
}

if (termPrevBtn) termPrevBtn.onclick = () => gotoSibling(-1);
if (termNextBtn) termNextBtn.onclick = () => gotoSibling(1);

async function fetchJsonOrNull(url) {
  try {
    const response = await fetch(withToken(url));
    if (!response.ok) return null;
    return await response.json();
  } catch (_) {
    return null;   // 信息条是附属信息：拿不到就不显示，不去打扰终端本身
  }
}

async function loadTerminalContext() {
  if (!currentSessionId) return null;
  const gen = ++_termCtxGen;
  const id = currentSessionId;
  const listed = await fetchJsonOrNull('/api/sessions');
  if (gen !== _termCtxGen) return null;
  const rows = Array.isArray(listed) ? listed : [];
  // 列表里通常就有自己；万一没有（fleet 隐藏的、刚建还没进表的），退回去单问一次详情。
  const self = rows.find(row => row && row.id === id)
    || await fetchJsonOrNull(`/api/sessions/${encodeURIComponent(id)}`);
  if (gen !== _termCtxGen) return null;
  if (!self || typeof self !== 'object') { paintTermInfo(null); return null; }
  let merge = self.mergeState || null;
  const cached = describeMerge(merge);
  if (!cached.branch && !cached.note) {
    // 列表带的是缓存的那份 mergeState，第一次读常常还是 {reason:'loading'}。补一次现算的
    // —— 只补这一次，不轮询。
    const fresh = await fetchJsonOrNull(`/api/sessions/${encodeURIComponent(id)}/merge-status?refresh=1`);
    if (gen !== _termCtxGen) return null;
    if (fresh && typeof fresh === 'object') merge = fresh;
  }
  const ctx = buildTermContext(self, merge, rows, id);
  paintTermInfo(ctx);
  return ctx;
}

/* ── Voice Notifications (task complete / waiting for action) ── */
const notifyBtn = document.getElementById('notify-btn');
const notifyToast = document.getElementById('notify-toast');
function currentNotifySessionId() {
  return currentSessionId || '';
}
let _notifyEnabled = typeof getTaskNotifyEnabled === 'function'
  ? getTaskNotifyEnabled(currentNotifySessionId())
  : true;
let _notifyLastSucceeded = 0;
let _notifyLastAction = 0;
let _notifyConnectedAt = 0;
let _notifyToastTimer = null;

const NOTIFY_COOLDOWN = 8000;     // min ms between same-type notifications

// Completion / waiting is no longer judged here from raw terminal output.
// The server runs the aux-AI on idle and pushes a `notify` verdict (single
// source of truth, consistent with chat). See the WS `notify` handler below.

function updateNotifyBtn() {
  if (!notifyBtn) return;
  const pushInfo = typeof getPushInfo === 'function' ? getPushInfo() : null;
  const pushOn = !!(pushInfo && pushInfo.subscribed);
  if (_notifyEnabled) {
    notifyBtn.style.background = '#1f6feb';
    notifyBtn.style.borderColor = '#58a6ff';
    notifyBtn.style.color = '#fff';
    notifyBtn.title = pushOn ? t('termNotifyOnPush') : t('termNotifyOn');
  } else {
    notifyBtn.style.background = '#21262d';
    notifyBtn.style.borderColor = '#30363d';
    notifyBtn.style.color = '#c9d1d9';
    notifyBtn.title = t('termNotifyOff');
  }
}
updateNotifyBtn();

if (notifyBtn) {
  notifyBtn.addEventListener('click', async () => {
    const pushOn = typeof isPushSubscribed === 'function' && isPushSubscribed();
    if (_notifyEnabled && pushOn) {
      _notifyEnabled = false;
      if (typeof setTaskNotifyEnabled === 'function') setTaskNotifyEnabled(currentNotifySessionId(), false);
      updateNotifyBtn();
      if (typeof unsubscribePush === 'function') await unsubscribePush();
      updateNotifyBtn();
      return;
    }

    _notifyEnabled = true;
    if (typeof setTaskNotifyEnabled === 'function') setTaskNotifyEnabled(currentNotifySessionId(), true);
    updateNotifyBtn();
    if (typeof ensurePushSubscribed === 'function') {
      const ok = await ensurePushSubscribed();
      if (!ok) {
        _notifyEnabled = false;
        if (typeof setTaskNotifyEnabled === 'function') setTaskNotifyEnabled(currentNotifySessionId(), false);
      }
      updateNotifyBtn();
    }
  });
}

window.addEventListener('multicc-push-state', updateNotifyBtn);

function refreshNotifyPreference() {
  if (typeof getTaskNotifyEnabled === 'function') {
    _notifyEnabled = getTaskNotifyEnabled(currentNotifySessionId());
    updateNotifyBtn();
  }
}

function showNotifyToast(text, type) {
  if (!notifyToast) return;
  // Set toast text (keep close button)
  notifyToast.childNodes[0].nodeType === 3
    ? (notifyToast.firstChild.textContent = text)
    : notifyToast.insertBefore(document.createTextNode(text), notifyToast.firstChild);
  // Update: set text content before the close button
  const closeBtn = notifyToast.querySelector('.toast-close');
  notifyToast.textContent = '';
  notifyToast.appendChild(document.createTextNode(text + ' '));
  notifyToast.appendChild(closeBtn);
  notifyToast.className = type;
  notifyToast.style.display = 'block';
  // Auto-hide after 15s
  if (_notifyToastTimer) clearTimeout(_notifyToastTimer);
  _notifyToastTimer = setTimeout(dismissNotifyToast, 15000);
}

function dismissNotifyToast() {
  if (notifyToast) notifyToast.style.display = 'none';
  if (_notifyToastTimer) { clearTimeout(_notifyToastTimer); _notifyToastTimer = null; }
  // Dismissing toast does NOT stop voice repeating
}

if (notifyToast) {
  notifyToast.addEventListener('click', dismissNotifyToast);
}

// When page becomes visible, stop any ongoing voice and dismiss toast
document.addEventListener('visibilitychange', () => {
  if (document.visibilityState === 'visible') {
    dismissNotifyToast();
    if (window.speechSynthesis) window.speechSynthesis.cancel();
  }
});

// 通知文案只有一份：public/shared/notification-copy.js（与服务器
// src/push/notification-copy.js 同一张表）。本页不加载 i18n.js，模块自带的
// 中文/英文兜底就是这里显示的词。
function outcomeCopy() {
  return typeof MultiCCNotificationCopy !== 'undefined' ? MultiCCNotificationCopy : null;
}

// `spec` is a classify LETTER (D/W/B/E/P/C) or the coarse push type — one table
// decides the words, the toast class and the local-notification bucket.
function speakNotify(text, spec) {
  if (!_notifyEnabled) return;
  const now = Date.now();
  // Skip within first 5s of connection (replay buffer)
  if (now - _notifyConnectedAt < 5000) return;
  // Page is in foreground — user can see the terminal, no need to notify
  if (document.visibilityState === 'visible') return;

  const copy = outcomeCopy();
  const entry = copy ? copy.notificationCopy(spec) : null;
  // 进行中（P）与续报（C）在表里没有推送种类：它们只是状态更新，所以走 'running'
  // 那一档 —— 以前这种帧会被当成成功，提示条染绿还朗读一句「本轮执行成功」。
  const kind = (entry && entry.type)
    || (spec === 'waiting' || spec === 'error' ? spec : 'running');
  if (kind === 'succeeded') {
    if (now - _notifyLastSucceeded < NOTIFY_COOLDOWN) return;
    _notifyLastSucceeded = now;
  } else {
    if (now - _notifyLastAction < NOTIFY_COOLDOWN) return;
    _notifyLastAction = now;
  }

  // Show visual toast + play voice
  showNotifyToast(text, kind);
  // 表说这一档没什么可念的（C / P）：只更新提示条，别出声、别弹系统通知。
  if (entry && !entry.voiceKey) return;

  if (typeof showLocalTaskNotification === 'function') {
    const sid = sessionId || _params.get('id') || 'terminal';
    showLocalTaskNotification({
      sessionId: sid,
      type: kind,
      title: copy ? copy.notificationTitle(spec, sid) : `MultiCC #${sid}`,
      body: text,
      url: location.pathname + location.search,
    });
  }

  if (window.speechSynthesis) {
    const utterance = new SpeechSynthesisUtterance(text);
    utterance.lang = getLocale();
    utterance.rate = 1.1;
    utterance.volume = 0.8;
    window.speechSynthesis.speak(utterance);
  }
}

function notifyOnInput(data) {
  // User submitted input/response (Enter) → hide any pending notify toast.
  if (data.includes('\r') || data.includes('\n')) {
    dismissNotifyToast();
  }
}

/* ── WebSocket / PTY bridge (with auto-reconnect) ── */
let ws = null;
let _wsGen = 0;               // generation counter — stale onclose handlers become no-ops
let _reconnectTimer = null;
let _reconnectAttempt = 0;
let _sessionExited = false;

function scheduleReconnect() {
  if (_sessionExited || _reconnectTimer) return;
  const delay = Math.min(1000 * Math.pow(2, _reconnectAttempt), 30000);
  _reconnectAttempt++;
  setStatus('connecting', t('termReconnectingIn', { s: Math.ceil(delay / 1000) }));
  _reconnectTimer = setTimeout(() => {
    _reconnectTimer = null;
    connect();
  }, delay);
}

let _initialCwd = '';   // set by directory picker for new sessions
let _initialId  = '';   // custom session ID from directory picker

async function connect() {
  // 测试替身（attachTestSocket）挂着时不重连：夹具起的是静态站点，WS 升不了级，
  // 重连只会把替身顶掉——1 秒后所有断言的帧就静默丢了。
  if (ws && ws.__multiccTestSocket) return;

  // Cancel any pending reconnect
  if (_reconnectTimer) {
    clearTimeout(_reconnectTimer);
    _reconnectTimer = null;
  }

  if (ws && ws.readyState === WebSocket.OPEN) ws.close();

  const gen = ++_wsGen;
  _sessionExited = false;

  setStatus('connecting', t('connecting'));

  const proto = location.protocol === 'https:' ? 'wss:' : 'ws:';
  const cwdParam = _initialCwd ? `&cwd=${encodeURIComponent(_initialCwd)}` : '';
  const idParam  = _initialId  ? `&newid=${encodeURIComponent(_initialId)}` : '';
  let wsUrl = currentSessionId
    ? `${proto}//${location.host}/?id=${encodeURIComponent(currentSessionId)}`
    : `${proto}//${location.host}/?_=1${cwdParam}${idParam}`;
  _initialCwd = '';  // only used once
  _initialId  = '';
  try { wsUrl = await window.multiccWsUrl(wsUrl); }
  catch (_) { if (gen === _wsGen) scheduleReconnect(); return; }
  if (gen !== _wsGen) return;
  ws = new WebSocket(wsUrl);

  // ── Write batching: merge rapid output into single rAF-paced term.write() calls ──
  let _writeBuf = '';
  let _writeRaf = null;

  // ── Redraw blanking: hide terminal during TUI redraw, show when stable ──
  let _redrawTimer = null;
  let _redrawing = false;
  const _termWrap = document.getElementById('terminal-wrap');

  function startRedrawBlank() {
    _redrawing = true;
    _termWrap.style.visibility = 'hidden';
    // Show a simple loading indicator
    if (!document.getElementById('__redraw-mask')) {
      const mask = document.createElement('div');
      mask.id = '__redraw-mask';
      mask.style.cssText = 'position:absolute;inset:0;display:flex;align-items:center;justify-content:center;' +
        'background:#0d1117;color:#8b949e;font-size:14px;z-index:100;';
      mask.textContent = t('termRestoringSession');
      _termWrap.parentElement.style.position = 'relative';
      _termWrap.parentElement.appendChild(mask);
    }
  }

  function endRedrawBlank() {
    _redrawing = false;
    _termWrap.style.visibility = '';
    const mask = document.getElementById('__redraw-mask');
    if (mask) mask.remove();
    term.scrollToBottom();
    // Auto-focus mobile input to bring up keyboard
    if (_isMobile) {
      const mi = document.getElementById('mobile-input');
      if (mi) mi.focus();
    }
  }

  function resetRedrawTimer() {
    clearTimeout(_redrawTimer);
    // Wait for output to be quiet for 500ms before showing terminal
    _redrawTimer = setTimeout(() => { if (_redrawing) endRedrawBlank(); }, 500);
  }

  ws.onopen = () => {
    setStatus('connected', t('connected'));
    // Clear stale content before resize — the TUI redraw will repaint correctly
    term.clear();
    startRedrawBlank();
    // Reset last-sent dimensions so reconnect always triggers a resize message,
    // even if the terminal size hasn't changed since the previous connection.
    // This is required for the server's toggle-resize trick to force a TUI redraw.
    _lastSentCols = 0;
    _lastSentRows = 0;
    sendResize();
    // Safety: show terminal after 8s max even if output hasn't stopped
    setTimeout(() => { if (_redrawing) endRedrawBlank(); }, 8000);
    _notifyConnectedAt = Date.now();
    _reconnectAttempt = 0;
  };

  ws.onmessage = ({ data }) => {
    try {
      const msg = JSON.parse(data);
      if (!msg || typeof msg !== 'object') return;
      if (msg.type === 'session_id') {
        currentSessionId = msg.id;
        refreshNotifyPreference();
        updateSessionLabel(msg.id);
        updateTabIdentity(msg.id);
        // 新建的终端 URL 里没有 ?id，id 是这一帧才给的 —— 信息条也是到这一刻才有
        // 真东西可说，所以在这里刷（而不只在页面加载时刷）。
        loadTerminalContext();
        // Badge: indicate which CLI is running (Claude orange / Codex green)
        if (msg.cli) {
          const logo = document.querySelector('#header .logo');
          if (logo) logo.title = `CLI: ${msg.cli}`;
          let cliBadge = document.getElementById('cli-badge');
          if (!cliBadge) {
            cliBadge = document.createElement('span');
            cliBadge.id = 'cli-badge';
            cliBadge.style.cssText = 'font-size:10px;padding:2px 8px;border-radius:10px;font-weight:700;text-transform:uppercase;letter-spacing:0.5px;margin-left:6px;';
            const label = document.getElementById('status-label');
            if (label && label.parentNode) label.parentNode.insertBefore(cliBadge, label.nextSibling);
          }
          cliBadge.textContent = msg.cli;
          if (msg.cli === 'codex') {
            cliBadge.style.background = '#2ea04320';
            cliBadge.style.color = '#a5d6a7';
            cliBadge.style.border = '1px solid #2ea04340';
          } else {
            cliBadge.style.background = '#f7816620';
            cliBadge.style.color = '#f78166';
            cliBadge.style.border = '1px solid #f7816640';
          }
        }
        const _urlParams = new URLSearchParams(location.search);
        _urlParams.set('id', msg.id);
        const newUrl = `${location.pathname}?${_urlParams.toString()}`;
        if (location.search !== `?${_urlParams.toString()}`) {
          history.replaceState(null, '', newUrl);
        }
      } else if (msg.type === 'snapshot') {
        // 服务端在 attach 时补的「现在屏幕上是这样」（含 500 行回看）。先 reset 再写，
        // 所以重连/刷新是**替换**而不是追加 —— 否则刷新一次就多一份重复内容。
        _writeBuf = '';
        term.reset();
        term.write(msg.data, () => term.scrollToBottom());
      } else if (msg.type === 'output' || msg.type === 'error') {
        if (_redrawing) resetRedrawTimer();
        // Batch writes: accumulate data and flush via rAF to avoid flooding xterm.js
        _writeBuf += msg.data;
        if (!_writeRaf) {
          _writeRaf = requestAnimationFrame(() => {
            _writeRaf = null;
            const chunk = _writeBuf;
            _writeBuf = '';
            const wasAtBottom = isAtBottom();
            term.write(chunk, () => { if (wasAtBottom) term.scrollToBottom(); });
          });
        }
      } else if (msg.type === 'notify') {
        // Server-side aux-AI verdict (single judge): turn succeeded / waiting.
        // The frame carries the classify LETTER when there is one (B and W both
        // push type 'waiting'); the table owns the wording, so this page no
        // longer says '正在等待您的操作' where the chat bar says '等待你的操作'.
        const copy = outcomeCopy();
        const spec = msg.classifyState || msg.state;
        const isSucceeded = copy ? copy.notificationCopy(spec).type === 'succeeded' : msg.state !== 'waiting';
        const completionVoice = isSucceeded && typeof msg.voiceMessage === 'string'
          ? msg.voiceMessage.trim() : '';
        speakNotify(completionVoice || (copy ? copy.notificationVoice(spec) : '') || msg.message,
          spec);
      } else if (msg.type === 'exit') {
        term.write(msg.data);
        _sessionExited = true;
        setStatus('disconnected', t('termStatusSessionEnded'));
      } else if (msg.type === 'restart') {
        term.clear();
        term.write(`\x1b[33m${t('termTermRestarting')}\x1b[0m\r\n`);
        _wsGen++;          // invalidate onclose so it won't auto-reconnect
        _reconnectAttempt = 0;
        ws.close();
        setTimeout(() => connect(), 300);  // new session already ready on server
      } else if (msg.type === 'relocate') {
        term.clear();
        term.write(`\x1b[33m${t('termTermRelocating', { cwd: msg.cwd })}\x1b[0m\r\n`);
        filesBrowsePath = null; // reset so panel loads new cwd on next open/refresh
        // 换了目录，信息条上那个 cwd 立刻就是错的。先用帧里带的顶上；分支和「无
        // worktree」那类话是旧目录的事实，一律清掉等重连后整份刷 —— 猜不得。
        // 同目录切换器也是旧目录的事实：收成只剩自己，免得 ‹/› 跳进旧目录的终端。帧里的
        // gen 先加一：在途的旧刷新回来时不许再把旧目录画回去。
        _termCtxGen++;
        if (_termCtx && msg.cwd) {
          const self = _termCtx.siblings[_termCtx.index] || { id: currentSessionId, label: null, at: 0 };
          paintTermInfo({ ..._termCtx, cwd: msg.cwd, worktree: worktreeNameOf(msg.cwd), dirId: null,
            siblings: [self], index: 0,
            worktreeNote: null, branch: null, baseBranch: null, behind: 0, ahead: 0 });
        }
        _wsGen++;  // invalidate current onclose handler to prevent auto-reconnect
        ws.close();
        setTimeout(() => {
          connect();
          loadTerminalContext();
          // 服务端要等 worktree 搬完才改 dirId/分支，大仓库 800ms 常常不够：晚些再补一次。
          setTimeout(loadTerminalContext, 4000);
          if (filesPanelOpen) setTimeout(() => loadFiles(null), 1000);
        }, 800);
      } else if (msg.type === 'file_saved') {
        onFileSaved(msg);
      }
    } catch (e) {
      console.error('Parse error:', e);
    }
  };

  ws.onclose = () => {
    if (gen !== _wsGen) return;    // stale — connect() or relocate already called
    if (_sessionExited) {
      setStatus('disconnected', t('termStatusSessionEnded'));
    } else {
      setStatus('disconnected', t('disconnected'));
      scheduleReconnect();
    }
  };

  ws.onerror = () => {};  // onclose fires after onerror, reconnect handled there
}

// Immediately reconnect when page returns to foreground (mobile app switch)
document.addEventListener('visibilitychange', () => {
  if (document.visibilityState !== 'visible') return;
  // 挂着不动的这段时间里，目录/分支可能已经被别处动过了：信息条重读一次。放在
  // _sessionExited 那道早退之前 —— 会话结束了也不等于那条 cwd 说的是别的目录。
  loadTerminalContext();
  if (_sessionExited) return;
  if (ws && ws.readyState === WebSocket.OPEN) {
    // Connection is alive — force a resize to trigger tmux TUI redraw so the
    // user can see the current process state (waiting for input, completed, etc.)
    _lastSentCols = 0;
    _lastSentRows = 0;
    sendResize();
    return;
  }
  // Page came back to foreground with a dead connection — reconnect immediately
  if (_reconnectTimer) {
    clearTimeout(_reconnectTimer);
    _reconnectTimer = null;
  }
  _reconnectAttempt = 0;
  connect();
});

/* ── Restart session ── */
const restartBtn = document.getElementById('restart-btn');
if (restartBtn) {
  restartBtn.addEventListener('click', () => {
    if (!currentSessionId) return;
    // Double-click guard: disable button during restart
    restartBtn.disabled = true;
    setTimeout(() => { restartBtn.disabled = false; }, 3000);
    fetch(withToken(`/api/sessions/${currentSessionId}/restart`), { method: 'POST' })
      .then(r => r.json())
      .then(data => {
        if (data.error) {
          term.write(`\r\n\x1b[31m[Restart failed: ${data.error}]\x1b[0m\r\n`);
        }
        // Server sends 'restart' message via WebSocket, handled below
      })
      .catch(err => {
        term.write(`\r\n\x1b[31m[Restart failed: ${err.message}]\x1b[0m\r\n`);
      });
  });
}

const mergeBtn = document.getElementById('merge-btn');
if (mergeBtn) {
  mergeBtn.addEventListener('click', async () => {
    if (!currentSessionId) return;
    if (!confirm(t('mergeWorktreeConfirm'))) return;
    mergeBtn.disabled = true;
    term.write(`\r\n\x1b[36m${t('termTermMerging')}\x1b[0m\r\n`);
    try {
      const res = await fetch(withToken(`/api/sessions/${currentSessionId}/merge`), { method: 'POST' });
      const data = await res.json();
      if (res.ok) {
        term.write(data.merged
          ? `\x1b[32m${t('termTermMerged', { n: data.commits })}\x1b[0m\r\n`
          : `\x1b[32m[✓ ${data.message || t('termNoCommitsToMerge')}]\x1b[0m\r\n`);
      } else if (res.status === 409) {
        term.write(`\x1b[31m${t('termTermMergeConflict', { files: (data.conflicts || []).join(', ') })}\x1b[0m\r\n`);
      } else {
        term.write(`\x1b[31m${t('termTermMergeFailed', { msg: data.error || res.status })}\x1b[0m\r\n`);
      }
    } catch (err) {
      term.write(`\x1b[31m${t('termTermMergeRequestFailed', { msg: err.message })}\x1b[0m\r\n`);
    } finally {
      mergeBtn.disabled = false;
    }
  });
}

function sendResize() {
  if (ws && ws.readyState === WebSocket.OPEN) {
    ws.send(JSON.stringify({ type: 'resize', cols: term.cols, rows: term.rows }));
  }
}

/* ── Input: terminal → server ── */
term.onData((data) => {
  if (ws && ws.readyState === WebSocket.OPEN) {
    ws.send(JSON.stringify({ type: 'input', data }));
  }
  notifyOnInput(data);
});

/* ── Resize handling (mobile-aware) ── */
// Track last sent cols/rows to avoid no-op resizes
let _lastSentCols = 0;
let _lastSentRows = 0;
let _resizeTimer = null;

// On mobile, detect keyboard open/close via height change.
// Only send resize to server when width changes (orientation) or height changes significantly.
let _lastViewportWidth = window.innerWidth;
let _lastViewportHeight = window.innerHeight;

function handleResize() {
  fitAddon.fit();

  const cols = term.cols;
  const rows = term.rows;

  // Skip if dimensions haven't actually changed
  if (cols === _lastSentCols && rows === _lastSentRows) return;

  if (_isMobile) {
    const widthChanged = Math.abs(window.innerWidth - _lastViewportWidth) > 10;
    const heightDelta = window.innerHeight - _lastViewportHeight;

    // Keyboard open/close: width stays same, height shrinks/grows significantly
    // In this case, do NOT resize the tmux pane — just refit the local terminal
    if (!widthChanged && Math.abs(heightDelta) > 100) {
      // Keyboard event — skip tmux resize to avoid TUI redraw / jump
      _lastViewportHeight = window.innerHeight;
      return;
    }

    _lastViewportWidth = window.innerWidth;
    _lastViewportHeight = window.innerHeight;
  }

  _lastSentCols = cols;
  _lastSentRows = rows;
  sendResize();
}

const resizeObs = new ResizeObserver(() => {
  if (_resizeTimer) clearTimeout(_resizeTimer);
  // Debounce: 80ms on desktop, 300ms on mobile
  _resizeTimer = setTimeout(handleResize, _isMobile ? 300 : 80);
});
resizeObs.observe(document.getElementById('terminal-wrap'));

term.onResize(() => {
  // Only forward if dimensions genuinely changed (fitAddon already called)
  if (term.cols !== _lastSentCols || term.rows !== _lastSentRows) {
    _lastSentCols = term.cols;
    _lastSentRows = term.rows;
    sendResize();
  }
});

/* ── Start (moved to end of file, after all const declarations) ── */
// see bottom of file

/* ── Voice Input (Whisper STT via MediaRecorder) ── */
const micBtn    = document.getElementById('mic-btn');
const micStatus = document.getElementById('mic-status');
let mediaRecorder   = null;
let audioChunks     = [];
let isRecording     = false;
let recordingStream = null;

// Voice panel elements
const voicePanel   = document.getElementById('voice-panel');
const vpRaw        = document.getElementById('vp-raw');
const vpRefined    = document.getElementById('vp-refined');
const vpStatus     = document.getElementById('vp-status');
const vpUseRaw     = document.getElementById('vp-use-raw');
const vpUseRefined = document.getElementById('vp-use-refined');
const vpCancel     = document.getElementById('vp-cancel');

let _vpRefinedFinal = '';  // tracks last fully-streamed AI text

function closeVoicePanel() {
  voicePanel.classList.remove('open');
}

function sendVoiceText(text, raw, refined) {
  if (ws && ws.readyState === WebSocket.OPEN) {
    ws.send(JSON.stringify({ type: 'input', data: text }));
  }
  // Save feedback (server ignores if userFinal === refined)
  fetch(withToken(`/api/voice/feedback`), {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ raw, refined, userFinal: text }),
  }).catch(() => {});
  closeVoicePanel();
}

async function fetchRefined(raw) {
  console.log('[voice-client] fetchRefined called, raw length:', raw.length);
  vpStatus.textContent = t('termProcessing');
  vpRefined.value = '';
  vpRefined.placeholder = t('termAiProcessing');
  _vpRefinedFinal = '';
  const timingInfo = {};
  const vpTimingEl = document.getElementById('vp-timing');
  if (vpTimingEl) vpTimingEl.textContent = '';
  const controller = new AbortController();
  const timeoutId = setTimeout(() => {
    console.warn('[voice-client] AbortController timeout fired (75s)');
    controller.abort();
  }, 75000);
  try {
    const fetchStart = Date.now();
    console.log('[voice-client] Sending POST /api/voice/refine ...');
    const res = await fetch(withToken(`/api/voice/refine`), {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ raw }),
      signal: controller.signal,
    });
    console.log('[voice-client] Response received, status:', res.status, 'ok:', res.ok);
    const data = await res.json();
    if (!res.ok) throw new Error(data.error || data.text || `HTTP ${res.status}`);

    timingInfo.frontend_total = Date.now() - fetchStart;
    if (typeof data.ms === 'number') timingInfo.server_total = data.ms;
    vpRefined.value = data.ok && typeof data.text === 'string' ? data.text : '';
    _vpRefinedFinal = vpRefined.value;
    console.log('[voice-client] Timing info:', timingInfo);
    if (vpRefined.value.trim()) {
      vpStatus.textContent = t('termDoneCheck');
    } else if (!data.ok) {
      vpStatus.textContent = `⚠ ${data.text || t('termFailedShort')}`;
    } else {
      vpStatus.textContent = `⚠ ${t('termAiNoResult')}`;
    }
    vpRefined.placeholder = t('termAiEditableDone');
    if (vpTimingEl) {
      const labels = [];
      if (timingInfo.server_total != null) labels.push(t('termTimingServer', { s: (timingInfo.server_total / 1000).toFixed(1) }));
      if (timingInfo.frontend_total != null) labels.push(t('termTimingTotal', { s: (timingInfo.frontend_total / 1000).toFixed(1) }));
      vpTimingEl.textContent = labels.join(' | ');
    }
  } catch (e) {
    console.error('[voice-client] fetchRefined error:', e.name, e.message, e);
    if (e.name === 'AbortError') {
      vpStatus.textContent = `⚠ ${t('termTimeoutShort')}`;
    } else {
      vpStatus.textContent = `⚠ ${t('termFailedShort')}`;
    }
    vpRefined.placeholder = t('termAiEditableFailed');
  } finally {
    clearTimeout(timeoutId);
    console.log('[voice-client] fetchRefined finished. Final status:', vpStatus.textContent);
  }
}

function showVoicePanel(rawText) {
  vpRaw.value = rawText;
  vpRefined.value = '';
  vpRefined.placeholder = t('termClickRefineHint');
  vpStatus.textContent = '';
  _vpRefinedFinal = '';
  voicePanel.classList.add('open');
  // No longer auto-refine — user clicks the button when ready
}

vpUseRaw.addEventListener('click', () => {
  sendVoiceText(vpRaw.value, vpRaw.value, _vpRefinedFinal);
});

vpUseRefined.addEventListener('click', () => {
  // If AI hasn't been run yet, trigger it first
  if (!vpRefined.value.trim() && vpRaw.value.trim()) {
    fetchRefined(vpRaw.value);
    return;
  }
  sendVoiceText(vpRefined.value, vpRaw.value, _vpRefinedFinal);
});

vpCancel.addEventListener('click', closeVoicePanel);

voicePanel.addEventListener('click', (e) => {
  if (e.target === voicePanel) closeVoicePanel();
});

// ── Native bridge callbacks (Android WebView) ──
const _hasNativeBridge = !!(window.MultiCCBridge && window.MultiCCBridge.isAvailable());

let _bridgeRecTimeout = null;

// Called when Java confirms recording started
window.__multiccRecStarted = () => {
  console.log('[voice-bridge] recording started on native side');
};

// Called when recording file is ready — fetch it via localhost URL
window.__multiccRecReady = async () => {
  clearTimeout(_bridgeRecTimeout);
  isRecording = false;
  micBtn.classList.remove('active');
  micStatus.textContent = t('termRecognizing');
  try {
    const resp = await fetch('http://localhost/__recording');
    const blob = await resp.blob();
    if (blob.size > 0) {
      uploadAudioForSTT(blob);
    } else {
      micStatus.textContent = t('termRecordingEmpty');
      setTimeout(() => { micStatus.textContent = ''; }, 3000);
    }
  } catch (e) {
    console.error('[voice-bridge] fetch recording error:', e);
    micStatus.textContent = t('termGetRecordingFailed', { msg: e.message });
    setTimeout(() => { micStatus.textContent = ''; }, 4000);
  }
};

window.__multiccRecError = (msg) => {
  clearTimeout(_bridgeRecTimeout);
  isRecording = false;
  micBtn.classList.remove('active');
  micStatus.textContent = t('termRecordingError', { msg });
  console.error('[voice-bridge] error:', msg);
  setTimeout(() => { micStatus.textContent = ''; }, 4000);
};

function startRecording() {
  if (_hasNativeBridge) {
    window.MultiCCBridge.startRecording();
    isRecording = true;
    micBtn.classList.add('active');
    micStatus.textContent = t('termRecording');
    return;
  }

  // Browser recording via getUserMedia
  audioChunks = [];
  const mimeType = MediaRecorder.isTypeSupported('audio/webm;codecs=opus')
    ? 'audio/webm;codecs=opus'
    : MediaRecorder.isTypeSupported('audio/webm') ? 'audio/webm' : '';

  navigator.mediaDevices.getUserMedia({ audio: true }).then(stream => {
    recordingStream = stream;
    const options = mimeType ? { mimeType } : {};
    mediaRecorder = new MediaRecorder(stream, options);

    mediaRecorder.ondataavailable = (e) => {
      if (e.data.size > 0) audioChunks.push(e.data);
    };

    mediaRecorder.onstop = () => {
      if (recordingStream) {
        recordingStream.getTracks().forEach(t => t.stop());
        recordingStream = null;
      }
      const blob = new Blob(audioChunks, { type: mediaRecorder.mimeType || 'audio/webm' });
      audioChunks = [];
      if (blob.size > 0) {
        uploadAudioForSTT(blob);
      }
    };

    mediaRecorder.start();
    isRecording = true;
    micBtn.classList.add('active');
    micStatus.textContent = t('termRecording');
  }).catch(err => {
    console.error('[voice] getUserMedia error:', err);
    micStatus.textContent = t('termMicError', { msg: err.message });
    setTimeout(() => { micStatus.textContent = ''; }, 3000);
  });
}

function stopRecording() {
  if (_hasNativeBridge && isRecording) {
    micStatus.textContent = t('termProcessing');
    // Timeout: if Java callback never fires, reset state
    _bridgeRecTimeout = setTimeout(() => {
      if (isRecording) {
        isRecording = false;
        micBtn.classList.remove('active');
        micStatus.textContent = t('termRecordingTimeout');
        setTimeout(() => { micStatus.textContent = ''; }, 3000);
      }
    }, 15000);
    try { window.MultiCCBridge.stopRecording(); } catch (e) {
      clearTimeout(_bridgeRecTimeout);
      isRecording = false;
      micBtn.classList.remove('active');
      micStatus.textContent = t('termStopFailed', { msg: e.message });
      setTimeout(() => { micStatus.textContent = ''; }, 3000);
    }
    return;
  }
  if (mediaRecorder && mediaRecorder.state !== 'inactive') {
    mediaRecorder.stop();
  }
  isRecording = false;
  micBtn.classList.remove('active');
  micStatus.textContent = '';
}

async function uploadAudioForSTT(blob) {
  micBtn.classList.add('processing');
  micStatus.textContent = t('termRecognizing');
  try {
    const formData = new FormData();
    formData.append('file', blob, 'recording.webm');
    const res = await fetch(withToken(`/api/voice/stt`), { method: 'POST', body: formData });
    const data = await res.json();
    if (!res.ok) throw new Error(data.error || `HTTP ${res.status}`);
    micStatus.textContent = '';
    if (data.text && data.text.trim()) {
      showVoicePanel(data.text.trim());
    } else {
      micStatus.textContent = t('termNoSpeech');
      setTimeout(() => { micStatus.textContent = ''; }, 3000);
    }
  } catch (err) {
    console.error('[voice] STT upload error:', err);
    micStatus.textContent = t('termRecognitionFailed', { msg: err.message });
    setTimeout(() => { micStatus.textContent = ''; }, 4000);
  } finally {
    micBtn.classList.remove('processing');
  }
}

/* ── Streaming voice (real-time ASR: 边说边出字 + 停顿自动 refine) ──
 *
 * UX: no modal. A floating HUD (#voice-hud) sits above the input area and
 * updates live during streaming. Every VAD-closed segment (each pause) fires
 * an auto-refine that overwrites the previous one — so the user sees the
 * cleanest-so-far corrected text drift into place while they keep talking.
 *
 * State machine per session:
 *   raw     = last full transcript from onText(text, true|false)
 *   partial = interim delta (rendered greyed out; not sent to refine)
 *   final   = raw at last VAD segment close; refine input
 *   refined = last successful refine result; sent when user hits 发送
 *
 * Auto-refine is debounced 250ms after each `isFinal` so machine-gun VAD
 * segments (silence blips inside one thought) don't spam the backend, and
 * any in-flight refine is aborted when a new segment closes.
 */
let _asrCfg = null;          // d.asr from /api/settings/voice
let _voiceLang = 'zh';
let _voiceStream = null;
let _streamingActive = false;

// HUD elements
const vhHud       = document.getElementById('voice-hud');
const vhRawText   = document.getElementById('vh-raw-text');
const vhRefText   = document.getElementById('vh-refined-text');
const vhStatusEl  = document.getElementById('vh-status-text');
const vhCancelBtn = document.getElementById('vh-cancel');
const vhSendBtn   = document.getElementById('vh-send');

// Streaming session state (reset on each open)
let _hudRawFinal = '';       // committed transcript (from isFinal=true events)
let _hudRawPartial = '';     // interim hypothesis (rendered greyed-out)
let _hudRefined = '';        // last successful refine result
let _hudRefineAbort = null;  // AbortController for in-flight refine
let _hudRefineTimer = null;  // debounce timer between VAD close and refine start
let _hudRefineSeq = 0;       // guard for out-of-order refine responses

fetch(withToken('/api/settings/voice'))
  .then(r => r.json())
  .then(d => { _asrCfg = d.asr || null; _voiceLang = d.whisperLanguage || 'zh'; })
  .catch(() => {});

function streamingAvailable() {
  const s = _asrCfg && _asrCfg.status;
  return !!(s && (s.local?.ready || s.openai?.ready || s.volcano?.ready || s.funasr?.ready));
}

function _hudRenderRaw() {
  // Committed text in white, partial in grey-italic (via .vh-partial span).
  const committed = _hudRawFinal || '';
  const partial = _hudRawPartial || '';
  if (committed || partial) {
    vhRawText.innerHTML = '';
    if (committed) {
      vhRawText.appendChild(document.createTextNode(committed));
    }
    if (partial) {
      const s = document.createElement('span');
      s.className = 'vh-partial';
      s.textContent = (committed ? ' ' : '') + partial;
      vhRawText.appendChild(s);
    }
  } else {
    vhRawText.innerHTML = `<span class="vh-partial">${escapeHtml(t('termListening'))}</span>`;
  }
}

function _hudSetStatus(text, cls) {
  vhStatusEl.textContent = text;
  vhHud.classList.remove('refining', 'done');
  if (cls) vhHud.classList.add(cls);
}

function _hudReset() {
  _hudRawFinal = '';
  _hudRawPartial = '';
  _hudRefined = '';
  _hudRefineSeq++;                                    // invalidate any pending response
  if (_hudRefineAbort) { try { _hudRefineAbort.abort(); } catch (_) {} _hudRefineAbort = null; }
  if (_hudRefineTimer) { clearTimeout(_hudRefineTimer); _hudRefineTimer = null; }
  vhHud.classList.remove('has-refined', 'refining', 'done');
  vhRefText.textContent = '';
  _hudRenderRaw();
}

// Fire an AI refine on the committed transcript so far. Debounced 250ms after
// a VAD close so blip-segments coalesce; a fresh call aborts any in-flight
// refine so the user only ever sees the latest correction.
function _hudScheduleRefine() {
  if (_hudRefineTimer) { clearTimeout(_hudRefineTimer); _hudRefineTimer = null; }
  const raw = (_hudRawFinal || '').trim();
  if (!raw) return;
  _hudRefineTimer = setTimeout(() => {
    _hudRefineTimer = null;
    _hudRunRefine(raw);
  }, 250);
}

async function _hudRunRefine(raw) {
  if (_hudRefineAbort) { try { _hudRefineAbort.abort(); } catch (_) {} }
  const seq = ++_hudRefineSeq;
  const ctrl = new AbortController();
  _hudRefineAbort = ctrl;
  vhHud.classList.add('refining');
  try {
    const res = await fetch(withToken('/api/voice/refine'), {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ raw }),
      signal: ctrl.signal,
    });
    const data = await res.json();
    if (seq !== _hudRefineSeq) return;                // stale response, another refine already superseded
    if (data.ok && typeof data.text === 'string' && data.text.trim()) {
      _hudRefined = data.text.trim();
      vhRefText.textContent = _hudRefined;
      vhHud.classList.add('has-refined');
    }
  } catch (e) {
    if (e.name !== 'AbortError') console.warn('[voice-hud] refine failed:', e.message);
  } finally {
    if (_hudRefineAbort === ctrl) _hudRefineAbort = null;
    if (seq === _hudRefineSeq) vhHud.classList.remove('refining');
  }
}

async function startStreamingVoice() {
  const proto = location.protocol === 'https:' ? 'wss:' : 'ws:';
  let wsUrl;
  try { wsUrl = await window.multiccWsUrl(`${proto}//${location.host}/ws/voice`); }
  catch (_) { return; }

  _hudReset();
  vhHud.classList.add('open');
  _hudSetStatus(t('termListening'));
  micBtn.classList.add('active');
  _streamingActive = true;
  isRecording = true;

  _voiceStream = new VoiceStream({
    wsUrl,
    provider: 'auto',
    lang: _voiceLang,
    onText: (full, isFinal) => {
      // With the local SenseVoice+VAD backend, every emit is a segment final
      // (isFinal=true). Cloud providers still stream partials; treat them as
      // interim text until they promote to final.
      if (isFinal) {
        _hudRawFinal = full;
        _hudRawPartial = '';
        _hudRenderRaw();
        _hudScheduleRefine();
      } else {
        _hudRawPartial = full.startsWith(_hudRawFinal) ? full.slice(_hudRawFinal.length) : full;
        _hudRenderRaw();
      }
    },
    onDone: (finalText) => {
      // Server closed the ASR upstream. If any text landed, mark 完成; else 空.
      const text = (finalText || _hudRawFinal || '').trim();
      _streamingActive = false;
      isRecording = false;
      micBtn.classList.remove('active');
      if (text) _hudSetStatus(t('termRecognizedRefining'), 'done');
      else      _hudSetStatus(t('termNoSpeech'), 'done');
    },
    onError: (msg) => {
      _hudSetStatus('⚠ ' + msg, 'done');
      _streamingActive = false;
      isRecording = false;
      micBtn.classList.remove('active');
    },
  });
  _voiceStream.start().catch(err => {
    _hudSetStatus('⚠ ' + (err.message || t('termStartFailed')), 'done');
    _streamingActive = false;
    isRecording = false;
    micBtn.classList.remove('active');
  });
}

// Stop listening but keep the HUD visible so a late refine can still complete
// before the user hits 发送.
function stopStreamingVoice() {
  _hudSetStatus(t('termRecognizing'));
  micBtn.classList.remove('active');
  if (_voiceStream) { try { _voiceStream.stop(); } catch (_) {} }
  _streamingActive = false;
  isRecording = false;
}

// Commit whatever we have: prefer refined text, fall back to raw. Always give
// the pending refine one last flush chance for the last utterance.
async function commitStreamingVoice() {
  // stop the mic if still open, and wait a tick for any late final
  if (_voiceStream) { try { _voiceStream.stop(); } catch (_) {} }
  _streamingActive = false;
  isRecording = false;
  micBtn.classList.remove('active');
  _hudSetStatus(t('termRecognizing'));

  // Wait up to 800ms for the last VAD-closed segment to land after stop() —
  // SenseVoice needs ~100-200ms to decode the trailing chunk when the user
  // hits 发送 without finishing the pause.
  const rawBefore = _hudRawFinal;
  const t0 = Date.now();
  while (Date.now() - t0 < 800) {
    await new Promise(r => setTimeout(r, 80));
    if (_hudRawFinal !== rawBefore) break;             // last final landed
  }

  // Flush any debounced refine timer now, or wait for the in-flight refine.
  if (_hudRefineTimer) {
    clearTimeout(_hudRefineTimer); _hudRefineTimer = null;
    const raw = (_hudRawFinal || '').trim();
    if (raw) await _hudRunRefine(raw);
  } else if (_hudRefineAbort) {
    const waitStart = Date.now();
    while (_hudRefineAbort && Date.now() - waitStart < 3000) {
      await new Promise(r => setTimeout(r, 80));
    }
  }

  const text = (_hudRefined || _hudRawFinal || '').trim();
  const raw = (_hudRawFinal || '').trim();
  vhHud.classList.remove('open');
  if (!text) return;

  if (ws && ws.readyState === WebSocket.OPEN) {
    ws.send(JSON.stringify({ type: 'input', data: text }));
  }
  // Feedback (server ignores if userFinal === refined).
  fetch(withToken('/api/voice/feedback'), {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ raw, refined: _hudRefined, userFinal: text }),
  }).catch(() => {});
}

function cancelStreamingVoice() {
  if (_voiceStream) { try { _voiceStream.abort ? _voiceStream.abort() : _voiceStream.stop(); } catch (_) {} }
  _streamingActive = false;
  isRecording = false;
  micBtn.classList.remove('active');
  _hudReset();
  vhHud.classList.remove('open');
}

vhCancelBtn.addEventListener('click', cancelStreamingVoice);
vhSendBtn.addEventListener('click', () => { commitStreamingVoice(); });

const _canLegacyRecord = _hasNativeBridge || (typeof MediaRecorder !== 'undefined' && !!navigator.mediaDevices);
const _canStream = !!(navigator.mediaDevices && window.AudioWorkletNode && window.VoiceStream && !_hasNativeBridge);

// Diagnostic: put the resolved decision on the mic button title AND log to console
// so users hitting the wrong branch (e.g. cached-old-code, no worklet, http-only)
// can tell at a glance instead of guessing.
console.log('[voice] canStream=%s canLegacyRecord=%s hasNativeBridge=%s',
  _canStream, _canLegacyRecord, _hasNativeBridge);

if (!_canLegacyRecord && !_canStream) {
  micBtn.disabled = true;
  micBtn.title = t('termRecordUnsupported');
} else {
  micBtn.title = t('termVoiceInput');
  micBtn.onclick = () => {
    // Real-time streaming when a provider is configured; otherwise legacy upload.
    const useStream = _canStream && streamingAvailable();
    console.log('[voice] mic click: useStream=%s streamingActive=%s isRecording=%s',
      useStream, _streamingActive, isRecording);
    if (useStream) {
      if (_streamingActive) commitStreamingVoice();
      else startStreamingVoice();
      return;
    }
    if (isRecording) stopRecording();
    else startRecording();
  };
}

/* ── File Attachment ── */
const attachBtn  = document.getElementById('attach-btn');
const fileInput  = document.getElementById('file-input');
const attachArea = document.getElementById('attachments');

// tempId → chip element
const pendingChips = new Map();

attachBtn.onclick = () => fileInput.click();

fileInput.onchange = () => {
  const file = fileInput.files[0];
  if (!file) return;
  fileInput.value = '';
  uploadFile(file);
};

function onFileSaved({ tempId, path: filePath, name }) {
  const chip = pendingChips.get(tempId);
  if (chip) {
    chip.dataset.path = filePath;
    chip.classList.remove('pending');
    chip.title = t('termClickInsertPath', { path: filePath });
    pendingChips.delete(tempId);
  }
  // On mobile, also insert path into the input field so it's visible and ready to send
  if (_isMobile && filePath) {
    const mi = document.getElementById('mobile-input');
    if (mi) {
      mi.value = (mi.value ? mi.value + ' ' : '') + filePath;
      mi.focus();
    }
  }
}

function createChip(name, thumbUrl, filePath, fileMeta) {
  const chip = document.createElement('div');
  chip.className = 'attach-chip';
  if (filePath) { chip.dataset.path = filePath; chip.title = t('termClickInsertPath', { path: filePath }); }

  const openPreview = (e) => {
    e.stopPropagation();
    window.MultiCCAttachmentPreview?.open?.({
      file: fileMeta?.file || null,
      name,
      mime: fileMeta?.mime || '',
      size: fileMeta?.size,
      path: chip.dataset.path || '',
      url: thumbUrl || '',
      onRemove: () => chip.remove(),
    });
  };

  if (thumbUrl) {
    const img = document.createElement('img');
    img.src = thumbUrl;
    img.title = t('attachClickToPreview');
    img.style.cursor = 'zoom-in';
    img.onclick = openPreview;
    chip.appendChild(img);
  } else {
    const icon = document.createElement('span');
    icon.style.cssText = 'font-size:16px;width:22px;height:22px;display:flex;align-items:center;justify-content:center;flex-shrink:0;cursor:pointer;';
    icon.textContent = getFileIcon(name);
    icon.title = t('attachClickToPreview');
    icon.onclick = openPreview;
    chip.appendChild(icon);
  }

  const span = document.createElement('span');
  span.className   = 'chip-name';
  span.textContent = name;

  const rm = document.createElement('span');
  rm.className   = 'chip-remove';
  rm.textContent = '×';
  rm.title       = t('termRemove');
  rm.onclick = (e) => { e.stopPropagation(); chip.remove(); };

  chip.append(span, rm);

  // Click body → type path into terminal
  chip.onclick = (e) => {
    if (e.target === rm) return;
    if (!chip.dataset.path) { openPreview(e); return; }
    if (ws && ws.readyState === WebSocket.OPEN) {
      ws.send(JSON.stringify({ type: 'input', data: chip.dataset.path }));
    }
    term.focus();
  };

  attachArea.appendChild(chip);
  return chip;
}

/* visualViewport handler at top of file (fixMobileLayout) */

/* ── Mobile: tap terminal area to focus input bar ── */
document.getElementById('terminal-wrap').addEventListener('click', () => {
  const mobileInput = document.getElementById('mobile-input');
  if (mobileInput && getComputedStyle(document.getElementById('mobile-bar')).display !== 'none') {
    mobileInput.focus();
  }
}, { passive: true });

/* ── Mobile Input Bar ── */
const mobileInput = document.getElementById('mobile-input');
const mobileSend  = document.getElementById('mobile-send');
const mobileKeys  = document.getElementById('mobile-keys');

function sendToTerminal(text) {
  if (ws && ws.readyState === WebSocket.OPEN) {
    ws.send(JSON.stringify({ type: 'input', data: text }));
  }
}

/* 粘滞 Ctrl（Termux 惯例）：点亮后下一个键消耗它——键盘条上的方向/Home/End
   变成 Ctrl 组合序列（Ctrl+←→ 在 readline 里按词跳），输入框里敲的单个字母
   直接发 ^X 控制字符，不用再逐颗枚举 ^A/^E/^W… 组合键。 */
const CTRL_SEQ = {
  '\x1b[A': '\x1b[1;5A', '\x1b[B': '\x1b[1;5B',
  '\x1b[C': '\x1b[1;5C', '\x1b[D': '\x1b[1;5D',
  '\x1b[H': '\x1b[1;5H', '\x1b[F': '\x1b[1;5F',
};
let ctrlSticky = false;
function setCtrlSticky(on) {
  ctrlSticky = on;
  const btn = mobileKeys.querySelector('.mkey[data-role="ctrl"]');
  if (btn) btn.classList.toggle('armed', on);
}

mobileInput.addEventListener('keydown', (e) => {
  if (!ctrlSticky) return;
  if (e.key.length === 1 && /[a-z]/i.test(e.key)) {
    e.preventDefault();
    sendToTerminal(String.fromCharCode(e.key.toUpperCase().charCodeAt(0) & 0x1f));
    setCtrlSticky(false);
  }
});
// 输入框失焦就熄掉：粘滞是「下一个键」的一次性状态，不该跨焦点残留。
mobileInput.addEventListener('blur', () => setCtrlSticky(false));

/* 长按连发（Termux 行为）：按住方向/翻页/Home/End 约半秒后每 110ms 重复。
   repeatFired 让连发结束后的那次 click 不再多发一下（click 跟在 pointerup 后面）。 */
let repeatHold = null, repeatRun = null, repeatFired = false;
function stopKeyRepeat() {
  clearTimeout(repeatHold);
  clearInterval(repeatRun);
  repeatHold = repeatRun = null;
}
mobileKeys.addEventListener('pointerdown', (e) => {
  const btn = e.target.closest('.mkey');
  // data-repeat 是无值的标记属性，dataset 里是空字符串——判存在不能判真值。
  if (!btn || !('repeat' in btn.dataset) || !btn.dataset.seq) return;
  repeatFired = false;
  stopKeyRepeat();
  repeatHold = setTimeout(() => {
    repeatRun = setInterval(() => {
      repeatFired = true;
      sendToTerminal(btn.dataset.seq);
    }, 110);
  }, 420);
});
['pointerup', 'pointercancel'].forEach(ev =>
  mobileKeys.addEventListener(ev, stopKeyRepeat));
window.addEventListener('blur', stopKeyRepeat);

// Special key buttons
mobileKeys.addEventListener('click', (e) => {
  const btn = e.target.closest('.mkey');
  if (!btn) return;
  if (repeatFired) { repeatFired = false; return; }
  if (btn.dataset.role === 'ctrl') { setCtrlSticky(!ctrlSticky); return; }
  if (btn.dataset.role === 'macro-add') { openMacroDialog(); return; }
  if (btn.dataset.macroIndex !== undefined) {
    const macro = loadMacros()[+btn.dataset.macroIndex];
    if (macro) {
      setCtrlSticky(false); // 文本宏和粘滞修饰键没有合理的组合语义
      sendToTerminal(macro.text + (macro.enter === false ? '' : '\r'));
    }
    return;
  }
  let seq = btn.dataset.seq;
  if (!seq) return;
  if (ctrlSticky) {
    setCtrlSticky(false);
    if (CTRL_SEQ[seq]) seq = CTRL_SEQ[seq];
  }
  sendToTerminal(seq);
  // Brief visual feedback without stealing keyboard focus from input
});

/* ── 触控手势区（Termius 的 hold-and-drag 一族）：滑动发方向键，位移每满
   26px 发一颗，两轴各自计数（斜滑 = 交替两个方向）。距离自己算，不用
   e.movementX —— 合成事件（测试）和部分浏览器不保证它有值。 */
const gesturePad = document.getElementById('gesture-pad');
if (gesturePad) {
  const PAD_STEP = 26;
  let padActive = false, padX = 0, padY = 0, padLastX = 0, padLastY = 0;
  const padSend = seq => sendToTerminal(ctrlSticky && CTRL_SEQ[seq] ? (setCtrlSticky(false), CTRL_SEQ[seq]) : seq);
  gesturePad.addEventListener('pointerdown', e => {
    padActive = true; padX = 0; padY = 0;
    padLastX = e.clientX; padLastY = e.clientY;
    try { gesturePad.setPointerCapture(e.pointerId); } catch (_) {}
  });
  gesturePad.addEventListener('pointermove', e => {
    if (!padActive) return;
    padX += e.clientX - padLastX; padLastX = e.clientX;
    padY += e.clientY - padLastY; padLastY = e.clientY;
    while (padY <= -PAD_STEP) { padY += PAD_STEP; padSend('\x1b[A'); }
    while (padY >=  PAD_STEP) { padY -= PAD_STEP; padSend('\x1b[B'); }
    while (padX <= -PAD_STEP) { padX += PAD_STEP; padSend('\x1b[D'); }
    while (padX >=  PAD_STEP) { padX -= PAD_STEP; padSend('\x1b[C'); }
  });
  // 抬手/取消清零余量：下一段滑动不继承上一段的零头方向。
  ['pointerup', 'pointercancel'].forEach(ev =>
    gesturePad.addEventListener(ev, () => { padActive = false; padX = 0; padY = 0; }));
}

/* ── 自定义按键：localStorage（`multicc:terminal-macros`），App 端同款存
   SharedPreferences——两端各存各的，不上服务器。坏数据收敛在读取侧。 */
const MACRO_KEY = 'multicc:terminal-macros';
const MACRO_MAX = 12;
const macroModal   = document.getElementById('macro-modal');
const macroList    = document.getElementById('macro-list');
const macroLabel   = document.getElementById('macro-label');
const macroText    = document.getElementById('macro-text');
const macroEnter   = document.getElementById('macro-enter');
const macroAddBtn  = document.getElementById('macro-add');
const macroClose   = document.getElementById('macro-close');
const macroKeysHost = document.getElementById('macro-keys');

function loadMacros() {
  try {
    const list = JSON.parse(localStorage.getItem(MACRO_KEY) || '[]');
    if (!Array.isArray(list)) return [];
    return list.filter(m => m && typeof m.label === 'string' && typeof m.text === 'string'
      && m.label.trim() && m.text).slice(0, MACRO_MAX);
  } catch (_) { return []; }
}

function saveMacros(list) {
  try { localStorage.setItem(MACRO_KEY, JSON.stringify(list.slice(0, MACRO_MAX))); } catch (_) {}
  renderMacroKeys();
}

function renderMacroKeys() {
  if (!macroKeysHost) return;
  macroKeysHost.textContent = '';
  loadMacros().forEach((macro, i) => {
    const btn = document.createElement('button');
    btn.className = 'mkey';
    btn.dataset.macroIndex = i;
    btn.textContent = macro.label;
    btn.title = macro.text;
    macroKeysHost.appendChild(btn);
  });
}

function renderMacroList() {
  if (!macroList) return;
  macroList.textContent = '';
  loadMacros().forEach((macro, i) => {
    const row = document.createElement('div');
    row.style.cssText = 'display:flex; align-items:center; gap:8px; padding:4px 0;';
    const label = document.createElement('span');
    label.style.cssText = 'font-size:12px; color:#c9d1d9; font-family:monospace; overflow:hidden; text-overflow:ellipsis; white-space:nowrap;';
    label.textContent = `${macro.label}  →  ${macro.text}`;
    const del = document.createElement('button');
    del.textContent = '✕';
    del.style.cssText = 'flex-shrink:0; background:none; border:none; color:#8b949e; cursor:pointer; font-size:12px; padding:4px;';
    del.addEventListener('click', () => {
      const list = loadMacros();
      list.splice(i, 1);
      saveMacros(list);
      renderMacroList();
    });
    row.append(label, del);
    macroList.appendChild(row);
  });
}

function openMacroDialog() {
  if (!macroModal) return;
  renderMacroList();
  macroModal.style.display = 'flex';
}

if (macroAddBtn) macroAddBtn.addEventListener('click', () => {
  const label = macroLabel.value.trim();
  const text = macroText.value;
  if (!label || !text) return;
  const list = loadMacros();
  if (list.length >= MACRO_MAX) return;
  list.push({ label, text, enter: macroEnter.checked });
  saveMacros(list);
  renderMacroList();
  macroLabel.value = '';
  macroText.value = '';
});
if (macroClose) macroClose.addEventListener('click', () => { macroModal.style.display = 'none'; });
if (macroModal) macroModal.addEventListener('click', e => {
  if (e.target === macroModal) macroModal.style.display = 'none';
});
renderMacroKeys();

// Collect attached file paths and clear chips
function collectAttachments() {
  const chips = attachArea.querySelectorAll('.attach-chip[data-path]');
  const paths = [];
  chips.forEach(chip => {
    if (chip.dataset.path) paths.push(chip.dataset.path);
    chip.remove();
  });
  return paths;
}

function mobileSendAll() {
  let text = mobileInput.value;
  const paths = collectAttachments();
  if (paths.length) {
    text = (text ? text + ' ' : '') + paths.join(' ');
  }
  // Always send — empty text = bare Enter (confirms selections, default options, etc.)
  mobileInput.value = '';
  sendToTerminal(text + '\r');
  mobileInput.focus();
}

// Send button
mobileSend.addEventListener('click', mobileSendAll);

// Enter key on mobile input → send
mobileInput.addEventListener('keydown', (e) => {
  if (e.key === 'Enter') {
    e.preventDefault();
    mobileSendAll();
  }
});

/* ── Relocate Directory Dialog ── */
const saveCwdBtn       = document.getElementById('save-cwd-btn');
const relocateModal    = document.getElementById('relocate-modal');
const relocateCurrent  = document.getElementById('relocate-current');
const relocateInput    = document.getElementById('relocate-input');
const relocateCancel   = document.getElementById('relocate-cancel');
const relocateConfirm  = document.getElementById('relocate-confirm');
const relocateError    = document.getElementById('relocate-error');

async function openRelocateDialog() {
  if (!currentSessionId) return;
  relocateError.style.display = 'none';
  relocateCurrent.textContent = t('termFetching');
  relocateInput.value = '';
  relocateModal.style.display = 'flex';
  try {
    const res = await fetch(withToken(`/api/sessions/${currentSessionId}`));
    const s = await res.json();
    const cwd = s.cwd || '';
    relocateCurrent.textContent = cwd || t('termUnknown');
    relocateInput.value = cwd;
  } catch (_) {
    relocateCurrent.textContent = t('termFetchFailedShort');
  }
  relocateInput.focus();
  relocateInput.select();
}

saveCwdBtn.addEventListener('click', openRelocateDialog);

relocateCancel.addEventListener('click', () => {
  relocateModal.style.display = 'none';
});

relocateModal.addEventListener('click', (e) => {
  if (e.target === relocateModal) relocateModal.style.display = 'none';
});

relocateInput.addEventListener('keydown', (e) => {
  if (e.key === 'Enter') relocateConfirm.click();
  if (e.key === 'Escape') relocateCancel.click();
});

relocateConfirm.addEventListener('click', async () => {
  const newCwd = relocateInput.value.trim();
  if (!newCwd) {
    relocateError.textContent = t('termEnterWorkspacePath');
    relocateError.style.display = 'block';
    return;
  }
  relocateConfirm.disabled = true;
  relocateConfirm.textContent = t('termSwitching');
  relocateError.style.display = 'none';
  try {
    const res = await fetch(withToken(`/api/sessions/${currentSessionId}/relocate`), {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ cwd: newCwd }),
    });
    const data = await res.json();
    if (!res.ok) throw new Error(data.error || t('termSwitchFailed'));
    relocateModal.style.display = 'none';
    // Server sends a 'relocate' WS message which triggers clear + reconnect
  } catch (e) {
    relocateError.textContent = e.message;
    relocateError.style.display = 'block';
  } finally {
    relocateConfirm.disabled = false;
    relocateConfirm.textContent = t('termSwitchWorkspace');
  }
});

/* ── File Browser Panel ── */
const filesPanel      = document.getElementById('files-panel');
const filesList       = document.getElementById('files-list');
const filesPanelPath  = document.getElementById('files-panel-path');
const filesError      = document.getElementById('files-error');
const filesBtn        = document.getElementById('files-btn');
const filesRefreshBtn = document.getElementById('files-refresh-btn');
const filesCloseBtn   = document.getElementById('files-close-btn');

let filesBrowsePath = null;   // current directory shown in panel
let filesPanelOpen  = false;

// File types that browsers can display inline
const INLINE_EXTS = new Set([
  'jpg','jpeg','png','gif','webp','svg','bmp','ico',
  'pdf',
  'txt','md','log','json','yaml','yml','toml','ini','conf',
  'js','ts','jsx','tsx','mjs','cjs',
  'html','htm','xml','css','scss','less',
  'sh','bash','zsh','fish','py','rb','go','rs','java','c','cpp','h','cs',
  'mp4','webm',
  'mp3','wav','ogg','flac',
]);

function fileExt(name) {
  const dot = name.lastIndexOf('.');
  return dot >= 0 ? name.slice(dot + 1).toLowerCase() : '';
}

async function loadFiles(dirPath) {
  filesError.style.display = 'none';
  filesList.innerHTML = `<div style="padding:16px 12px; font-size:12px; color:#6e7681;">${escapeHtml(t('loading'))}</div>`;

  const params = new URLSearchParams();
  if (dirPath) {
    params.set('path', dirPath);
  } else if (currentSessionId) {
    params.set('session', currentSessionId);
  }

  try {
    const res  = await fetch(withToken(`/api/files?${params}`));
    const data = await res.json();
    if (!res.ok) throw new Error(data.error || t('termLoadFailedShort'));

    filesBrowsePath = data.path;
    filesPanelPath.textContent = data.path;
    renderFiles(data);
  } catch (e) {
    filesError.textContent = e.message;
    filesError.style.display = 'block';
    filesList.innerHTML = '';
  }
}

function renderFiles({ path: dir, parent, files }) {
  filesList.innerHTML = '';

  // ".." entry
  if (parent) {
    const item = makeFileItem('..', true, null, null, () => loadFiles(parent));
    item.classList.add('is-up');
    filesList.appendChild(item);
  }

  if (files.length === 0) {
    filesList.innerHTML += `<div style="padding:16px 12px; font-size:12px; color:#6e7681;">${escapeHtml(t('termWorkspaceEmpty'))}</div>`;
    return;
  }

  for (const f of files) {
    const onDirClick = f.isDir ? () => loadFiles(f.path) : null;
    filesList.appendChild(makeFileItem(f.name, f.isDir, f.path, f.size, onDirClick));
  }
}

function makeFileItem(name, isDir, fullPath, size, onDirClick) {
  const item = document.createElement('div');
  item.className = 'file-item' + (isDir ? ' is-dir' : '');

  const icon = document.createElement('span');
  icon.className = 'fi-icon';
  icon.textContent = isDir ? '📁' : getFileIcon(name);

  const nameEl = document.createElement('span');
  nameEl.className = 'fi-name';
  nameEl.textContent = name;
  if (onDirClick) nameEl.addEventListener('click', onDirClick);

  item.append(icon, nameEl);

  if (!isDir && fullPath) {
    const sizeEl = document.createElement('span');
    sizeEl.className = 'fi-size';
    sizeEl.textContent = FMT.formatBytes(size, { placeholder: '' });

    const actions = document.createElement('div');
    actions.className = 'fi-actions';

    const downloadBtn = document.createElement('a');
    downloadBtn.className = 'fi-action-btn';
    downloadBtn.title = t('termDownload');
    downloadBtn.textContent = '↓';
    downloadBtn.href = withToken(`/api/download?path=${encodeURIComponent(fullPath)}`);
    downloadBtn.download = name;

    actions.appendChild(downloadBtn);

    if (INLINE_EXTS.has(fileExt(name))) {
      const viewBtn = document.createElement('a');
      viewBtn.className = 'fi-action-btn';
      viewBtn.title = t('termOpenInBrowser');
      viewBtn.textContent = '👁';
      viewBtn.href = withToken(`/api/download?path=${encodeURIComponent(fullPath)}&inline=1`);
      viewBtn.target = '_blank';
      viewBtn.rel = 'noopener';
      actions.appendChild(viewBtn);
    }

    item.append(sizeEl, actions);
  }

  return item;
}

function getFileIcon(name) {
  const ext = fileExt(name);
  const imgExts = new Set(['jpg','jpeg','png','gif','webp','svg','bmp','ico']);
  const videoExts = new Set(['mp4','webm','mov','avi']);
  const audioExts = new Set(['mp3','wav','ogg','flac','m4a']);
  const codeExts = new Set(['js','ts','jsx','tsx','py','go','rs','java','c','cpp','h','cs','sh','bash','rb','php']);
  const docExts = new Set(['pdf','doc','docx']);
  const archiveExts = new Set(['zip','tar','gz','7z','rar','bz2']);
  if (imgExts.has(ext)) return '🖼️';
  if (videoExts.has(ext)) return '🎬';
  if (audioExts.has(ext)) return '🎵';
  if (ext === 'pdf') return '📕';
  if (codeExts.has(ext)) return '📝';
  if (docExts.has(ext)) return '📄';
  if (archiveExts.has(ext)) return '📦';
  if (ext === 'json' || ext === 'yaml' || ext === 'yml') return '📋';
  return '📄';
}

function openFilesPanel() {
  filesPanelOpen = true;
  filesPanel.classList.add('open');
  filesBtn.style.background = '#1f6feb';
  filesBtn.style.borderColor = '#58a6ff';
  loadFiles(filesBrowsePath);
}

function closeFilesPanel() {
  filesPanelOpen = false;
  filesPanel.classList.remove('open');
  filesBtn.style.background = '';
  filesBtn.style.borderColor = '';
}

filesBtn.addEventListener('click', () => {
  if (filesPanelOpen) closeFilesPanel(); else openFilesPanel();
});

filesRefreshBtn.addEventListener('click', () => loadFiles(filesBrowsePath));
filesCloseBtn.addEventListener('click', closeFilesPanel);

/* ── Drag-and-drop files onto the toolbar ── */
document.getElementById('input-toolbar').addEventListener('dragover', (e) => {
  e.preventDefault();
  e.dataTransfer.dropEffect = 'copy';
});

document.getElementById('input-toolbar').addEventListener('drop', (e) => {
  e.preventDefault();
  for (const file of e.dataTransfer.files) {
    uploadFile(file);
  }
});

/* ── Paste from clipboard (images + files) ── */
document.addEventListener('paste', (e) => {
  const items = e.clipboardData && e.clipboardData.items;
  if (!items) return;
  for (const item of items) {
    if (item.kind === 'file') {
      e.preventDefault();
      const file = item.getAsFile();
      if (file) uploadFile(file);
      return;
    }
  }
});

/* ── Shared file upload helper ── */
const MAX_UPLOAD_SIZE = 25 * 1024 * 1024; // 25 MB

function uploadFile(file) {
  if (file.size > MAX_UPLOAD_SIZE) {
    // 这句以前是中文字面量（英文页面上弹中文）。数字和单位都由词条排：FMT 递进去的
    // 已经是「26.3 MB」这种带单位的串，上限也从 MAX_UPLOAD_SIZE 现算，别再写死 25 MB。
    alert(t('termFileTooLarge', {
      size: FMT.formatBytes(file.size, { maxUnit: 'MB' }),
      limit: FMT.formatBytes(MAX_UPLOAD_SIZE, { maxUnit: 'MB', unitDecimals: { MB: 0 } }),
    }));
    return;
  }
  const reader = new FileReader();
  const name = file.name || `upload_${Date.now()}`;
  const isImage = window.MultiCCUserMessageMedia
    ? window.MultiCCUserMessageMedia.isImageAttachmentPath(name, file.type)
    : file.type.startsWith('image/');
  reader.onload = (ev) => {
    const dataUrl = ev.target.result;
    const base64  = dataUrl.split(',')[1];
    const tempId  = `up_${Date.now()}_${Math.random().toString(36).slice(2)}`;
    const chip = createChip(name, isImage ? dataUrl : null, null, { file, mime: file.type || '', size: file.size });
    chip.classList.add('pending');
    pendingChips.set(tempId, chip);
    if (ws && ws.readyState === WebSocket.OPEN) {
      ws.send(JSON.stringify({ type: 'upload', tempId, name, mime: file.type, data: base64 }));
    }
  };
  reader.readAsDataURL(file);
}

/* ── Initial Directory Picker (for new sessions) ── */
const initCwdModal   = document.getElementById('init-cwd-modal');
const initCwdInput   = document.getElementById('init-cwd-input');
const initCwdBrowser = document.getElementById('init-cwd-browser');
const initCwdError   = document.getElementById('init-cwd-error');
const initCwdConfirm = document.getElementById('init-cwd-confirm');
const initCwdSkip    = document.getElementById('init-cwd-skip');

const initSessionId  = document.getElementById('init-session-id');
let _initBrowsePath  = '';  // current browse path in the picker
let _initAllDirs     = []; // full directory list for filtering
let _initParent      = ''; // parent path for ".." entry

function showInitCwdPicker() {
  setStatus('disconnected', t('termPickWorkspace'));
  if (!initCwdModal) { console.error('[multicc] init-cwd-modal not found'); connect(); return; }
  // Show modal FIRST, before anything that might throw
  initCwdModal.style.display = 'flex';
  try {
    if (initCwdInput) { initCwdInput.value = '~'; initCwdInput.focus(); initCwdInput.select(); }
    if (initCwdError) initCwdError.style.display = 'none';
    loadInitDirs('~');
  } catch (e) {
    console.error('[multicc] showInitCwdPicker error:', e);
  }
}

async function loadInitDirs(dirPath, updateInput = true) {
  try {
    const res = await fetch(withToken(`/api/files?path=${encodeURIComponent(dirPath)}`));
    const data = await res.json();
    if (!res.ok) throw new Error(data.error || t('termLoadFailedShort'));
    _initBrowsePath = data.path;
    _initParent = data.parent || '';
    _initAllDirs = data.files.filter(f => f.isDir);
    if (updateInput) initCwdInput.value = data.path;
    renderInitDirs(_initAllDirs);
  } catch (e) {
    initCwdBrowser.innerHTML = `<div style="padding:12px;font-size:12px;color:#f85149;">${e.message}</div>`;
  }
}

function renderInitDirs(dirs) {
  let html = '';
  if (_initParent) {
    html += `<div class="file-item is-up" data-path="${_initParent}" style="cursor:pointer;padding:5px 12px;display:flex;align-items:center;gap:8px;border-bottom:1px solid #21262d;">
      <span style="font-size:14px;width:18px;text-align:center;">📁</span>
      <span style="font-size:12px;color:#8b949e;flex:1;">..</span>
    </div>`;
  }
  for (const d of dirs) {
    html += `<div class="file-item" data-path="${d.path}" style="cursor:pointer;padding:5px 12px;display:flex;align-items:center;gap:8px;">
      <span style="font-size:14px;width:18px;text-align:center;">📁</span>
      <span style="font-size:12px;color:#79c0ff;flex:1;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;">${d.name}</span>
    </div>`;
  }
  if (!dirs.length && !_initParent) html = `<div style="padding:12px;font-size:12px;color:#8b949e;">${escapeHtml(t('termNoMatchingWorkspace'))}</div>`;
  initCwdBrowser.innerHTML = html;
  initCwdBrowser.querySelectorAll('.file-item').forEach(el => {
    el.addEventListener('click', () => loadInitDirs(el.dataset.path));
    el.addEventListener('mouseenter', () => { el.style.background = '#21262d'; });
    el.addEventListener('mouseleave', () => { el.style.background = ''; });
  });
}

initCwdInput.addEventListener('keydown', (e) => {
  if (e.key === 'Enter') {
    const val = initCwdInput.value.trim();
    if (val) loadInitDirs(val);
  }
});

initCwdInput.addEventListener('input', () => {
  const val = initCwdInput.value;
  // If user typed a path separator at the end, navigate into that directory
  if (val.endsWith('/')) {
    loadInitDirs(val, false);
    return;
  }
  // Extract the typed portion after the last /
  const lastSlash = val.lastIndexOf('/');
  const basePath = val.slice(0, lastSlash + 1);
  const filter = val.slice(lastSlash + 1).toLowerCase();

  // If user changed the base path (not just filtering), load that directory
  if (basePath && basePath !== _initBrowsePath && basePath !== _initBrowsePath + '/') {
    loadInitDirs(basePath, false);
    return;
  }
  // Filter current directory listing by typed text
  if (!filter) {
    renderInitDirs(_initAllDirs);
  } else {
    renderInitDirs(_initAllDirs.filter(d => d.name.toLowerCase().includes(filter)));
  }
});

initCwdConfirm.addEventListener('click', () => {
  const cwd = initCwdInput.value.trim() || '~';
  _initialCwd = cwd;
  _initialId = (initSessionId && initSessionId.value.trim()) || '';
  initCwdModal.style.display = 'none';
  connect();
});

initCwdSkip.addEventListener('click', () => {
  initCwdModal.style.display = 'none';
  connect();
});

/* ── 对外契约 ──
   终端页没有模块系统，CDP 测试要能驱动它（喂一条服务端消息、量字号、开查找），
   所以这里显式暴露一层最小 API —— 与 Air 侧的 window.MultiCCAirXxx 同一个办法，
   不是给生产代码用的后门。 */
window.MultiCCTerminal = Object.freeze({
  terminal: term,
  search: searchAddon,
  // 测试用：喂一条服务端消息 = 走真正的 ws.onmessage（不复制一份解析/渲染逻辑）。
  applyServerMessage: msg => { if (typeof ws?.onmessage === 'function') ws.onmessage({ data: JSON.stringify(msg) }); },
  // 测试用：替身 socket —— 抓键盘条/输入框发出的 input 帧（夹具里 WS 升不了级）。
  attachTestSocket: fake => { fake.__multiccTestSocket = true; ws = fake; },
  openFind,
  closeFind,
  findVisible: () => !findBar.hidden,
  findQuery: () => findInput.value,
  findCount: () => findCount.textContent,
  fontPx: () => fontSize,
  setFontPx: applyFontSize,
  isMac: IS_MAC,
  // 信息条 / 同目录切换：读的是上屏那一份事实；切换只暴露「会去哪一条」这个纯函数
  // —— 真的跳页会把测试自己这一页换掉，所以跳转留在 onclick 上。
  termContext: () => _termCtx,
  infoBarVisible: () => !!infoBar && !infoBar.hidden,
  switcherVisible: () => !!switchBox && !switchBox.hidden,
  siblingIds: () => (_termCtx ? _termCtx.siblings.map(entry => entry.id) : []),
  siblingIndex: () => (_termCtx ? _termCtx.index : -1),
  siblingTarget,
  loadTerminalContext,
  // 移动端键盘条的扩展件：触控板/自定义按键的真交互在 DOM 事件上，测试用
  // 这两个钩子驱动（喂 localStorage、看弹窗），发送帧照旧走 attachTestSocket 抓。
  refreshMacros: renderMacroKeys,
  macroDialogVisible: () => !!macroModal && macroModal.style.display !== 'none',
  loadMacros,
  constants: Object.freeze({ FONT_MIN, FONT_MAX, FONT_KEY }),
});

/* ── Start ── */
// If this is a new session (no id in URL), show directory picker first
if (currentSessionId) {
  connect();
  loadTerminalContext();   // 信息条：与 socket 无关，各自去拿各自的事实
} else {
  showInitCwdPicker();
}

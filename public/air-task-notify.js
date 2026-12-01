/* Task-completion "unseen" notifier for the Air page.
 *
 * One trigger source, three consumers — the same taskCompleted/taskOpened events
 * drive a sidebar mark, a voice nudge, and a floating completion prompt, so the
 * reminder only ever lives in one place (see chat-notifications.js for the same
 * idea on the standalone chat page).
 *
 *   the server marks a task (task.attention in /api/air) when its run moves into
 *   completed / error / waiting, and clears it when anyone opens the task —
 *   from any Air tab, PWA window or the App (see src/task-board/attention.js)
 *        └─► ① sidebar row gets `.unseen` while the snapshot carries the mark
 *        └─► ② sound for marks newer than the ones already rung: 提醒开关开着才有
 *              铃声；朗读「任务…已完成」按统一的三档（shared/notify-prefs.js：
 *              off 不念 / away 只在人不在时念 / always 总是念；away 是这之前的
 *              默认行为 —— 人不在的判定见 shared/user-presence.js）
 *        └─► ③ floating reminder deck, one card per task ([打开][✕]);
 *              several stack up and fan out on click (air-notify-deck.js)
 *   user opens the task (here, or anywhere else)
 *        └─► ① `.unseen` cleared  ② pending/ongoing voice cancelled  ③ its card leaves
 *
 * Whether a task is unseen is never decided here: ① and ③ are both a mirror of
 * the snapshot's marks, so a task opened anywhere clears its row and its card.
 * What this page does keep is what it has already RUNG (a watermark on the
 * server's attention.at, shared by every tab through localStorage), so a
 * reload, a second tab or a tab that slept in the background never rings twice
 * for a result that was already announced.
 *
 * Sound edge cases (the ones that used to read as contradictions):
 *   - several tasks finish in one poll, or within the cooldown → ONE ding and
 *     one sentence naming the most important task (+「另有 N 个」), never a
 *     burst, and never a silently swallowed second completion;
 *   - a task opened before its deferred announcement plays is dropped from it;
 *   - two Air tabs/PWA windows poll the same new mark → only one of them makes
 *     a sound; each shows its own card (the card is not a sound: it follows the
 *     mark, so a tab opened later still shows what the row already shows);
 *   - coming back to a hidden tab cancels narration still queued from while it
 *     was hidden (it would describe something already on screen);
 *   - the open task is never announced here: its chat frame owns that sound.
 *
 * ✕ / 全部消除 on the deck writes a per-task dismissed watermark ({ at, kind })
 * to localStorage (LS_DISMISSED) using the server's own attention.at (never the
 * local clock):
 *   - every other open Air tab receives the `storage` event (plus a visibility
 *     and snapshot re-check) and drops that exact card immediately;
 *   - reloads and newly opened tabs skip already-dismissed marks while still
 *     showing pending marks that were never dismissed;
 *   - when the same task later produces a newer attention mark (higher `at`, or
 *     same-ms different `kind`), it rises above the watermark and pops up again
 *     — dismissing an earlier alert never swallows a follow-up alert on the
 *     same task, even when two tabs race across polls.
 *   - the sidebar row stays marked until the task is actually opened.
 *
 * Kept a classic script (no module dep) so air.js can construct it before the
 * first snapshot and hand over the handful of callbacks it needs.
 */
(function installAirTaskNotify(root) {
  'use strict';

  // Completion = a human/lifecycle "done" or a successful turn outcome. Errors
  // get their own attention tone (red) instead of being silently skipped — a
  // failed run the user hasn't looked at is at least as much "come see this"
  // as a success. Cancellations and archives are deliberately excluded.
  // `waiting` (a question for the user) is announced too: the open task's chat
  // frame already dings for it, and a question in a task you are NOT looking at
  // is the one you are least likely to notice.
  const COMPLETED = new Set(['done', 'succeeded']);
  const ERROR = new Set(['error']);
  const WAITING = new Set(['waiting']);
  const KINDS = new Set(['completed', 'error', 'waiting']);
  function attentionKind(status) {
    const key = String(status || '');
    if (COMPLETED.has(key)) return 'completed';
    if (ERROR.has(key)) return 'error';
    if (WAITING.has(key)) return 'waiting';
    return null;
  }
  // Which of several simultaneous outcomes the one sentence is about.
  const KIND_PRIORITY = { error: 4, waiting: 3, interact: 2, completed: 1 };

  // 与对话内状态栏（chat-live-ui.js renderAuxClassify）及 Air 任务行共用
  // status-presentation.js 的 succeededSubLabel / succeededGoalTone 口径：
  // 同一条 `completed`（runState=succeeded）细分成达成目标 / 需要交互 / 执行成功，
  // 任务板人工标记 done 保持「任务已完成」。
  function resolveOutcome(task, kind, statusOf, statusPresentation) {
    if (kind === 'error') {
      return { variant: 'error', titleKey: 'floatTitleError', bodyKey: 'errored', spokenKey: 'spokenErrored', priority: KIND_PRIORITY.error };
    }
    if (kind === 'waiting') {
      return { variant: 'waiting', titleKey: 'floatTitleWaiting', bodyKey: 'waiting', spokenKey: 'spokenWaiting', priority: KIND_PRIORITY.waiting };
    }
    const rawStatus = typeof statusOf === 'function' ? statusOf(task) : (task?.runState || task?.status);
    const status = String(rawStatus || '').trim().toLowerCase();
    if (status === 'succeeded') {
      const goal = String(task?.goalState || '').trim().toLowerCase();
      const tone = statusPresentation?.succeededGoalTone?.('succeeded', task?.goalState)
        ?? (goal === 'achieved' ? '' : goal === 'interact' ? 'interact' : 'muted');
      if (goal === 'achieved') {
        return { variant: 'achieved', titleKey: 'floatTitleAchieved', bodyKey: 'achieved', spokenKey: 'spokenAchieved', priority: KIND_PRIORITY.completed };
      }
      if (tone === 'interact') {
        return { variant: 'interact', titleKey: 'floatTitleInteract', bodyKey: 'interact', spokenKey: 'spokenInteract', priority: KIND_PRIORITY.interact };
      }
      return { variant: 'succeeded', titleKey: 'floatTitleSucceeded', bodyKey: 'succeeded', spokenKey: 'spokenSucceeded', priority: KIND_PRIORITY.completed };
    }
    return { variant: 'completed', titleKey: 'floatTitle', bodyKey: 'completed', spokenKey: 'spokenCompleted', priority: KIND_PRIORITY.completed };
  }

  // Before the server kept the mark, each page kept its own copy here. Those
  // copies disagreed between tabs (the cause of repeated reminders); dropped.
  const LEGACY_KEYS = ['air:notify-unseen', 'air:notify-prev'];
  const LS_HEARD = 'air:notify-heard';   // newest attention.at already rung, shared by tabs
  const LS_CLAIM = 'air:notify-claim';
  const LS_DISMISSED = 'air:notify-dismissed'; // { [taskId]: { at, kind, ts } }, shared by tabs
  const VOICE_COOLDOWN = 8000;   // min gap between two sounds, mirrors chat-notifications
  const SPEAK_DELAY_MS = 260;    // let the ding finish before the narration starts
  const CLAIM_TTL_MS = 120000;   // cross-tab "someone already rang for this" window
  const DISMISSED_MAX_ENTRIES = 500;
  const DISMISSED_TTL_MS = 30 * 24 * 3600 * 1000;
  // Same tones as chat-notifications.js dingFrequencies(), so a sound means the
  // same thing whichever controller made it.
  const DING = {
    completed: [1046.5, 1567.98],
    error: [783.99, 622.25],
    waiting: [659.25],
  };

  const STRINGS = {
    completed: { zh: '{title} 已完成', en: '{title} done' },
    achieved: { zh: '{title} 已达成目标', en: '{title} goal achieved' },
    interact: { zh: '{title} 需要交互', en: '{title} needs input' },
    succeeded: { zh: '{title} 执行成功', en: '{title} succeeded' },
    errored: { zh: '{title} 出错了', en: '{title} failed' },
    waiting: { zh: '{title} 在等你回复', en: '{title} needs your reply' },
    floatTitle: { zh: '任务已完成', en: 'Task complete' },
    floatTitleAchieved: { zh: '达成目标', en: 'Goal achieved' },
    floatTitleInteract: { zh: '需要交互', en: 'Needs input' },
    floatTitleSucceeded: { zh: '执行成功', en: 'Succeeded' },
    floatTitleError: { zh: '任务出错', en: 'Task failed' },
    floatTitleWaiting: { zh: '任务等待回复', en: 'Task needs you' },
    floatOpen: { zh: '打开', en: 'Open' },
    floatClose: { zh: '✕', en: '✕' },
    deckLabel: { zh: '任务提醒', en: 'Task reminders' },
    deckHint: { zh: '共 {n} 条 · 点击展开', en: '{n} reminders · click to expand' },
    deckCollapse: { zh: '收起 ✕', en: 'Collapse ✕' },
    deckClearAll: { zh: '全部消除', en: 'Clear all' },
    deckMore: { zh: '还有 {n} 条较早的', en: '{n} older' },
    // 语音播报那一句：比弹窗标题多一个任务名，所以另开一条而不是复用 completed/errored/waiting。
    spokenCompleted: { zh: '任务「{title}」已完成', en: 'Task "{title}" done' },
    spokenAchieved: { zh: '任务「{title}」已达成目标', en: 'Task "{title}" goal achieved' },
    spokenInteract: { zh: '任务「{title}」需要交互', en: 'Task "{title}" needs input' },
    spokenSucceeded: { zh: '任务「{title}」执行成功', en: 'Task "{title}" succeeded' },
    spokenErrored: { zh: '任务「{title}」出错了', en: 'Task "{title}" failed' },
    spokenWaiting: { zh: '任务「{title}」在等你回复', en: 'Task "{title}" needs your reply' },
    // 一批多条时的后缀（sentence() 会拼在第一条后面），跟着播报那句的语言走。
    spokenMore: { zh: '，另有 {n} 个任务有新结果', en: ' · {n} more results' },
  };

  function storage() {
    try { return root.localStorage; } catch (_) { return null; }
  }
  function readJson(key, fallback) {
    const s = storage();
    if (!s) return fallback;
    try { const v = JSON.parse(s.getItem(key)); return v == null ? fallback : v; }
    catch (_) { return fallback; }
  }
  function writeJson(key, value) {
    const s = storage();
    if (!s) return;
    try { s.setItem(key, JSON.stringify(value)); } catch (_) { /* quota → drop silently */ }
  }
  function isCompleted(status) { return COMPLETED.has(String(status || '')); }

  // ── 出声档位：统一偏好（shared/notify-prefs.js），品牌行的通知面板在改它 ──
  // off=不出朗读；away=只在人不在时念（统一偏好之前的默认行为）；always=总是念。
  // 提醒开关管的是铃声和提醒卡片。老缓存页面没加载 notify-prefs.js 时按默认档
  // 处理（away + 有铃声），行为与从前一致；那时的写入退回旧 key。
  function notifyPrefs() { return root.MultiCCNotifyPrefs || null; }
  function voiceMode() { return notifyPrefs()?.getVoice() || 'away'; }
  function remindOn() { return notifyPrefs() ? notifyPrefs().remindEnabled() : true; }
  function voiceEnabled() { return voiceMode() !== 'off'; }
  function setVoiceEnabled(on) {
    const prefs = notifyPrefs();
    if (prefs) { prefs.setVoice(on ? 'away' : 'off'); return; }
    const s = storage();
    if (s) { try { s.setItem('air:notify-voice', on ? '1' : '0'); } catch (_) {} }
  }

  function createNotifyController(options) {
    const opts = options || {};
    const win = opts.window || root;
    const doc = opts.document || win.document;
    const getCurrentTaskId = typeof opts.getCurrentTaskId === 'function' ? opts.getCurrentTaskId : () => null;
    const openTask = typeof opts.openTask === 'function' ? opts.openTask : null;
    // 语言只有一处判定：public/i18n.js 的 getLang()（显式选择 ＞ 系统语言 ＞ 英文）。
    // 就地这份只在窗口里没有 i18n.js（老缓存页面）时兜底，规则必须和它一致 ——
    // 兜底成中文会让英文系统上的任务提醒 bubble 说中文。语音合成也读它。
    function uiLang() {
      try {
        if (typeof win.getLang === 'function') return win.getLang();
        const stored = win.localStorage?.getItem('multicc_lang');
        return stored === 'en' || stored === 'zh' ? stored
          : (/^zh/i.test(win.navigator?.language || '') ? 'zh' : 'en');
      } catch (_) { return 'en'; }
    }
    function statusPresentation() {
      return win.MultiCCStatusPresentation || null;
    }
    const translate = typeof opts.translate === 'function' ? opts.translate : (key, vars) => {
      // 达成目标 / 需要交互 / 执行成功 的标题词与对话内状态栏（chat-live-ui.js）
      // 及 Air 任务行共享同一份 status-presentation 词表，无注册表或无 i18n 时回退到 STRINGS。
      const sp = statusPresentation();
      const pageT = typeof win.t === 'function' ? win.t : null;
      if (sp && pageT) {
        if (key === 'floatTitleAchieved') {
          const word = sp.succeededSubLabel?.('succeeded', 'achieved', pageT);
          if (word) return word;
        } else if (key === 'floatTitleInteract') {
          const word = sp.succeededSubLabel?.('succeeded', 'interact', pageT);
          if (word) return word;
        } else if (key === 'floatTitleSucceeded') {
          const word = sp.airStatusLabel?.('succeeded', pageT);
          if (word) return word;
        }
      }
      const table = STRINGS[key] || {};
      // 语言判定只留 uiLang() 一处（上面那段就是它）：显式选择 ＞ 系统语言 ＞ 英文。
      const lang = uiLang();
      let text = table[lang] || table.zh || key;
      if (vars) for (const name of Object.keys(vars)) text = text.replace(`{${name}}`, vars[name]);
      return text;
    };
    const schedule = typeof opts.setTimeout === 'function' ? opts.setTimeout : win.setTimeout.bind(win);
    const cancelSchedule = typeof opts.clearTimeout === 'function' ? opts.clearTimeout : win.clearTimeout.bind(win);
    const now = typeof opts.now === 'function' ? opts.now : Date.now;
    const visibility = () => (typeof doc.visibilityState === 'string' ? doc.visibilityState : 'visible');
    // Presence decides narration (see shared/user-presence.js). Without the
    // shared tracker the page falls back to "hidden = away".
    const presence = opts.presence !== undefined ? opts.presence
      : (win.MultiCCUserPresence?.shared?.() || null);
    const isAway = () => (presence ? presence.isAway() : visibility() === 'hidden');
    // Folded status resolver: task.status only carries the lifecycle
    // (active/done/archived); whether a run ended in success or error lives in
    // runState. The page hands over the same status-presentation fold the
    // sidebar badge uses, so the reminder and the badge can never disagree.
    const statusOf = typeof opts.statusOf === 'function'
      ? opts.statusOf
      : (task => {
          const lifecycle = String(task?.status || '').trim().toLowerCase();
          if (lifecycle === 'archived' || lifecycle === 'done') return lifecycle;
          if (task?.runState) return statusPresentation()?.taskStatus?.(task) || task.runState;
          return task?.status;
        });

    // The server's marks as of the last snapshot (id → { kind, at }), minus
    // the task on screen and tasks opened here that the server has not caught
    // up with yet (opened: id → the mark's `at` that was consumed).
    let unseen = new Map();
    const opened = new Map();
    // Newest mark this tab has rung (②); null until the first snapshot. Only
    // the sound is gated by what was already rung — ① and ③ follow the marks.
    let tabHeard = null;
    function tabStorage() {
      try { return win.localStorage || storage(); } catch (_) { return storage(); }
    }
    function sharedHeard() {
      const raw = tabStorage()?.getItem(LS_HEARD);
      return raw == null ? null : Number(raw) || 0;
    }
    try { const s = tabStorage(); for (const key of LEGACY_KEYS) s?.removeItem(key); } catch (_) {}

    let lastVoiceAt = -Infinity;
    let voiceTimer = null;
    let flushTimer = null;
    const pendingSound = new Map();  // id → { task, kind, at } waiting out the cooldown

    // ── ③ Floating reminder deck (drawn by air-notify-deck.js) ────────────
    // One card per task that needs you; several stack and fan out on click.
    // Dismissals (✕ / 全部消除 / 打开) persist per task in localStorage keyed by
    // the server's own attention.at (+ kind for same-ms transitions), so:
    //   - every open tab drops the dismissed card immediately via `storage`;
    //   - reloads / new tabs do not re-show an already-dismissed alert;
    //   - a newer alert on the same task (higher `at`, or same-ms new `kind`)
    //     rises above the watermark and is never swallowed.
    const shown = new Map();         // id → { at, kind } currently tracked for the deck
    const localDismissed = Object.create(null); // in-memory fallback only if localStorage cannot persist
    let storageWriteFailed = false;

    function readDismissed() {
      const s = tabStorage();
      const out = Object.create(null);
      if (s) {
        try {
          const parsed = JSON.parse(s.getItem(LS_DISMISSED));
          if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
            for (const [id, rec] of Object.entries(parsed)) {
              if (!id || !rec || typeof rec !== 'object') continue;
              const at = Number(rec.at) || 0;
              if (at <= 0) continue;
              const kind = KINDS.has(rec.kind) ? rec.kind : '';
              const ts = Number(rec.ts) || 0;
              out[id] = kind ? { at, kind, ts } : { at, ts };
            }
          }
        } catch (_) {}
      }
      if (!s || storageWriteFailed) {
        for (const [id, rec] of Object.entries(localDismissed)) {
          mergeDismissedEntry(out, id, rec.at, rec.kind || '', rec.ts || 0);
        }
      }
      return out;
    }

    function pruneDismissed(map, nowMs) {
      const entries = Object.entries(map).filter(([, rec]) => {
        if (!rec || !(rec.at > 0)) return false;
        if (rec.ts > 0 && nowMs > rec.ts && nowMs - rec.ts > DISMISSED_TTL_MS) return false;
        return true;
      });
      if (entries.length > DISMISSED_MAX_ENTRIES) {
        entries.sort((a, b) => (b[1].ts || b[1].at) - (a[1].ts || a[1].at));
        entries.length = DISMISSED_MAX_ENTRIES;
      }
      const out = {};
      for (const [id, rec] of entries) out[id] = rec;
      return out;
    }

    function isDismissedRecord(rec, at, kind) {
      if (!rec || !(at > 0)) return false;
      const dismissedAt = Number(rec.at) || 0;
      if (dismissedAt <= 0) return false;
      if (at < dismissedAt) return true;
      if (at > dismissedAt) return false;
      // Same-ms boundary: same kind (or legacy record without kind) is the same
      // alert; a kind transition in the same ms (e.g. waiting → completed) is new.
      return !rec.kind || !kind || rec.kind === kind;
    }

    function mergeDismissedEntry(target, id, at, kind, ts) {
      const prev = target[id];
      if (!prev || at > prev.at || (at === prev.at && kind && prev.kind !== kind)) {
        target[id] = kind ? { at, kind, ts } : { at, ts };
        return true;
      }
      return false;
    }

    function recordDismissed(entries) {
      const list = Array.isArray(entries) ? entries : [];
      if (!list.length) return;
      const ts = now();
      // Read-modify-write against the latest storage so concurrent tabs merge
      // monotonically and never roll back a newer watermark or clobber another task.
      const current = readDismissed();
      let changed = false;
      for (const entry of list) {
        const id = String(entry?.id || '').trim();
        const at = Number(entry?.at ?? entry?.markAt) || 0;
        const kind = KINDS.has(entry?.kind) ? entry.kind : '';
        if (!id || at <= 0) continue;
        if (mergeDismissedEntry(current, id, at, kind, ts)) changed = true;
        mergeDismissedEntry(localDismissed, id, at, kind, ts);
      }
      if (!changed) return;
      const pruned = pruneDismissed(current, ts);
      const s = tabStorage();
      if (s) {
        try {
          s.setItem(LS_DISMISSED, JSON.stringify(pruned));
          storageWriteFailed = false;
        } catch (_) {
          storageWriteFailed = true;
        }
      }
    }

    function syncDismissedFromStorage() {
      const dismissed = readDismissed();
      for (const [id, mark] of [...shown.entries()]) {
        if (isDismissedRecord(dismissed[id], mark.at, mark.kind)) {
          shown.delete(id);
          deck?.remove(id);
        }
      }
      for (const [id, item] of [...pendingSound.entries()]) {
        if (isDismissedRecord(dismissed[id], item.at, item.kind)) {
          pendingSound.delete(id);
        }
      }
    }

    const deckFactory = opts.deck !== undefined ? opts.deck : win.MultiCCNotifyDeck;
    let deck = null;
    function getDeck() {
      if (!deck && deckFactory?.create) {
        deck = deckFactory.create({
          window: win, document: doc, translate, setTimeout: schedule, now, statusOf,
          onOpen: task => {
            if (task?.id) markOpened(task.id);
            if (task && openTask) openTask(task);
          },
          onDismiss: entry => {
            const id = String(entry?.id || '').trim();
            if (!id) return;
            const tracked = shown.get(id);
            const at = Number(entry?.markAt || tracked?.at || unseen.get(id)?.at) || 0;
            const kind = entry?.kind || tracked?.kind || unseen.get(id)?.kind || '';
            shown.delete(id);
            pendingSound.delete(id);
            if (at > 0) recordDismissed([{ id, at, kind }]);
          },
          onClearAll: entries => {
            const batch = [];
            for (const entry of (entries || [])) {
              const id = String(entry?.id || '').trim();
              if (!id) continue;
              const tracked = shown.get(id);
              const at = Number(entry?.markAt || tracked?.at || unseen.get(id)?.at) || 0;
              const kind = entry?.kind || tracked?.kind || unseen.get(id)?.kind || '';
              shown.delete(id);
              pendingSound.delete(id);
              if (at > 0) batch.push({ id, at, kind });
            }
            if (batch.length) recordDismissed(batch);
          },
        });
      }
      return deck;
    }
    function dismissPanel() { deck?.clear(); }

    // ── ② Voice nudge ─────────────────────────────────────────────────────
    function playDing(kind) {
      try {
        const Ctor = win.AudioContext || win.webkitAudioContext;
        if (!Ctor) return;
        const ctx = new Ctor();
        const freqs = DING[kind] || DING.completed;
        const start = ctx.currentTime;
        freqs.forEach((frequency, index) => {
          const osc = ctx.createOscillator();
          const gain = ctx.createGain();
          osc.type = 'sine';
          osc.frequency.value = frequency;
          gain.gain.setValueAtTime(0.0001, start + index * 0.12);
          gain.gain.exponentialRampToValueAtTime(0.22, start + index * 0.12 + 0.012);
          gain.gain.exponentialRampToValueAtTime(0.0001, start + index * 0.12 + 0.28);
          osc.connect(gain).connect(ctx.destination);
          osc.start(start + index * 0.12);
          osc.stop(start + index * 0.12 + 0.3);
        });
        schedule(() => { try { ctx.close(); } catch (_) {} }, freqs.length * 120 + 400);
      } catch (_) {}
    }

    function speak(text) {
      if (win.speechSynthesis && typeof win.SpeechSynthesisUtterance === 'function') {
        const utterance = new win.SpeechSynthesisUtterance(text);
        // 念的是哪国话就得报哪国 lang，否则英文内容会被中文语音库按拼音读出来。
        utterance.lang = uiLang() === 'zh' ? 'zh-CN' : 'en-US';
        utterance.rate = 1.1;
        utterance.volume = 0.75;
        win.speechSynthesis.speak(utterance);
      }
    }

    function stopVoice() {
      if (win.speechSynthesis) { try { win.speechSynthesis.cancel(); } catch (_) {} }
      if (voiceTimer) { cancelSchedule(voiceTimer); voiceTimer = null; }
    }

    // Cross-tab claim: two tabs polling the same new mark at once both see it
    // above the shared watermark; the first to ring records it, the other stays quiet.
    function claimSound(items) {
      const s = tabStorage();
      if (!s) return items;
      const at = now();
      let claims = {};
      try { claims = JSON.parse(s.getItem(LS_CLAIM)) || {}; } catch (_) {}
      const fresh = {};
      for (const [key, ts] of Object.entries(claims)) if (at - Number(ts) < CLAIM_TTL_MS) fresh[key] = ts;
      // The mark's time makes the key per-event: the same task asking a second
      // question a minute later is a new event, not a duplicate.
      const key = ({ task, kind, at }) => `${task.id}|${kind}|${at || ''}`;
      const mine = items.filter(item => !fresh[key(item)]);
      for (const item of mine) fresh[key(item)] = at;
      try { s.setItem(LS_CLAIM, JSON.stringify(fresh)); } catch (_) {}
      return mine;
    }

    // 播报的那一句必须跟着界面语言走（上面 STRINGS 里的 spoken*）：这里以前是
    // 中文字面量，英文页面上语音会突然说中文。有任务名就用 spoken*（带 {title}），
    // 没有名就退回和浮动条同款的那句 floatTitle*；多任务只加一条后缀。
    function outcomeOf(item) {
      return resolveOutcome(item.task, item.kind, statusOf, statusPresentation());
    }
    function sentence(items) {
      const [first] = items;
      const title = String(first.task?.title || '').slice(0, 40);
      const outcome = outcomeOf(first);
      let text = title ? translate(outcome.spokenKey, { title }) : translate(outcome.titleKey);
      if (items.length > 1) text += translate('spokenMore', { n: items.length - 1 });
      return text;
    }

    // ② One sound per batch: 铃声跟着提醒开关，朗读跟着三档（档位判定读 flush
    // 那一刻的，不是任务完成那一刻的）。两样全关时连跨标签的响铃声明也不占 ——
    // 没有要响的东西。Presence 同理，读的是真正出声那一刻的。
    function flushSound() {
      if (flushTimer) { cancelSchedule(flushTimer); flushTimer = null; }
      const items = [...pendingSound.values()]
        .filter(({ task }) => unseen.has(String(task.id)));   // opened meanwhile → drop
      pendingSound.clear();
      if (!items.length) return false;
      const mode = voiceMode();
      const remind = remindOn();
      if (mode === 'off' && !remind) return false;
      const mine = claimSound(items);
      if (!mine.length) return false;
      mine.sort((a, b) => outcomeOf(b).priority - outcomeOf(a).priority);
      lastVoiceAt = now();
      if (remind) playDing(mine[0].kind);
      const speakNow = mode === 'always' || (mode === 'away' && isAway());
      if (!speakNow) return true;
      const text = sentence(mine);
      if (voiceTimer) cancelSchedule(voiceTimer);
      voiceTimer = schedule(() => { voiceTimer = null; speak(text); }, SPEAK_DELAY_MS);
      return true;
    }

    function queueSound(task, kind, at) {
      pendingSound.set(String(task.id), { task, kind, at });
      const wait = lastVoiceAt + VOICE_COOLDOWN - now();
      if (wait <= 0) return;           // caller flushes synchronously
      if (!flushTimer) flushTimer = schedule(flushSound, wait);
    }

    // ── ① ② ③ —— one trigger, three consumers ────────────────────────────
    function fireAttention(cards, sounds, refreshes) {
      for (const [task, kind, at] of sounds) queueSound(task, kind, at);   // ② sound (batched)
      if (sounds.length && !flushTimer) flushSound();
      // ③ every new mark lands on the deck (① is live via isUnseen → CSS class);
      //    提醒开关关掉时新卡片不再上桌（已上桌的不追着撤 —— 撤掉会把「还在等
      //    人看」的标记藏起来，开关管的是以后的提醒）。
      if (remindOn()) for (const [task, kind, at] of cards) getDeck()?.upsert(task, kind, { markAt: at });
      // 已在牌堆上的卡片若 goalState 异步更新（规则先提交 D → Aux 归因回来或用户
      // 手动标记达成目标），原地刷新文案和色调；已被 ✕ 掉的卡不复活。
      if (deck && refreshes && refreshes.length) {
        for (const [task, kind, at] of refreshes) {
          if (deck.has?.(task.id)) deck.upsert(task, kind, { preserveTime: true, markAt: at });
        }
      }
    }

    function markOpened(taskId) {
      const id = String(taskId || '').trim();
      if (!id) return;
      pendingSound.delete(id);
      // The server clears the mark when the task entry is opened; until the
      // next snapshot says so, this page already treats it as seen, and also
      // broadcasts the dismissal to sibling tabs via localStorage immediately.
      const mark = unseen.get(id);
      if (!mark) return;
      opened.set(id, mark.at);
      unseen.delete(id);
      shown.delete(id);
      recordDismissed([{ id, at: mark.at, kind: mark.kind }]);
      stopVoice();          // ② voice cancels
      deck?.remove(id);     // ③ its card leaves the deck
      // ① sidebar mark disappears on the next render (isUnseen returns false now)
    }

    function onStorage(event) {
      if (!event || event.key === null || event.key === LS_DISMISSED) {
        syncDismissedFromStorage();
      }
    }
    function onVisibilityChange() {
      if (visibility() === 'visible') syncDismissedFromStorage();
    }
    win.addEventListener?.('storage', onStorage);
    doc.addEventListener?.('visibilitychange', onVisibilityChange);

    // Back on a tab that was hidden: narration queued by a throttled
    // background tab would now describe something already on screen. Also
    // re-check localStorage dismissals in case a suspended tab missed a storage event.
    const stopPresenceReturn = presence?.onReturn?.(reason => {
      if (reason === 'visible') {
        stopVoice();
        syncDismissedFromStorage();
      }
    }) || null;

    // Read the marks off the latest snapshot. Every task still carrying an
    // undismissed mark gets its card; marks dismissed locally in this browser
    // stay off the deck across tabs and reloads until the task produces a newer
    // mark (higher attention.at, or same-ms kind transition). A mark newer than
    // anything any tab has RUNG also makes a sound; the very first snapshot a
    // browser ever sees only sets that watermark, so turning the feature on
    // never replays a result that was already announced.
    // A card whose task is no longer marked (opened elsewhere) or has moved on
    // (someone continued it) leaves the deck.
    function onSnapshot(tasks, currentTaskId) {
      const list = Array.isArray(tasks) ? tasks : [];
      const current = String(currentTaskId || '');
      const heard = sharedHeard();
      if (tabHeard == null) tabHeard = heard;
      let newest = Math.max(heard || 0, tabHeard || 0);
      const dismissed = readDismissed();
      const next = new Map();
      const cards = [];
      const refreshes = [];
      const sounds = [];
      for (const task of list) {
        const id = String(task?.id || '').trim();
        if (!id) continue;
        const mark = task.attention && KINDS.has(task.attention.kind) ? task.attention : null;
        const at = Number(mark?.at) || 0;
        if (mark) newest = Math.max(newest, at);
        if (!mark || at > (opened.get(id) || 0)) opened.delete(id);
        const live = mark && id !== current && !opened.has(id);
        if (live) {
          next.set(id, { kind: mark.kind, at });
          if (isDismissedRecord(dismissed[id], at, mark.kind)) {
            pendingSound.delete(id);
            shown.delete(id);
            deck?.remove(id);
          } else {
            const prevShown = shown.get(id);
            const sameShown = prevShown && prevShown.at === at && prevShown.kind === mark.kind;
            if (!sameShown) {
              shown.set(id, { at, kind: mark.kind });
              cards.push([task, mark.kind, at]);
            } else if (deck?.has?.(id)) {
              refreshes.push([task, mark.kind, at]);
            }
            if (heard != null && at > heard) sounds.push([task, mark.kind, at]);
          }
        }
        if (!live || !attentionKind(statusOf(task))) {
          pendingSound.delete(id);
          shown.delete(id);
          deck?.remove(id);
        }
      }
      // Drop cards whose task disappeared from the snapshot (e.g. opened or archived elsewhere
      // when air.js feeds data.attentionTasks).
      for (const id of [...shown.keys()]) {
        if (!next.has(id)) {
          shown.delete(id);
          pendingSound.delete(id);
          deck?.remove(id);
        }
      }
      unseen = next;
      tabHeard = newest;
      if (heard == null || newest > heard) {
        try { tabStorage()?.setItem(LS_HEARD, String(newest)); } catch (_) {}
      }
      fireAttention(cards, sounds, refreshes);
      return sounds.length > 0;      // what rung, not what is on screen
    }

    function destroy() {
      stopVoice();
      if (flushTimer) { cancelSchedule(flushTimer); flushTimer = null; }
      if (typeof stopPresenceReturn === 'function') stopPresenceReturn();
      win.removeEventListener?.('storage', onStorage);
      doc.removeEventListener?.('visibilitychange', onVisibilityChange);
    }

    // Expose a couple of controls the Air toolbar may want (voice on/off).
    // 三档轮换 off → away → always；返回新档位（旧调用方只当布尔用的话，
    // truthy 语义不变：away/always 为真，off 为假）。
    function toggleVoice() {
      const order = ['off', 'away', 'always'];
      const next = order[(order.indexOf(voiceMode()) + 1) % order.length];
      const prefs = notifyPrefs();
      if (prefs) prefs.setVoice(next);
      else setVoiceEnabled(next !== 'off');
      return next;
    }

    return Object.freeze({
      destroy,
      dismissPanel,
      isUnseen: id => unseen.has(String(id || '')),
      markOpened,
      onSnapshot,
      deckIds: () => deck?.ids() || [],
      toggleVoice,
      unseenCount: () => unseen.size,
      unseenKind: id => unseen.get(String(id || ''))?.kind || null,
      voiceEnabled,
    });
  }

  // 侧栏「最近任务」就一条排序规矩：按最近一次动静（最后一条消息时间，回退更新
  // 时间）倒序，不叠别的加权 —— 不分「未读优先」也不分「我打开过的优先」。未读的
  // 任务通常刚收到结果、lastMessageAt 本来就新，纯时间序天然把它顶在前面。任务集
  // 本身就是 /api/air 带来的那份跨目录近期任务（air-sync 的 include 会把打开过的
  // 也捎进池子），某个目录的完整任务在目录首页和控制台里。
  function recentTasks({ tasks, limit, statusOf }) {
    const messageAt = task => Number(task?.lastMessageAt || task?.updatedAt || 0);
    return tasks
      .filter(task => !['archived', 'cancelled'].includes(statusOf(task)))
      .sort((a, b) => messageAt(b) - messageAt(a) || String(a?.id || '').localeCompare(String(b?.id || '')))
      .slice(0, limit);
  }

  root.MultiCCTaskNotify = Object.freeze({
    recentTasks,
    create: createNotifyController,
    isCompleted,
    attentionKind,
    __resetForTest(storage) {
      if (storage) {
        try {
          storage.removeItem(LS_HEARD);
          storage.removeItem(LS_CLAIM);
          storage.removeItem(LS_DISMISSED);
        } catch (_) {}
      }
    },
  });
})(typeof window !== 'undefined' ? window : globalThis);

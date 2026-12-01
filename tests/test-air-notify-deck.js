'use strict';
// Unit tests for the Air floating reminder deck (public/air-notify-deck.js)
// and how the notifier feeds it (public/air-task-notify.js).
//
// A tiny fake DOM is enough: the deck only creates elements, toggles classes
// and writes CSS variables. What is pinned here is the contract the user sees:
//   - one reminder → one card; several → one deck, most important on top;
//   - the deck only fans out when there is more than one card, and folds back
//     by itself when it drops to one;
//   - ✕ / 打开 take exactly that card off (打开 also opens the task);
//   - the arc never has more than MAX_ON_ARC cards, and stays on screen;
//   - the notifier puts every task of a batch on the deck and removes a card
//     when its task is opened or stops waiting.

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

const DECK_SRC = fs.readFileSync(path.join(__dirname, '..', 'public', 'air-notify-deck.js'), 'utf8');
const NOTIFY_SRC = fs.readFileSync(path.join(__dirname, '..', 'public', 'air-task-notify.js'), 'utf8');

function fakeDom() {
  function node(tag) {
    const classes = new Set();
    const vars = new Map();
    const n = {
      tag, children: [], parent: null, attrs: {}, textContent: '', hidden: false, inert: false,
      style: { zIndex: '', setProperty: (k, v) => vars.set(k, v), getPropertyValue: k => vars.get(k) },
      vars,
      classList: {
        add: c => classes.add(c), remove: c => classes.delete(c), contains: c => classes.has(c),
        toggle: (c, on) => { if (on === undefined ? !classes.has(c) : on) classes.add(c); else classes.delete(c); },
      },
      get className() { return [...classes].join(' '); },
      set className(v) { classes.clear(); String(v).split(/\s+/).filter(Boolean).forEach(c => classes.add(c)); },
      setAttribute(k, v) { n.attrs[k] = v; },
      append(...kids) { kids.forEach(k => n.appendChild(k)); },
      appendChild(k) { k.parent = n; n.children.push(k); return k; },
      remove() { if (n.parent) n.parent.children = n.parent.children.filter(c => c !== n); n.parent = null; },
      find(pred) {
        for (const c of n.children) { if (pred(c)) return c; const hit = c.find(pred); if (hit) return hit; }
        return null;
      },
      findAll(pred, out = []) { for (const c of n.children) { if (pred(c)) out.push(c); c.findAll(pred, out); } return out; },
    };
    return n;
  }
  const listeners = {};
  const winListeners = {};
  const doc = {
    body: node('body'),
    visibilityState: 'visible',
    createElement: node,
    addEventListener: (type, fn) => { (listeners[type] ||= []).push(fn); },
    removeEventListener: (type, fn) => {
      if (!listeners[type]) return;
      listeners[type] = listeners[type].filter(item => item !== fn);
    },
  };
  const timers = [];
  const win = {
    document: doc, innerWidth: 1280, innerHeight: 800,
    addEventListener: (type, fn) => { (winListeners[type] ||= []).push(fn); },
    removeEventListener: (type, fn) => {
      if (!winListeners[type]) return;
      winListeners[type] = winListeners[type].filter(item => item !== fn);
    },
    dispatch: (type, event) => { for (const fn of (winListeners[type] || [])) fn(event); },
    setTimeout: (fn) => { timers.push(fn); return timers.length; },
    clearTimeout() {},
    navigator: { language: 'zh-CN' },
  };
  const has = c => n => n.classList.contains(c);
  return {
    win, doc, listeners, winListeners,
    runTimers: () => { while (timers.length) timers.shift()(); },
    deckEl: () => doc.body.find(has('task-notify-deck')),
    scrim: () => doc.body.find(has('task-notify-scrim')),
    cards: () => doc.body.findAll(has('task-notify-card')).filter(c => !c.classList.contains('is-leaving')),
    card: id => doc.body.findAll(has('task-notify-card'))
      .find(c => c.find(has('task-notify-body')).textContent.includes(id)),
    button: (card, cls) => card.find(has(cls)),
    has,
  };
}

function loadDeck(dom) {
  const mod = { exports: {} };
  new Function('window', 'module', DECK_SRC)(dom.win, mod);
  return dom.win.MultiCCNotifyDeck;
}

const translate = (key, vars = {}) => `${key}:${vars.title ?? vars.n ?? ''}`;
let clock = 1000;
const now = () => (clock += 1);

function makeDeck(dom, extra = {}) {
  return loadDeck(dom).create({ window: dom.win, document: dom.doc, translate, now, ...extra });
}

test('one reminder is one card with no badge and no fan-out', () => {
  const dom = fakeDom();
  const deck = makeDeck(dom);
  deck.upsert({ id: 'a', title: 'A' }, 'completed');
  assert.equal(dom.cards().length, 1);
  assert.equal(dom.deckEl().classList.contains('is-multi'), false);
  deck.setOpen(true);
  assert.equal(deck.isOpen(), false, 'a single card has nothing to fan out');
});

test('several reminders stack with the most important on top', () => {
  const dom = fakeDom();
  const deck = makeDeck(dom);
  deck.upsert({ id: 'done1', title: 'done1' }, 'completed');
  deck.upsert({ id: 'err', title: 'err' }, 'error');
  deck.upsert({ id: 'ask', title: 'ask' }, 'waiting');
  deck.upsert({ id: 'done2', title: 'done2' }, 'completed');
  assert.deepEqual(deck.ids(), ['err', 'ask', 'done2', 'done1']);
  assert.ok(dom.card('err').classList.contains('is-top'));
  assert.ok(dom.deckEl().classList.contains('is-multi'));
  assert.equal(dom.deckEl().find(dom.has('task-notify-badge')).textContent, '4');
  // folded: only the top card is interactive
  assert.equal(dom.card('err').inert, false);
  assert.equal(dom.card('ask').inert, true);
});

test('clicking the folded deck fans it out; Esc and the scrim fold it back', () => {
  const dom = fakeDom();
  const deck = makeDeck(dom);
  deck.upsert({ id: 'a', title: 'a' }, 'completed');
  deck.upsert({ id: 'b', title: 'b' }, 'error');
  dom.card('b').onclick();
  assert.equal(deck.isOpen(), true);
  assert.ok(dom.scrim().classList.contains('is-on'));
  for (const card of dom.cards()) assert.equal(card.inert, false, 'every fanned-out card is clickable');
  dom.listeners.keydown.forEach(fn => fn({ key: 'Escape' }));
  assert.equal(deck.isOpen(), false);
  dom.card('b').onclick();
  dom.scrim().onclick();
  assert.equal(deck.isOpen(), false);
});

test('✕ takes only that card off; the deck folds when one card is left', () => {
  const dom = fakeDom();
  const deck = makeDeck(dom);
  deck.upsert({ id: 'a', title: 'a' }, 'completed');
  deck.upsert({ id: 'b', title: 'b' }, 'completed');
  deck.upsert({ id: 'c', title: 'c' }, 'completed');
  deck.setOpen(true);
  dom.button(dom.card('b'), 'task-complete-close').onclick({ stopPropagation() {} });
  assert.deepEqual(deck.ids().sort(), ['a', 'c']);
  assert.equal(deck.isOpen(), true);
  dom.button(dom.card('a'), 'task-complete-close').onclick({ stopPropagation() {} });
  assert.equal(deck.isOpen(), false, 'one card left → nothing to fan out');
  dom.runTimers();
  assert.equal(dom.cards().length, 1);
  deck.remove('c');
  dom.runTimers();
  assert.equal(dom.deckEl().hidden, true);
});

test('全部消除 takes the whole deck off in one click', () => {
  const dom = fakeDom();
  const deck = makeDeck(dom);
  for (let i = 0; i < 12; i++) deck.upsert({ id: 't' + i, title: 't' + i }, 'completed');
  deck.setOpen(true);
  const clearBtn = dom.deckEl().find(dom.has('task-notify-clear'));
  assert.ok(clearBtn, 'the fanned-out deck renders a clear-all action');
  assert.equal(deck.ids().length, 12);
  clearBtn.onclick({ stopPropagation() {} });
  assert.deepEqual(deck.ids(), [], 'one click empties the whole pile');
  assert.equal(deck.isOpen(), false);
  assert.equal(dom.deckEl().hidden, true);
  dom.runTimers();
  assert.equal(dom.cards().length, 0);
});

test('打开 opens that task and removes only its card', () => {
  const dom = fakeDom();
  const opened = [];
  const deck = makeDeck(dom, { onOpen: task => opened.push(task.id) });
  deck.upsert({ id: 'a', title: 'a' }, 'completed');
  deck.upsert({ id: 'b', title: 'b' }, 'waiting');
  dom.button(dom.card('a'), 'task-complete-open').onclick({ stopPropagation() {} });
  assert.deepEqual(opened, ['a']);
  assert.deepEqual(deck.ids(), ['b']);
});

test('the arc holds at most MAX_ON_ARC cards and keeps them on screen', () => {
  const dom = fakeDom();
  const api = loadDeck(dom);
  const deck = makeDeck(dom);
  for (let i = 0; i < api.MAX_ON_ARC + 3; i++) deck.upsert({ id: 't' + i, title: 't' + i }, 'completed');
  deck.setOpen(true);
  const onArc = dom.cards().filter(c => c.vars.get('--o') === '1');
  assert.equal(onArc.length, api.MAX_ON_ARC);
  assert.equal(dom.deckEl().find(dom.has('task-notify-more')).textContent, 'deckMore:3');
  for (const card of onArc) {
    const x = parseFloat(card.vars.get('--x'));
    const y = parseFloat(card.vars.get('--y'));
    // anchor is 16px from the bottom-right; a fanned card is 224×58
    assert.ok(x - 224 > -(dom.win.innerWidth - 16), `card left edge on screen (x=${x})`);
    assert.ok(y - 58 > -(dom.win.innerHeight - 16), `card top edge on screen (y=${y})`);
  }
});

test('narrow screens get a column instead of an arc', () => {
  const dom = fakeDom();
  dom.win.innerWidth = 390;
  const deck = makeDeck(dom);
  deck.upsert({ id: 'a', title: 'a' }, 'completed');
  deck.upsert({ id: 'b', title: 'b' }, 'completed');
  deck.setOpen(true);
  assert.ok(dom.deckEl().classList.contains('is-narrow'));
  for (const card of dom.cards()) assert.equal(parseFloat(card.vars.get('--x')), 0);
});

test('notifier: a batch lands on the deck; opening or answering removes the card', () => {
  const dom = fakeDom();
  const store = new Map();
  dom.win.localStorage = {
    getItem: k => (store.has(k) ? store.get(k) : null),
    setItem: (k, v) => store.set(k, String(v)),
    removeItem: k => store.delete(k),
  };
  dom.win.speechSynthesis = null;
  loadDeck(dom);
  new Function('window', 'document', NOTIFY_SRC)(dom.win, dom.doc);
  const ctrl = dom.win.MultiCCTaskNotify.create({
    window: dom.win, document: dom.doc, presence: null, now,
    setTimeout: dom.win.setTimeout, clearTimeout: dom.win.clearTimeout,
    openTask() {},
  });
  // the server's marks (task.attention) are what the notifier reads
  const mark = (task, status, kind, at) => Object.assign(task, { status, attention: { kind, at } });
  const tasks = [
    { id: 'a', title: 'A', status: 'running' },
    { id: 'b', title: 'B', status: 'running' },
    { id: 'c', title: 'C', status: 'running' },
    { id: 'd', title: 'D', status: 'running' },
  ];
  ctrl.onSnapshot(tasks, '');
  mark(tasks[0], 'done', 'completed', 100);
  mark(tasks[1], 'error', 'error', 101);
  mark(tasks[2], 'waiting', 'waiting', 102);
  ctrl.onSnapshot(tasks.slice(0, 3), '');
  assert.deepEqual(ctrl.deckIds(), ['b', 'c', 'a']);
  ctrl.markOpened('b');
  assert.deepEqual(ctrl.deckIds(), ['c', 'a']);
  tasks[2].status = 'running'; delete tasks[2].attention;   // answered elsewhere
  ctrl.onSnapshot(tasks, '');
  assert.deepEqual(ctrl.deckIds(), ['a']);
  mark(tasks[3], 'done', 'completed', 200);
  ctrl.onSnapshot(tasks, '');
  assert.deepEqual(ctrl.deckIds(), ['d', 'a']);
  delete tasks[3].attention;             // opened in another tab / the App
  ctrl.onSnapshot(tasks, '');
  assert.deepEqual(ctrl.deckIds(), ['a']);
  ctrl.onSnapshot(tasks, 'a');           // now on screen
  assert.deepEqual(ctrl.deckIds(), []);
});

test('notifier: 全部消除 is remembered, the same pending marks do not come back', () => {
  const dom = fakeDom();
  const store = new Map();
  dom.win.localStorage = {
    getItem: k => (store.has(k) ? store.get(k) : null),
    setItem: (k, v) => store.set(k, String(v)),
    removeItem: k => store.delete(k),
  };
  dom.win.speechSynthesis = null;
  loadDeck(dom);
  new Function('window', 'document', NOTIFY_SRC)(dom.win, dom.doc);
  const ctrl = dom.win.MultiCCTaskNotify.create({
    window: dom.win, document: dom.doc, presence: null, now,
    setTimeout: dom.win.setTimeout, clearTimeout: dom.win.clearTimeout,
    openTask() {},
  });
  const tasks = ['a', 'b', 'c'].map((id, i) => ({
    id, title: id.toUpperCase(), status: 'done',
    attention: { kind: 'completed', at: 100 + i },
  }));
  ctrl.onSnapshot(tasks, '');
  assert.deepEqual(ctrl.deckIds(), ['c', 'b', 'a']);
  dom.deckEl().find(dom.has('task-notify-clear')).onclick({ stopPropagation() {} });
  assert.deepEqual(ctrl.deckIds(), []);
  // Marks are still pending on the server (nobody opened the tasks): the page
  // keeps the dismissal, exactly like a per-card ✕.
  ctrl.onSnapshot(tasks, '');
  assert.deepEqual(ctrl.deckIds(), []);
});

test('succeeded sub-states render achieved / interact / muted tones and rank interact above achieved', () => {
  const dom = fakeDom();
  const deck = makeDeck(dom);
  deck.upsert({ id: 'ach', title: 'Ach', status: 'active', runState: 'succeeded', goalState: 'achieved' }, 'completed');
  deck.upsert({ id: 'und', title: 'Und', status: 'active', runState: 'succeeded', goalState: null }, 'completed');
  deck.upsert({ id: 'int', title: 'Int', status: 'active', runState: 'succeeded', goalState: 'interact' }, 'completed');
  deck.upsert({ id: 'ask', title: 'Ask', status: 'active', runState: 'waiting' }, 'waiting');
  deck.upsert({ id: 'err', title: 'Err', status: 'active', runState: 'error' }, 'error');

  assert.deepEqual(deck.ids(), ['err', 'ask', 'int', 'und', 'ach']);
  const titleOf = id => dom.card(id).find(dom.has('task-notify-title')).textContent;
  const bodyOf = id => dom.card(id).find(dom.has('task-notify-body')).textContent;
  assert.equal(titleOf('Ach'), 'floatTitleAchieved: ·');
  assert.equal(bodyOf('Ach'), 'achieved:Ach');
  assert.ok(dom.card('Ach').classList.contains('k-completed'));
  assert.ok(dom.card('Ach').classList.contains('t-achieved'));

  assert.equal(titleOf('Int'), 'floatTitleInteract: ·');
  assert.equal(bodyOf('Int'), 'interact:Int');
  assert.ok(dom.card('Int').classList.contains('k-completed'));
  assert.ok(dom.card('Int').classList.contains('t-interact'));

  assert.equal(titleOf('Und'), 'floatTitleSucceeded: ·');
  assert.equal(bodyOf('Und'), 'succeeded:Und');
  assert.ok(dom.card('Und').classList.contains('k-completed'));
  assert.ok(dom.card('Und').classList.contains('t-muted'));
});

test('notifier: live goalState update refreshes an open card in place without reviving a dismissed one', () => {
  const dom = fakeDom();
  const store = new Map();
  dom.win.localStorage = {
    getItem: k => (store.has(k) ? store.get(k) : null),
    setItem: (k, v) => store.set(k, String(v)),
    removeItem: k => store.delete(k),
  };
  dom.win.speechSynthesis = null;
  loadDeck(dom);
  new Function('window', 'document', NOTIFY_SRC)(dom.win, dom.doc);
  const ctrl = dom.win.MultiCCTaskNotify.create({
    window: dom.win, document: dom.doc, presence: null, now,
    setTimeout: dom.win.setTimeout, clearTimeout: dom.win.clearTimeout,
    openTask() {},
  });

  // 规则先提交 D（goalState 为空），Aux 稍后回填成 interact / achieved，attention.at 不变。
  const openTask = {
    id: 'live1', title: '发布版本', status: 'active', runState: 'succeeded',
    goalState: null, attention: { kind: 'completed', at: 100 },
  };
  const dismissedTask = {
    id: 'gone1', title: '已关掉的活', status: 'active', runState: 'succeeded',
    goalState: null, attention: { kind: 'completed', at: 101 },
  };
  ctrl.onSnapshot([openTask, dismissedTask], '');
  assert.equal(dom.card('发布版本').find(dom.has('task-notify-title')).textContent, '执行成功 ·');
  assert.ok(dom.card('发布版本').classList.contains('t-muted'));

  // 用户手动 ✕ 关掉 gone1
  dom.button(dom.card('已关掉的活'), 'task-complete-close').onclick({ stopPropagation() {} });
  dom.runTimers();
  assert.deepEqual(ctrl.deckIds(), ['live1']);

  // Aux 归因回来：两条都拿到了 goalState，但 attention.at 还是 100 / 101
  openTask.goalState = 'interact';
  dismissedTask.goalState = 'achieved';
  ctrl.onSnapshot([openTask, dismissedTask], '');
  assert.deepEqual(ctrl.deckIds(), ['live1'], 'dismissed card stays dismissed');
  assert.equal(dom.card('发布版本').find(dom.has('task-notify-title')).textContent, '需要交互 ·');
  assert.equal(dom.card('发布版本').find(dom.has('task-notify-body')).textContent, '发布版本 需要交互');
  assert.ok(dom.card('发布版本').classList.contains('t-interact'));

  // 随后用户把 live1 标记成达成目标：卡片原地变成绿色的「达成目标」
  openTask.goalState = 'achieved';
  ctrl.onSnapshot([openTask, dismissedTask], '');
  assert.equal(dom.card('发布版本').find(dom.has('task-notify-title')).textContent, '达成目标 ·');
  assert.equal(dom.card('发布版本').find(dom.has('task-notify-body')).textContent, '发布版本 已达成目标');
  assert.ok(dom.card('发布版本').classList.contains('t-achieved'));
  assert.equal(dom.card('发布版本').classList.contains('t-interact'), false);
});

// ── Multi-tab localStorage sync & follow-up alert protection ────────────────
function createBrowserHub() {
  const data = new Map();
  const tabs = [];
  function makeStorage(ownerDom, { silent = false } = {}) {
    return {
      getItem: k => (data.has(k) ? data.get(k) : null),
      setItem: (k, v) => {
        const oldValue = data.has(k) ? data.get(k) : null;
        const newValue = String(v);
        data.set(k, newValue);
        if (silent) return;
        for (const tab of tabs) {
          if (tab.dom !== ownerDom) tab.dom.win.dispatch('storage', { key: k, oldValue, newValue });
        }
      },
      removeItem: k => {
        const oldValue = data.has(k) ? data.get(k) : null;
        data.delete(k);
        if (silent) return;
        for (const tab of tabs) {
          if (tab.dom !== ownerDom) tab.dom.win.dispatch('storage', { key: k, oldValue, newValue: null });
        }
      },
    };
  }
  function openTab(extra = {}) {
    const dom = fakeDom();
    dom.win.localStorage = makeStorage(dom);
    dom.win.speechSynthesis = null;
    loadDeck(dom);
    new Function('window', 'document', NOTIFY_SRC)(dom.win, dom.doc);
    const ctrl = dom.win.MultiCCTaskNotify.create({
      window: dom.win, document: dom.doc, presence: null, now,
      setTimeout: dom.win.setTimeout, clearTimeout: dom.win.clearTimeout,
      openTask() {},
      ...extra,
    });
    const tab = { dom, ctrl };
    tabs.push(tab);
    return tab;
  }
  return { data, tabs, openTab, writeSilent: (k, v) => makeStorage(null, { silent: true }).setItem(k, v) };
}

test('multi-tab: dismissing one card removes it from sibling tabs immediately and survives reload', () => {
  const hub = createBrowserHub();
  const tab1 = hub.openTab();
  const tab2 = hub.openTab();
  const tasks = [
    { id: 'a', title: 'Alpha', status: 'done', attention: { kind: 'completed', at: 100 } },
    { id: 'b', title: 'Beta', status: 'error', attention: { kind: 'error', at: 101 } },
  ];
  tab1.ctrl.onSnapshot(tasks, '');
  tab2.ctrl.onSnapshot(tasks, '');
  assert.deepEqual(tab1.ctrl.deckIds(), ['b', 'a']);
  assert.deepEqual(tab2.ctrl.deckIds(), ['b', 'a']);

  // Dismiss only `b` in tab1 → tab2 drops `b` immediately via `storage`, keeps `a`
  tab1.dom.button(tab1.dom.card('Beta'), 'task-complete-close').onclick({ stopPropagation() {} });
  assert.deepEqual(tab1.ctrl.deckIds(), ['a']);
  assert.deepEqual(tab2.ctrl.deckIds(), ['a'], 'sibling tab drops dismissed card without waiting for poll');
  // Sidebar unseen mark remains until actually opened
  assert.equal(tab2.ctrl.isUnseen('b'), true);

  // Opening a brand-new tab / reloading does not re-pop dismissed `b`, but still shows undismissed `a`
  const tab3 = hub.openTab();
  tab3.ctrl.onSnapshot(tasks, '');
  assert.deepEqual(tab3.ctrl.deckIds(), ['a']);
});

test('multi-tab: 全部消除 clears all sibling tabs and stays dismissed in new tabs', () => {
  const hub = createBrowserHub();
  const tab1 = hub.openTab();
  const tab2 = hub.openTab();
  const tasks = ['a', 'b', 'c'].map((id, i) => ({
    id, title: id.toUpperCase(), status: 'done', attention: { kind: 'completed', at: 100 + i },
  }));
  tab1.ctrl.onSnapshot(tasks, '');
  tab2.ctrl.onSnapshot(tasks, '');
  assert.equal(tab2.ctrl.deckIds().length, 3);

  tab1.dom.deckEl().find(tab1.dom.has('task-notify-clear')).onclick({ stopPropagation() {} });
  assert.deepEqual(tab1.ctrl.deckIds(), []);
  assert.deepEqual(tab2.ctrl.deckIds(), [], 'clear-all propagates to sibling tabs immediately');

  const reloaded = hub.openTab();
  reloaded.ctrl.onSnapshot(tasks, '');
  assert.deepEqual(reloaded.ctrl.deckIds(), [], 'reloaded tab does not re-pop cleared alerts');
});

test('same task back-to-back alerts: dismissing alert #1 never swallows alert #2 (higher at or same-ms kind change)', () => {
  const hub = createBrowserHub();
  const tab1 = hub.openTab();
  const tab2 = hub.openTab();
  const alert1 = [{ id: 'a', title: 'Alpha', status: 'waiting', attention: { kind: 'waiting', at: 1000 } }];
  tab1.ctrl.onSnapshot(alert1, '');
  tab2.ctrl.onSnapshot(alert1, '');

  // Dismiss alert #1 in tab1
  tab1.dom.button(tab1.dom.card('Alpha'), 'task-complete-close').onclick({ stopPropagation() {} });
  assert.deepEqual(tab1.ctrl.deckIds(), []);
  assert.deepEqual(tab2.ctrl.deckIds(), []);

  // Follow-up alert #2 arrives immediately on the same task with a newer timestamp (at: 1001)
  const alert2 = [{ id: 'a', title: 'Alpha', status: 'done', attention: { kind: 'completed', at: 1001 } }];
  tab1.ctrl.onSnapshot(alert2, '');
  tab2.ctrl.onSnapshot(alert2, '');
  assert.deepEqual(tab1.ctrl.deckIds(), ['a'], 'follow-up alert pops again in tab1');
  assert.deepEqual(tab2.ctrl.deckIds(), ['a'], 'follow-up alert pops again in tab2');

  // Dismiss alert #2 (at: 1001, completed); then simulate a rare same-ms kind transition (at: 1001, error)
  tab1.dom.button(tab1.dom.card('Alpha'), 'task-complete-close').onclick({ stopPropagation() {} });
  assert.deepEqual(tab2.ctrl.deckIds(), []);
  const alert3SameMs = [{ id: 'a', title: 'Alpha', status: 'error', attention: { kind: 'error', at: 1001 } }];
  tab2.ctrl.onSnapshot(alert3SameMs, '');
  assert.deepEqual(tab2.ctrl.deckIds(), ['a'], 'same-ms kind transition is treated as a new alert');
});

test('multi-tab race: stale dismissal of alert #1 in tab1 never deletes newer alert #2 already shown in tab2', () => {
  const hub = createBrowserHub();
  const tab1 = hub.openTab();
  const tab2 = hub.openTab();

  // Tab1 still displays alert #1 (at: 1000); tab2 has already polled alert #2 (at: 2000)
  tab1.ctrl.onSnapshot([{ id: 'a', title: 'Alpha', status: 'waiting', attention: { kind: 'waiting', at: 1000 } }], '');
  tab2.ctrl.onSnapshot([{ id: 'a', title: 'Alpha', status: 'done', attention: { kind: 'completed', at: 2000 } }], '');

  // User clicks ✕ on stale alert #1 in tab1
  tab1.dom.button(tab1.dom.card('Alpha'), 'task-complete-close').onclick({ stopPropagation() {} });
  assert.deepEqual(tab1.ctrl.deckIds(), []);
  assert.deepEqual(tab2.ctrl.deckIds(), ['a'], 'tab2 keeps alert #2 because 2000 > dismissed 1000');

  // Conversely, once tab2 dismisses alert #2 (at: 2000), a stale write at 1000 must not roll back the watermark
  tab2.dom.button(tab2.dom.card('Alpha'), 'task-complete-close').onclick({ stopPropagation() {} });
  const stored = JSON.parse(hub.data.get('air:notify-dismissed'));
  assert.equal(stored.a.at, 2000);
});

test('multi-tab: concurrent dismissals of different tasks merge without clobbering, and visibilitychange catches missed storage events', () => {
  const hub = createBrowserHub();
  const tab1 = hub.openTab();
  const tab2 = hub.openTab();
  const tasks = [
    { id: 'a', title: 'Alpha', status: 'done', attention: { kind: 'completed', at: 100 } },
    { id: 'b', title: 'Beta', status: 'done', attention: { kind: 'completed', at: 101 } },
    { id: 'c', title: 'Gamma', status: 'done', attention: { kind: 'completed', at: 102 } },
  ];
  tab1.ctrl.onSnapshot(tasks, '');
  tab2.ctrl.onSnapshot(tasks, '');

  // Dismiss `a` in tab1 and `b` in tab2
  tab1.dom.button(tab1.dom.card('Alpha'), 'task-complete-close').onclick({ stopPropagation() {} });
  tab2.dom.button(tab2.dom.card('Beta'), 'task-complete-close').onclick({ stopPropagation() {} });
  assert.deepEqual(tab1.ctrl.deckIds(), ['c']);
  assert.deepEqual(tab2.ctrl.deckIds(), ['c']);

  // Simulate a suspended background tab missing a `storage` event for `c`
  const cur = JSON.parse(hub.data.get('air:notify-dismissed'));
  cur.c = { at: 102, kind: 'completed', ts: 5000 };
  hub.writeSilent('air:notify-dismissed', JSON.stringify(cur));
  assert.deepEqual(tab2.ctrl.deckIds(), ['c'], 'before waking up, card is still there');

  tab2.dom.doc.visibilityState = 'visible';
  for (const fn of (tab2.dom.listeners.visibilitychange || [])) fn();
  assert.deepEqual(tab2.ctrl.deckIds(), [], 'returning to visible reconciles missed storage dismissals');
});

test('multi-tab: markOpened removes the card from sibling tabs immediately without swallowing later alerts', () => {
  const hub = createBrowserHub();
  const tab1 = hub.openTab();
  const tab2 = hub.openTab();
  const tasks = [{ id: 'a', title: 'Alpha', status: 'done', attention: { kind: 'completed', at: 100 } }];
  tab1.ctrl.onSnapshot(tasks, '');
  tab2.ctrl.onSnapshot(tasks, '');

  tab1.ctrl.markOpened('a');
  assert.deepEqual(tab1.ctrl.deckIds(), []);
  assert.deepEqual(tab2.ctrl.deckIds(), [], 'sibling tab drops card immediately on markOpened');

  // Later, a new alert arrives on `a` (at: 200)
  const next = [{ id: 'a', title: 'Alpha', status: 'waiting', attention: { kind: 'waiting', at: 200 } }];
  tab2.ctrl.onSnapshot(next, '');
  assert.deepEqual(tab2.ctrl.deckIds(), ['a']);
});

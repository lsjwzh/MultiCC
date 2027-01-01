'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const { readFolders, move, fetchMembers, topicSync, topicFolders } = require('../public/air-task-groups');

const folders = [
  { id: 'folder:1', name: 'Design', ids: ['t1', 't2'] },
  { id: 'folder:2', name: 'Launch', ids: ['t3'] },
];

test('personal folders enforce one membership without changing task data', () => {
  const next = move(folders, 't2', 'folder:2');
  assert.deepEqual(next.map(f => f.ids), [['t1'], ['t2', 't3']]);
  assert.deepEqual(move(next, 't2', ''), [{ ...folders[0], ids: ['t1'] }, folders[1]]);
  assert.deepEqual(move(next, 't2', 'missing'), next);
  assert.deepEqual(folders[0].ids, ['t1', 't2']);
  assert.deepEqual(readFolders('unknown'), []);
  assert.deepEqual(readFolders(JSON.stringify([null, ...folders, { id: 'x', name: 'X', ids: [1, 't1'] }])),
    [...folders, { id: 'x', name: 'X', ids: [] }]);
});

test('missing group members are requested in bounded pages, even beyond the 200-id query limit', async () => {
  const ids = Array.from({ length: 201 }, (_, i) => 'id-' + i);
  let calls = 0;
  const api = async path => {
    const url = new URL(path, 'http://test');
    assert.equal(url.pathname, '/api/air/page');
    assert.equal(url.searchParams.get('status'), 'all');
    const batch = url.searchParams.get('ids').split(',');
    assert.ok(batch.length <= Number(url.searchParams.get('limit')));
    calls++;
    return { tasks: [...batch, 'unrelated'].map(id => ({ id })) };
  };
  assert.deepEqual((await fetchMembers(ids, api, () => true)).map(row => row.id), ids);
  assert.equal(calls, 5);
  await fetchMembers(ids, api, () => calls === 5);
  assert.equal(calls, 6);
});

function board() {
  const storage = new Map([['air:task-folders', JSON.stringify(folders)], ['air:task-folder-selection', 'folder:1']]);
  let blocked = false, data = { revision: 0, folders: [] };
  const notices = [];
  const window = {
    document: { addEventListener() {} }, setInterval() {},
    localStorage: {
      getItem: key => storage.get(key),
      removeItem: key => storage.delete(key),
      setItem: (key, value) => storage.set(key, value),
    },
  };
  vm.runInNewContext(fs.readFileSync(require.resolve('../public/air-task-groups'), 'utf8'), { window, URLSearchParams, setTimeout });
  const create = (options = {}) => window.MultiCCAirTaskGroups.create({
    t: key => key, repaint() {}, notice: msg => notices.push(msg),
    api: async (path, body) => {
      if (path === '/api/air/topics') return { state: 'ready', groups: [{ name: 'Build', ids: ['t4'] }], ungrouped: [] };
      assert.equal(path, '/api/air/groups');
      if (body) {
        if (blocked) throw new Error('unavailable');
        if (body.revision !== data.revision) throw Object.assign(new Error(), { code: 'group_conflict' });
        data = { revision: data.revision + 1, folders: structuredClone(body.folders) };
      }
      return structuredClone(data);
    },
    ...options,
  });
  return { create, storage, notices, window, block: value => { blocked = value; } };
}

function element(text, handler) {
  return {
    text, onclick: handler,
    children: [], dataset: {}, classList: { add() {} },
    append(...nodes) { this.children.push(...nodes); },
    replaceChildren(...nodes) { this.children = nodes; },
    setAttribute(key, value) { this[key] = value; },
    getBoundingClientRect() { return {}; },
    contains() { return false; }, querySelector() { return null; },
    showModal() {}, close() { this.closed = true; }, focus() {}, select() {},
  };
}

test('opening the group board renders navigation before and after folders and topics load', async () => {
  const { create, storage } = board();
  storage.delete('air:task-folder-selection');
  const nav = element();
  nav.contains = () => false;
  nav.querySelector = () => nav.children.find(node => node['aria-pressed'] === 'true');
  const groups = create({ make: element, action: element, active: () => true });
  const data = { cursor: 'g:1', tasks: [{ id: 't4' }] };
  groups.render(nav, [], data);
  assert.equal(nav.querySelector().title, 'airAdminAllTasks');
  await new Promise(setImmediate);
  groups.render(nav, [], data);
  assert.ok(nav.children.some(node => node.children.some(button => button.title === 'Build')));
  assert.ok(nav.children.some(node => node.children.some(button => button.title === 'Design')));
});

test('personal and AI deletes require two confirmations and use all confirmed members', async () => {
  for (const personal of [true, false]) {
    const { create, storage, notices, window } = board();
    storage.clear();
    const dialogs = window.document.body = element();
    const nav = element();
    const requests = [], prompts = [];
    const ids = Array.from({ length: 101 }, (_, i) => 'old' + i);
    const data = { cursor: 'g:1', tasks: [{ id: 't1', aiTopic: 'Build' }] };
    const groups = create({
      make: element, action: element, active: () => true,
      api: async (path, body) => {
        if (path === '/api/air/groups') return { revision: 3, folders };
        if (path === '/api/air/topics') return { state: 'ready', groups: [{ name: 'Build', ids: ['t1', ...ids] }], ungrouped: ['u'] };
        requests.push([path, JSON.parse(JSON.stringify(body))]);
        return { revision: personal ? 4 : 3, folders: personal ? [folders[1]] : folders,
          deleted: body.taskIds, skipped: [] };
      },
    });
    groups.render(nav, [{ id: 'project' }], data);
    await new Promise(setImmediate);
    groups.render(nav, [{ id: 'project' }], data);
    const buttons = nav.children.flatMap(n => n.children);
    assert.equal(buttons.filter(b => b.title === 'airGroupDeleteLabel').length, 1);
    let remove = buttons.find(b => b.title === 'airGroupDeleteLabel');
    if (personal) {
      buttons.find(b => b.title === 'airGroupManage').onclick();
      const form = dialogs.children[0].children[0];
      remove = form.children.flatMap(n => n.children).find(b => b.text === 'airGroupDelete');
    }
    window.confirm = key => { prompts.push(key); return key !== 'airGroupFinalConfirm'; };
    await remove.onclick();
    assert.deepEqual(prompts, ['airGroupConfirm', 'airGroupFinalConfirm']);
    assert.equal(requests.length, 0);
    window.confirm = () => true;
    await remove.onclick();
    assert.deepEqual(requests, [['/api/air/groups/delete', {
      groupId: personal ? 'folder:1' : 'topic:build', taskIds: personal ? ['t1', 't2'] : ids,
      revision: 3, confirmed: true,
    }]]);
    assert.deepEqual(notices, ['airGroupDeleted']);
    groups.render(nav, [], data);
    assert.ok(!nav.children.flatMap(n => n.children).some(b => b.title === (personal ? 'Design' : 'Build')));
  }
});

test('a stale topic requires fresh confirmation and protected members remain visible', async () => {
  const { create, storage, window, notices } = board();
  storage.clear();
  const nav = element();
  const data = { cursor: 'g:1', tasks: [] };
  const snapshot = { revision: 2, folders: [] };
  let calls = 0;
  const groups = create({
    make: element, action: element, active: () => true,
    t: (key, args) => key === 'airGroupSkipped' ? [args.n, args.left, args.reason].join('/') : key,
    api: async path => {
      if (path === '/api/air/groups') return snapshot;
      if (path === '/api/air/topics') return { state: 'ready', groups: [{ name: 'Docs', ids: ['a', 'b'] }], ungrouped: [] };
      if (++calls === 1) throw Object.assign(new Error(), { code: 'group_conflict' });
      return { ...snapshot, deleted: ['a'], skipped: [{ id: 'b', reason: 'task_busy' }] };
    },
  });
  window.confirm = () => true;
  groups.render(nav, [], data);
  await new Promise(setImmediate);
  const buttons = () => nav.children.flatMap(n => n.children);
  for (let i = 0; i < 2; i++) {
    groups.render(nav, [], data);
    await buttons().find(b => b.title === 'airGroupDeleteLabel').onclick();
    assert.equal(calls, i + 1);
  }
  groups.render(nav, [], data);
  buttons().find(b => b.title === 'Docs').onclick();
  assert.deepEqual([...groups.selected().ids], ['b']);
  assert.deepEqual(notices, ['airGroupChanged', '1/1/airErrTaskBusy']);
});

test('legacy folders migrate once, stale clients refresh and failed saves preserve membership', async () => {
  const { create, storage, block, notices } = board();
  const groups = create();
  block(true);
  await groups.refresh();
  assert.ok(storage.has('air:task-folders'));
  block(false);
  await groups.refresh();
  assert.ok(!storage.has('air:task-folders'));
  const other = create();
  await other.refresh();
  await groups.add('t4', groups.selected().id);
  await groups.remove('t2');
  await other.add('t6', 'folder:1');
  assert.deepEqual([...other.selected().ids], ['t4', 't1']);
  block(true);
  await groups.add('t5', groups.selected().id);
  assert.deepEqual([...groups.selected().ids], ['t4', 't1']);
  assert.deepEqual(notices, ['airGroupConflict', 'airGroupSaveFailed']);
});

test('late results cannot replace a new snapshot and cached members yield to live rows', async () => {
  const groups = board().create();
  await groups.refresh();
  const data = { cursor: 'g:1', tasks: [{ id: 't1' }, { id: 'other' }] };
  let finish, paints = 0;
  const redraw = () => { paints++; };
  const memberList = api => groups.members(data, api, redraw);
  assert.ok(memberList(() => new Promise(resolve => { finish = resolve; })).loading);
  data.cursor = 'g:2';
  const live = memberList(async path => {
    assert.equal(new URL(path, 'http://test').searchParams.get('ids'), 't2');
    return { tasks: [{ id: 't2', title: 'new' }] };
  });
  assert.equal(live.tasks.length, 1);
  finish({ tasks: [{ id: 't2', title: 'old' }] });
  await new Promise(setImmediate);
  assert.equal(paints, 1);
  assert.equal(memberList().tasks[1].title, 'new');
  data.tasks.push({ id: 't2', title: 'current' });
  assert.equal(memberList().tasks[1].title, 'current');
  data.tasks = [];
  assert.deepEqual([...memberList().tasks].map(t => t.id), ['t1', 't2']);
  data.cursor = 'g:3';
  assert.equal(memberList(async () => ({ tasks: [{ id: 't1' }] })).tasks.length, 2);
  await new Promise(setImmediate);
  assert.deepEqual([...memberList().tasks].map(t => t.id), ['t1']);
});

test('AI topics spanning different workspaces yield to personal moves, including while a job runs', () => {
  const response = { groups: [
    { name: 'Research', ids: ['t1', 't4', 't5'] }, { name: 'Other', ids: ['t2'] },
  ], ungrouped: ['t3', 't6'] };
  const before = topicFolders(response, folders, 'Waiting');
  assert.deepEqual(before, [
    { id: 'topic:research', name: 'Research', ids: ['t4', 't5'] },
    { id: 'topic:', name: 'Waiting', ids: ['t6'] },
  ]);
  const moved = move(folders, 't5', 'folder:1');
  assert.deepEqual(topicFolders(response, moved, 'Waiting')[0].ids, ['t4']);
  assert.deepEqual(topicFolders(response, move(moved,'t5',''), 'Waiting'), before);
});

test('live title assignments join an existing topic or open a new one before the next batch', () => {
  const stale = { groups: [{ name: 'Old', ids: ['t7', 't9'] }, { name: 'Orders', ids: ['t6'] }], ungrouped: ['t8'] };
  const live = [
    { id: 't7', title: 'Export records', aiTopic: 'Orders' },
    { id: 't8', title: 'Track outreach', aiTopic: 'Creators' },
    { id: 't9', status: 'archived', aiTopic: 'Old' },
    { id: 't1', aiTopic: 'Orders' },
  ];
  assert.deepEqual(topicFolders(stale, folders, 'Waiting', live), [
    { id: 'topic:orders', name: 'Orders', ids: ['t7', 't6'] },
    { id: 'topic:creators', name: 'Creators', ids: ['t8'] },
  ]);
});

test('automatic topic jobs are serialized, pause when hidden and resume without extra inference', async () => {
  const timers = [], calls = [];
  let active = true;
  const states = ['pending', 'busy', 'pending', 'ready'];
  const controller = topicSync({
    api: async (path, body) => {
      assert.equal(path, '/api/air/topics');
      calls.push(body === undefined ? 'read' : 'infer');
      return { state: states.shift(), groups: [], ungrouped: [] };
    },
    schedule: fn => timers.push(fn), active: () => active, repaint() {},
  });
  const initial = controller.sync('a');
  controller.sync('a');
  await initial;
  controller.sync('a');
  assert.deepEqual(calls, ['read']);
  active = false;
  timers.shift()();
  assert.equal(calls.length, 1);
  active = true;
  await controller.sync('a');
  while (timers.length) {
    timers.shift()();
    await new Promise(setImmediate);
  }
  assert.equal(controller.result().state, 'ready');
  controller.sync('a');
  assert.deepEqual(calls, ['read', 'infer', 'infer', 'infer']);
  assert.equal(timers.length, 0);
  controller.sync('b');
  assert.equal(timers.length, 1);
});

test('unconfigured model, errors and retry retain existing topics without a retry loop', async () => {
  const groups = [{ name: 'UI', ids: ['t1'] }];
  let calls = 0;
  const controller = topicSync({
    api: async () => {
      calls++;
      if (calls === 2) throw new Error('offline');
      return { state: calls === 1 ? 'disabled' : 'ready', groups, ungrouped: [] };
    },
    active: () => true, repaint() {}, schedule: () => assert.fail('unexpected retry'),
  });
  await controller.sync('a');
  assert.equal(controller.result().state, 'disabled');
  controller.invalidate();
  await controller.sync('a');
  assert.equal(controller.result().state, 'failed');
  assert.deepEqual(controller.result().groups, groups);
  controller.sync('b');
  assert.equal(calls, 2);
  controller.refresh();
  await new Promise(setImmediate);
  assert.equal(controller.result().state, 'ready');
});

test('custom clustering overrides inline aiTopic and recluster posts strategy without immediate inference', async () => {
  const overridden = topicFolders(
    { overrideInline: true, groups: [{ name: '开发实现', ids: ['t7'] }], ungrouped: [] },
    folders,
    'Waiting',
    [{ id: 't7', title: 'Export records', aiTopic: 'Orders' }],
  );
  assert.deepEqual(overridden, [{ id: 'topic:开发实现', name: '开发实现', ids: ['t7'] }]);
  const calls = [];
  const controller = topicSync({
    api: async (path, body) => {
      calls.push({ path, body });
      return { state: 'pending', remaining: 2, groups: [], ungrouped: [] };
    },
    active: () => true,
    repaint() {},
    schedule: () => 1,
  });
  const ok = await controller.recluster({ presetId: 'stage', customPrompt: '' });
  assert.equal(ok, true);
  assert.deepEqual(calls, [{
    path: '/api/air/topics',
    body: { presetId: 'stage', customPrompt: '', recluster: true, infer: false },
  }]);
});

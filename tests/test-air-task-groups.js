'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const { readFolders, move, fetchMembers } = require('../public/air-task-groups');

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
  let blocked = false;
  const notices = [];
  const window = {
    addEventListener() {},
    localStorage: {
      getItem: key => storage.get(key),
      setItem(key, value) { if (blocked) throw new Error('unavailable'); storage.set(key, value); },
    },
  };
  vm.runInNewContext(fs.readFileSync(require.resolve('../public/air-task-groups'), 'utf8'), { window, URLSearchParams });
  const create = () => window.MultiCCAirTaskGroups.create({
    t: key => key, repaint() {}, notice: msg => notices.push(msg),
  });
  return { create, storage, notices, block: () => { blocked = true; } };
}

test('task creation, deletion and selection persist, with failed storage writes rolled back', () => {
  const { create, block, notices } = board();
  const groups = create();
  groups.add('t4', groups.selected().id);
  groups.remove('t2');
  assert.deepEqual([...create().selected().ids], ['t4', 't1']);
  block();
  groups.add('t5', groups.selected().id);
  assert.deepEqual([...groups.selected().ids], ['t4', 't1']);
  assert.deepEqual(notices, ['airGroupSaveFailed']);
});

test('late results cannot replace a new snapshot and cached members yield to live rows', async () => {
  const groups = board().create();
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

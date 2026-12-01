'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');

const { createTaskRelations } = require('../src/native/binding').getTaskRelations();
const { createTaskGraphRoutes } = require('../src/native/binding').taskGraphRoutes;


function setup(t) {
  const store = require('../src/native/binding').taskShellPorts.store.createTaskShellStore(':memory:');
  t.after(() => store.close());
  store.set('shell', 'sh_1', { id: 'sh_1', dirId: 'dir_1', sourceSessionId: 'conv-1' });
  for (const id of ['tsk_a', 'tsk_b', 'tsk_c']) {
    store.set('task', id, { id, dirId: 'dir_1', title: id.slice(-1).toUpperCase(), sessionId: `s-${id}` });
    // A relation is between two tasks of one conversation, so both need a link.
    store.set('link', `sh_1:${id}`, { shellId: 'sh_1', taskId: id });
  }
  store.set('task', 'tsk_other', { id: 'tsk_other', dirId: 'dir_2', title: 'Other', sessionId: 's-other' });
  store.set('task', 'tsk_unlinked', { id: 'tsk_unlinked', dirId: 'dir_1', title: 'U', sessionId: 's-u' });
  const changed = [];
  const relations = createTaskRelations({ store, taskTitle: id => store.get('task', id)?.title || null,
    onChanged: id => changed.push(id) });
  return { store, relations, changed };
}

test('a relation is an audited edge and replays under the same operation id', t => {
  const { store, relations, changed } = setup(t);
  const created = relations.create('sh_1', { fromTaskId: 'tsk_a', toTaskId: 'tsk_b', clientMsgId: 'm1' });
  assert.equal(created.created, true);
  assert.equal(created.relation.kind, 'related');
  assert.equal(created.relation.fromTitle, 'A');
  assert.equal(created.relation.toTitle, 'B');
  // The graph has to be able to tell a user-confirmed edge from a derived one.
  assert.equal(created.relation.provenance, 'user');
  assert.equal(created.relation.confirmed, true);
  assert.equal(created.relation.revision, 1);
  const replay = relations.create('sh_1', { fromTaskId: 'tsk_a', toTaskId: 'tsk_b', clientMsgId: 'm1' });
  assert.equal(replay.created, false);
  assert.equal(replay.relation.id, created.relation.id);
  assert.equal(relations.list('sh_1').length, 1);
  assert.equal(changed.length, 1, 'a replay does not notify twice');
  // The same pair can also be declared as one group; the two edges coexist.
  const grouped = relations.create('sh_1', { kind: 'group', fromTaskId: 'tsk_a', toTaskId: 'tsk_b', clientMsgId: 'm2' });
  assert.equal(grouped.relation.kind, 'group');
  assert.equal(relations.list('sh_1').length, 2);
  // An operation id is a promise about one change, not a reusable key.
  assert.throws(() => relations.create('sh_1', { kind: 'group', fromTaskId: 'tsk_a', toTaskId: 'tsk_c', clientMsgId: 'm2' }),
    { code: 'idempotency_conflict' });
  assert.equal(store.list('relation').length, 2);
});

test('relations refuse self-edges, foreign projects, unlinked tasks and unknown tasks', t => {
  const { relations } = setup(t);
  assert.throws(() => relations.create('sh_1', { fromTaskId: 'tsk_a', toTaskId: 'tsk_a', clientMsgId: 'm1' }), { code: 'invalid_input' });
  assert.throws(() => relations.create('sh_1', { fromTaskId: 'tsk_a', toTaskId: 'tsk_other', clientMsgId: 'm2' }), { code: 'project_mismatch' });
  assert.throws(() => relations.create('sh_1', { fromTaskId: 'tsk_a', toTaskId: 'tsk_missing', clientMsgId: 'm3' }), { code: 'task_not_found' });
  // Same project but not part of this conversation: list(shellId) must not leak it.
  assert.throws(() => relations.create('sh_1', { fromTaskId: 'tsk_a', toTaskId: 'tsk_unlinked', clientMsgId: 'm3b' }), { code: 'task_not_linked' });
  assert.throws(() => relations.create('sh_1', { kind: 'owner', fromTaskId: 'tsk_a', toTaskId: 'tsk_b', clientMsgId: 'm4' }), { code: 'invalid_input' });
  assert.throws(() => relations.create('sh_missing', { fromTaskId: 'tsk_a', toTaskId: 'tsk_b', clientMsgId: 'm5' }), { code: 'task_shell_not_found' });
  assert.throws(() => relations.create('sh_1', { fromTaskId: 'tsk_a', toTaskId: 'tsk_b', clientMsgId: 'bad id!' }), { code: 'invalid_input' });
});

test('removing a relation restores the graph without touching attribution', t => {
  const { store, relations } = setup(t);
  const created = relations.create('sh_1', { kind: 'group', fromTaskId: 'tsk_a', toTaskId: 'tsk_b', clientMsgId: 'm1' });
  const removed = relations.remove('sh_1', { relationId: created.relation.id, clientMsgId: 'm2' });
  assert.equal(removed.removed, true);
  assert.deepEqual(relations.list('sh_1'), []);
  assert.equal(store.list('relation').length, 0);
  assert.equal(store.list('turn-attr').length, 0, 'relating never rewrites turn attribution');
  assert.equal(store.get('task', 'tsk_a').sessionId, 's-tsk_a', 'and never moves an execution');
  // A retry of the *same* request is a replay, not a 404: a lost response must
  // not be indistinguishable from "somebody else removed it".
  const replayed = relations.remove('sh_1', { relationId: created.relation.id, clientMsgId: 'm2' });
  assert.equal(replayed.removed, true);
  assert.equal(replayed.replayed, true);
  // A different request id for an already-removed edge is still a 404.
  assert.throws(() => relations.remove('sh_1', { relationId: created.relation.id, clientMsgId: 'm3' }), { code: 'relation_not_found' });
});

test('the graph draws source and relation edges that carry no ownership', () => {
  const board = { tasks: { tsk_a: { id: 'tsk_a', title: 'A', dirId: 'dir_1' } }, taskGroups: {}, modules: {} };
  const shellState = {
    shells: [{ id: 'sh_1', sourceSessionId: 'conv-1', dirId: 'dir_1', currentTaskId: 'tsk_a', archivedAt: 0 }],
    tasks: [
      { id: 'tsk_a', dirId: 'dir_1', title: 'A', sessionId: 's-1', ownerShellId: 'sh_1', ready: true },
      { id: 'tsk_b', dirId: 'dir_1', title: 'B', sessionId: 's-2', ownerShellId: 'sh_1', ready: true,
        separatedFromTaskId: 'tsk_a', independentFrom: { sessionId: 's-2' } },
      { id: 'tsk_c', dirId: 'dir_1', title: 'C', sessionId: 's-3', ownerShellId: 'sh_1', ready: true,
        forkedFromTaskId: 'tsk_a' },
    ],
    links: [{ shellId: 'sh_1', taskId: 'tsk_a' }],
    relations: [{ id: 'rel_1', shellId: 'sh_1', kind: 'related', fromTaskId: 'tsk_b', toTaskId: 'tsk_c' }],
  };
  const routes = createTaskGraphRoutes({
    getBoard: () => board, taskGraphData: () => shellState,
    getRecord: id => (id === 'conv-1' ? { label: 'Conversation' } : null),
    directories: { get: id => (id === 'dir_1' ? { name: 'Project' } : null) },
    now: () => 0,
  });
  const graph = routes.buildTaskGraph('all');
  const types = graph.edges.map(edge => `${edge.source}->${edge.target}:${edge.type}`);
  assert.ok(types.includes('tsk_b->tsk_a:split_from'), `missing split edge in ${types.join(', ')}`);
  assert.ok(types.includes('tsk_c->tsk_a:fork_from'), `missing fork edge in ${types.join(', ')}`);
  assert.ok(types.includes('tsk_b->tsk_c:related'), `missing relation edge in ${types.join(', ')}`);
  const provenance = graph.edges.map(edge => `${edge.type}:${edge.provenance}`);
  assert.ok(provenance.includes('related:user'), `the user relation lost its provenance in ${provenance.join(', ')}`);
  assert.ok(provenance.includes('split_from:derived'), `a derived edge must not claim user intent in ${provenance.join(', ')}`);
  const b = graph.nodes.find(node => node.id === 'tsk_b');
  assert.equal(b.independentFromSessionId, 's-2');
  assert.equal(b.parentTaskId, null, 'a source edge is not a parent edge');
});

test('关系列表、标题和幂等通知的时序与冻结版一致', () => {
  const frozen = require('./helpers/legacy-relations').createTaskRelations;
  const marker = Symbol('关系'), title = {};
  function trace(create, created, removed, replayed) {
    const events = [], relation = { fromTaskId: 'a', toTaskId: 'b', [marker]: 7 };
    const store = { rule(req) {
      events.push([this === store, req]);
      return req.action === 'relationList' ? [relation] : { created, removed, replayed, relation, [marker]: title };
    } };
    const api = create({ store, now: () => { events.push('now'); return 42; },
      taskTitle: id => { events.push(['title', id]); return id === 'a' ? title : ''; },
      onChanged: id => { events.push(['change', id]); throw Error('通知失败'); } });
    assert.ok(Object.isFrozen(api.KINDS)); assert.deepEqual(api.KINDS, ['related', 'group']);
    const result = [api.create('s'), api.remove('s', null), api.list('s')];
    assert.equal(result[0].relation.fromTitle, title);
    assert.equal(result[0][marker], title);
    return { events, result };
  }
  for (const created of [false, true]) for (const removed of [false, true]) for (const replayed of [false, true]) {
    assert.deepEqual(trace(createTaskRelations, created, removed, replayed), trace(frozen, created, removed, replayed));
  }
});

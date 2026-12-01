'use strict';

const assert = require('node:assert/strict');
const test = require('node:test');

const {
  createTaskGraphRoutes,
  assertTaskGraphDeps,
} = require('../src/native/binding').taskGraphRoutes;

// ── 测试夹具 ─────────────────────────────────────────────────────────────

// GET /api/task-graph is answered by the Rust front door (dirId decoding,
// `dirId=` meaning all, `meta.durationMs` placement in
// native/gateway/src/app/task_routes.rs). The native addon owns the aggregation, which the
// front door calls as the `task-graph` host operation (buildHostGraph).
function invoke(routes, query = {}) {
  const result = routes.buildHostGraph(query.dirId);
  if (result.reply) return { statusCode: result.reply.status, body: result.reply.body };
  return { statusCode: 200, body: result.graph };
}

function fixture({ board = {}, shell = {}, records = new Map() } = {}) {
  const emptyBoard = {
    tasks: {}, modules: {}, taskGroups: {}, deletedTaskIds: [],
    ...board,
  };
  let clock = 1000;
  const deps = {
    getBoard: () => emptyBoard,
    taskGraphData: () => shell,
    getRecord: id => records.get(id) || null,
    directories: new Map([
      ['d1', { id: 'd1', name: '项目一' }],
      ['d2', { id: 'd2', name: '项目二' }],
    ]),
    now() { clock += 7; return clock; },
  };
  const routes = createTaskGraphRoutes(deps);
  return { routes, deps };
}

// ── 依赖校验 ─────────────────────────────────────────────────────────────

test('task graph route dependencies are asserted', () => {
  assert.throws(() => assertTaskGraphDeps(null), TypeError);
  assert.throws(() => assertTaskGraphDeps({ getBoard() {}, getRecord() {}, directories: new Map(), now() {} }),
    /taskGraphData/);
  assert.throws(() => assertTaskGraphDeps({ getBoard() {}, taskGraphData() {}, getRecord() {}, directories: new Map() }),
    /now/);
});

// ── 节点聚合：board 卡片 + shell 持久任务按 taskId 合并 ───────────────────

test('merges board cards and shell tasks into one node per taskId', () => {
  const { routes } = fixture({
    board: {
      tasks: {
        tsk_a: { id: 'tsk_a', title: '五层记忆体系', moduleId: 'm1', status: 'active',
          chatSessionId: 'sess_a', updatedAt: 10, refs: [{ sessionId: 's' }] },
        tsk_pending: { id: 'tsk_pending', title: '待归类的新活', moduleId: 'm_cls', status: 'active' },
      },
      modules: {
        m1: { id: 'm1', name: '记忆系统', source: 'ai', dirId: 'd1' },
        m_cls: { id: 'm_cls', name: '待归类', source: 'classify', dirId: 'd1' },
      },
    },
    shell: {
      tasks: [
        { id: 'tsk_a', dirId: 'd1', sessionId: 'sess_a', title: '五层记忆体系（归因改名）',
          ownerShellId: 'sh_1', ready: true, createdAt: 5, parentTaskId: 'tsk_root' },
        { id: 'tsk_root', dirId: 'd1', sessionId: 'task_root', title: '总任务',
          ownerShellId: 'sh_1', ready: true, createdAt: 1 },
      ],
      shells: [{ id: 'sh_1', dirId: 'd1', sourceSessionId: 'src_1', currentTaskId: 'tsk_a' }],
      links: [
        { shellId: 'sh_1', taskId: 'tsk_a' },
        { shellId: 'sh_1', taskId: 'tsk_root' },
      ],
    },
    records: new Map([
      ['sess_a', { id: 'sess_a', taskState: { classifyState: 'P', goal: '落地五层记忆', phase: 'implement' } }],
    ]),
  });

  const response = invoke(routes);
  assert.equal(response.statusCode, 200);
  const nodes = response.body.nodes;
  const byId = new Map(nodes.map(n => [n.id, n]));

  const a = byId.get('tsk_a');
  assert.ok(a, 'board+shell 合并为一个节点');
  assert.deepEqual(a.sources.sort(), ['board', 'shell']);
  assert.equal(a.classifyState, 'P');
  assert.equal(a.goal, '落地五层记忆');
  assert.equal(a.parentTaskId, 'tsk_root');
  assert.equal(a.provisional, false);
  assert.equal(a.canonical, true);

  // classify-pending 模块里的卡片是 provisional（身份未锁）。
  const pending = byId.get('tsk_pending');
  assert.equal(pending.provisional, true);
  assert.equal(pending.canonical, false);

  // shell 任务未 ready 也是 provisional。
  // （下一条测试覆盖。）

  // 壳节点存在并带 label。
  const shellNode = byId.get('sh_1');
  assert.ok(shellNode);
  assert.equal(shellNode.kind, 'shell');
  assert.equal(shellNode.degree, 2);

  // 边：parent + 两条 shell-link。
  const edges = response.body.edges;
  assert.ok(edges.some(e => e.type === 'parent' && e.source === 'tsk_a' && e.target === 'tsk_root'));
  assert.ok(edges.some(e => e.type === 'shell-link' && e.source === 'tsk_a' && e.target === 'sh_1'));
  assert.ok(edges.some(e => e.type === 'shell-link' && e.source === 'tsk_root' && e.target === 'sh_1'));
});

test('unready shell tasks are provisional; board-only tasks stay canonical', () => {
  const { routes } = fixture({
    shell: {
      tasks: [{ id: 'tsk_new', dirId: 'd1', sessionId: 'task_new', title: '刚 fork 的新任务', ready: false }],
      shells: [],
      links: [],
    },
  });
  const response = invoke(routes);
  const node = response.body.nodes.find(n => n.id === 'tsk_new');
  assert.equal(node.provisional, true);
});

// ── 边类型：group / merged ────────────────────────────────────────────────

test('draws group fan-out and merge alias edges', () => {
  const { routes } = fixture({
    board: {
      tasks: {
        tsk_root: { id: 'tsk_root', title: '根任务', moduleId: 'm1', dirId: 'd1' },
        tsk_kid: { id: 'tsk_kid', title: '同组子任务', moduleId: 'm1', dirId: 'd1' },
        tsk_dup: { id: 'tsk_dup', title: '重复任务', moduleId: 'm1', dirId: 'd1', mergedInto: 'tsk_root' },
      },
      modules: { m1: { id: 'm1', name: '模块', source: 'ai', dirId: 'd1' } },
      taskGroups: { g1: { id: 'g1', rootTaskId: 'tsk_root', taskIds: ['tsk_root', 'tsk_kid'] } },
    },
  });
  const response = invoke(routes);
  const edges = response.body.edges;
  assert.ok(edges.some(e => e.type === 'group' && e.source === 'tsk_root' && e.target === 'tsk_kid'),
    'group root→member');
  assert.equal(edges.some(e => e.type === 'group' && e.source === 'tsk_root' && e.target === 'tsk_root'), false,
    '不自环');
  assert.ok(edges.some(e => e.type === 'merged' && e.source === 'tsk_dup' && e.target === 'tsk_root'),
    'merged 别名边');
  const kid = response.body.nodes.find(n => n.id === 'tsk_kid');
  assert.equal(kid.groupId, 'g1');
});

// ── 目录过滤与元数据 ──────────────────────────────────────────────────────

test('filters by dirId, drops unlinked shells, and reports project meta', () => {
  const { routes } = fixture({
    board: {
      tasks: {
        tsk_a: { id: 'tsk_a', title: '项目一的任务', moduleId: 'm1' },
        tsk_b: { id: 'tsk_b', title: '项目二的任务', moduleId: 'm2' },
      },
      modules: {
        m1: { id: 'm1', name: '一', source: 'ai', dirId: 'd1' },
        m2: { id: 'm2', name: '二', source: 'ai', dirId: 'd2' },
      },
    },
    shell: {
      tasks: [{ id: 'tsk_a', dirId: 'd1', sessionId: 's', title: '项目一的任务', ready: true }],
      shells: [
        { id: 'sh_1', dirId: 'd1', sourceSessionId: 'src1' },
        { id: 'sh_empty', dirId: 'd2', sourceSessionId: 'src2' },
      ],
      links: [{ shellId: 'sh_1', taskId: 'tsk_a' }],
    },
  });

  const all = invoke(routes);
  assert.equal(all.body.meta.dirId, 'all');
  assert.ok(all.body.nodes.some(n => n.id === 'tsk_a'));
  assert.ok(all.body.nodes.some(n => n.id === 'tsk_b'));
  // projects 元数据按目录统计任务数，带目录名。
  const p1 = all.body.meta.projects.find(p => p.dirId === 'd1');
  assert.deepEqual(p1, { dirId: 'd1', count: 1, name: '项目一' });

  const filtered = invoke(routes, { dirId: 'd1' });
  const ids = filtered.body.nodes.map(n => n.id);
  assert.deepEqual(ids.sort(), ['sh_1', 'tsk_a'], 'd2 的任务与未链接的壳都被裁掉');
  assert.equal(filtered.body.meta.dirId, 'd1');
  assert.equal(filtered.body.meta.edgeCount, 1);
});

test('empty stores render an empty but valid graph', () => {
  const { routes } = fixture();
  const response = invoke(routes);
  assert.equal(response.statusCode, 200);
  assert.deepEqual(response.body.nodes, []);
  assert.deepEqual(response.body.edges, []);
  assert.equal(response.body.meta.nodeCount, 0);
  assert.equal(response.body.meta.taskCount, 0);
  // `meta.durationMs` 是前门对这次聚合的计时，插在 meta 末尾 —— 由
  // native/gateway/src/app/task_routes.rs 写入，原生聚合不带它。
  assert.equal('durationMs' in response.body.meta, false);
});

test('build failures are sanitized without leaking internals', () => {
  const { routes, deps } = fixture();
  // 换一个直接抛错（含敏感路径）的 getBoard —— 聚合失败由宿主端口变成已脱敏的
  // 500 回复，前门原样下发。
  deps.getBoard = () => { throw new Error('/Users/alice/.ssh/token=secret'); };
  const response = invoke(routes);
  assert.equal(response.statusCode, 500);
  assert.doesNotMatch(JSON.stringify(response.body), /alice|secret|\.ssh/);
  assert.ok(response.body.error);
});

// Independent pre-migration implementation, including independently frozen
// taskDirId/public-safety owners. Existing npm test entry runs these comparisons.
const frozenGraph = require('./helpers/frozen-batch30/task-graph');

test('native aggregation preserves frozen bytes, callback order and read-only inputs', () => {
  function run(create, size, filter) {
    const events = [];
    const board = { tasks: {}, modules: { m: { dirId: 'd1', source: 'classify' } },
      taskGroups: { g: { id: 'g', rootTaskId: 't0', taskIds: ['t0', 't1', 't2'] } }, deletedTaskIds: ['t2'] };
    const state = { tasks: [], shells: [{ id: 'sh', dirId: 'd1', sourceSessionId: 'src' }],
      links: [{ taskId: 't0', shellId: 'sh' }], relations: [] };
    for (let i = 0; i < size; i++) {
      const id = 't' + i;
      board.tasks[id] = { title: ' x😀 '.repeat(100), dirId: i % 2 ? 'd2' : 'd1',
        moduleId: i % 3 ? undefined : 'm', chatSessionId: 'c' + i, refs: [], updatedAt: i };
      state.tasks.push({ id, title: '', ready: i % 2 === 0, parentTaskId: 't0',
        forkedFromTaskId: 't1', separatedFromTaskId: 't2', createdAt: String(i) });
      state.relations.push({ fromTaskId: id, toTaskId: 't1', kind: 'group' });
    }
    const before = JSON.stringify([board, state]);
    const deps = {
      getBoard() { events.push(['board', this === deps]); return board; },
      taskGraphData() { events.push(['state', this === deps]); return state; },
      getRecord(id) { events.push(['record', id, this === deps]); return { label: '会话', taskState: { goal: '目标', phase: '执行', classifyState: 'P' } }; },
      directories: { get(id) { events.push(['dir', id, this === deps.directories]); return { name: '项目' }; } },
      now() { throw Error('aggregation must not read the clock'); },
    };
    const api = create(deps);
    assert.ok(Object.isFrozen(api));
    const result = api.buildTaskGraph(filter);
    assert.equal(typeof result.then, 'undefined');
    assert.equal(JSON.stringify([board, state]), before);
    return { bytes: JSON.stringify(result), events };
  }
  for (const size of [0, 4, 805]) for (const filter of [undefined, '', 'all', 'd1', 'missing']) {
    assert.deepEqual(run(createTaskGraphRoutes, size, filter), run(frozenGraph.createTaskGraphRoutes, size, filter));
  }
});

test('native graph preserves live dependency replacement and thrown-value identity', () => {
  function run(create) {
    const deps = { getBoard: () => ({}), taskGraphData: () => ({}), getRecord: () => null,
      directories: new Map(), now: () => 0 };
    const api = create(deps);
    const outputs = [];
    for (const thrown of [new Error('/Users/alice/.ssh/token=secret'), { message: 4 }, null, 'failure']) {
      deps.getBoard = () => { throw thrown; };
      let caught = false;
      try { api.buildTaskGraph(); } catch (error) { caught = true; assert.equal(error, thrown); }
      assert.ok(caught);
      outputs.push(api.buildHostGraph());
    }
    deps.getBoard = () => ({});
    outputs.push(api.buildHostGraph());
    return outputs;
  }
  assert.deepEqual(run(createTaskGraphRoutes), run(frozenGraph.createTaskGraphRoutes));
});

test('graph visits shells appended by record lookup and accepts BigInt archive timestamps', () => {
  function run(create) {
    const shells = [{ id: 'one', sourceSessionId: 'a', archivedAt: 0n }];
    const deps = {
      getBoard: () => ({ tasks: { task: {} } }),
      taskGraphData: () => ({
        shells,
        links: ['one', 'two'].map(shellId => ({ taskId: 'task', shellId })),
      }),
      getRecord(id) {
        if (id === 'a') shells.push({ id: 'two', sourceSessionId: 'b', archivedAt: 1n });
        return null;
      },
      directories: new Map(),
      now: () => 0,
    };
    return create(deps).buildTaskGraph().nodes.filter(n => n.kind === 'shell').map(n => [n.id, n.archived]);
  }
  const expected = [['one', false], ['two', true]];
  assert.deepEqual(run(frozenGraph.createTaskGraphRoutes), expected);
  assert.deepEqual(run(createTaskGraphRoutes), expected);
});

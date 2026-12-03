'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const os = require('node:os');
const { spawnSync } = require('node:child_process');

const ROOT = path.resolve(__dirname, '..');
const read = rel => fs.readFileSync(path.join(ROOT, rel), 'utf8');

test('员工宿主桥保留惰性数据目录、原生接收者和缺失导出的返回值', async () => {
  const { employeeStorePorts } = require('../src/native/binding').getNative();
  let root = '/first';
  const addon = {
    employeeGet(file, id) {
      assert.equal(this, addon);
      return id === 'bad-json' ? '-' : JSON.stringify({ file, id });
    },
    async employeeTaskDefaultsAsync(file, id, runtime) {
      return JSON.stringify({ file, id, runtime: JSON.parse(runtime) });
    },
  };
  const store = employeeStorePorts({ addon, dbPath: () => root });
  assert.deepEqual(store.get('emp'), { file: '/first', id: 'emp' });
  root = '/second';
  assert.deepEqual(await store.taskDefaultsAsync('emp', { model: 'x' }), {
    file: '/second', id: 'emp', runtime: { model: 'x' },
  });
  assert.equal(store.get('bad-json'), null);
  delete addon.employeeGet;
  assert.equal(store.get('emp'), null);
  assert.equal(store.epoch(), 0);
  assert.deepEqual(store.taskDefaults('emp'), { ok: false, code: 'employee_native_unavailable', status: 503 });
  assert.deepEqual(store.acquireLocks('t', 's', null), { ok: true, leases: [] });
  await assert.rejects(store.skillPolicy('emp'), TypeError);
});

test('员工宿主桥使用配置的数据目录定位数据库', t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'employee-path-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const child = spawnSync(process.execPath, ['-e',
    "const b=require('./src/native/binding'); const r=b.employeeStore.taskDefaults('emp_missing', {}); if(r.code !== 'employee_not_found') { console.error(JSON.stringify(r)); process.exit(1); }"],
  { cwd: ROOT, env: { ...process.env, MULTICC_DATA_DIR: dir }, encoding: 'utf8' });
  assert.equal(child.status, 0, child.stderr);
  assert.ok(fs.existsSync(path.join(dir, 'employees.sqlite')));
});

test('创建员工任务冻结岗位角色，并允许叠加临时角色', t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'employee-task-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const script = `
    const assert = require('node:assert/strict'); const path = require('node:path');
    const { DatabaseSync } = require('node:sqlite'); const b = require('./src/native/binding');
    b.employeeStore.taskDefaults('emp_missing', {});
    const db = new DatabaseSync(path.join(process.env.MULTICC_DATA_DIR, 'employees.sqlite'));
    db.prepare('INSERT INTO employees(id,name,role_prompt,created_at,updated_at) VALUES(?,?,?,?,?)').run('emp_1234567890123456','质检','核对证据',1,1); db.close();
    const cleanup = []; const f = require('./tests/helpers/task-shell').fixture({ after: fn => cleanup.push(fn) },
      { getDirectory: id => ({id}), unifiedAdmission:true });
    (async () => {
      const input = {dirId:'d1', title:'验货', clientMsgId:'employee-task', assigneeEmployeeId:'emp_1234567890123456'};
      const created = await f.runtime.createStandalone(input);
      const task = f.store.get('task', created.taskId);
      assert.equal(task.assigneeEmployeeId, input.assigneeEmployeeId); assert.equal(task.assigneeSnapshot.name, '质检');
      const role = f.runtime.roles.update(created.taskId, {expectedVersion:0, clientMsgId:'temporary', bindings:[{name:'临时',prompt:'记录批次'}]});
      assert.deepEqual(role.bindings.map(x => x.name), ['质检', '临时']); assert.equal(role.bindings[0].locked, true);
      assert.equal((await f.runtime.createStandalone(input)).taskId, created.taskId);
      await assert.rejects(f.runtime.createStandalone({...input, assigneeEmployeeId:null}), {code:'idempotency_conflict'});
      let failCreation = true;
      const f2 = require('./tests/helpers/task-shell').fixture({ after: fn => cleanup.push(fn) }, {
        getDirectory: id => ({id}), unifiedAdmission:true,
        createExecution: async () => { if (failCreation) throw new Error('temporary failure'); return {ok:true,baseline:null}; },
      });
      const pending = {...input, clientMsgId:'pending-before-archive'};
      await assert.rejects(f2.runtime.createStandalone(pending), /temporary failure/);
      const before = f2.store.list('task').find(task => task.assigneeEmployeeId === input.assigneeEmployeeId);
      const archive = new DatabaseSync(path.join(process.env.MULTICC_DATA_DIR, 'employees.sqlite'));
      archive.prepare('UPDATE employees SET archived_at=2, name=? WHERE id=?').run('已归档员工', input.assigneeEmployeeId); archive.close();
      assert.deepEqual(await f.runtime.createStandalone(input), created, 'a completed retry does not consult the changed employee');
      failCreation = false;
      const recovered = await f2.runtime.createStandalone(pending);
      assert.equal(recovered.taskId, before.id, 'failed materialization resumes the frozen task');
      assert.equal(f2.store.get('task', recovered.taskId).assigneeSnapshot.name, '质检');
      await assert.rejects(f.runtime.createStandalone({...input, clientMsgId:'new-after-archive'}), {code:'invalid_employee_input'});
    })().catch(e => { console.error(e); process.exitCode = 1; }).finally(() => cleanup.forEach(fn => fn()));`;
  const child = spawnSync(process.execPath, ['-e', script], {
    cwd: ROOT, env: { ...process.env, MULTICC_DATA_DIR: dir }, encoding: 'utf8', timeout: 30000,
  });
  assert.equal(child.status, 0, child.stderr);
});

test('员工改名和归档会刷新缓存中的任务卡，缺档案时回退快照', t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'employee-air-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const script = `
    const assert = require('node:assert/strict');
    const { DatabaseSync } = require('node:sqlite');
    const path = require('node:path');
    const b = require('./src/native/binding');
    b.employeeStore.taskDefaults('emp_missing', {});
    const db = new DatabaseSync(path.join(process.env.MULTICC_DATA_DIR, 'employees.sqlite'));
    db.prepare('INSERT INTO employees(id,name,avatar,created_at,updated_at) VALUES(?,?,?,?,?)').run('emp_1234567890123456','小林','🐱',1,1);
    const board = { tasks: { t1: { id:'t1', title:'任务', status:'active', assigneeEmployeeId:'emp_1234567890123456', assigneeSnapshot:{name:'原名',avatar:'👤'}, refs:[] } } };
    const cache = b.airCardCache.createAirCardCache({ mode:'on', verifyBudget:0 });
    const prepare = cache.prepareAsync, stamps = [];
    cache.prepareAsync = async (...args) => { const result = await prepare(...args); stamps.push([args[0].employeesEpoch, result.globalSignature]); return result; };
    const air = require('./tests/helpers/air-host').mountAir({
      getBoard: () => board, records: new Map(), directories: new Map(), clis: [],
      admission: { snapshot: () => ({workspaces:[],leases:[],budgets:{}}), capacityReason: () => null },
      shell: { taskAccessBatch: ts => new Map(ts.map(t => [t.id,{status:'active',readOnly:false}])) },
      registerSync() {}, send() {}, cardCache:cache
    });
    (async () => {
      const read = async () => (await air.snapshot()).json.tasks.find(t => t.id === 't1').assignee;
      assert.equal((await read()).name, '小林');
      db.prepare('UPDATE employees SET name=?, archived_at=? WHERE id=?').run('小李',2,'emp_1234567890123456');
      assert.equal(db.prepare('SELECT name FROM employees WHERE id=?').get('emp_1234567890123456').name, '小李');
      db.close();
      assert.equal(b.employeeStore.get('emp_1234567890123456').employee.name, '小李');
      await air.ok({op:'employees-changed'});
      const changed = await read(); assert.equal(changed.name, '小李', JSON.stringify(stamps)); assert.equal(changed.archived, true);
      const removeDb = new DatabaseSync(path.join(process.env.MULTICC_DATA_DIR, 'employees.sqlite'));
      removeDb.prepare('DELETE FROM employees WHERE id=?').run('emp_1234567890123456'); removeDb.close();
      await air.ok({op:'employees-changed'});
      assert.equal((await read()).name, '原名');
      await air.runtime.liveSync.close();
    })().catch(e => { console.error(e); process.exitCode = 1; });`;
  const child = spawnSync(process.execPath, ['-e', script], {
    cwd: ROOT, env: { ...process.env, MULTICC_DATA_DIR: dir }, encoding: 'utf8', timeout: 30000,
  });
  assert.equal(child.status, 0, child.stderr);
});

test('Web Air 路线 B 虚拟员工挂载点与现有任务主干共存', () => {
  const html = read('public/air.html');
  const admin = read('public/air-admin.js');
  const air = read('public/air.js');
  const empView = read('public/air-employees.js');
  const picker = read('public/air-employee-picker.js');

  assert.match(html, /id="employees"[^>]*data-air-view="employees"/);
  assert.ok(html.indexOf('src="air-employees.js"') < html.indexOf('src="air-admin.js"'));
  assert.ok(html.indexOf('src="air-employee-picker.js"') < html.indexOf('src="air-admin.js"'));
  assert.match(admin, /employees:\s*\[t\('airEmployees'\)/);
  assert.match(admin, /employees:\s*\{\s*module:\s*'MultiCCAirEmployees'\s*\}/);
  assert.match(admin, /console-task-assignee/);
  assert.match(air, /assigneeEmployeeId/);
  assert.match(air, /employees:\s*\[t\('airCrumbTools'\)/);
  assert.match(empView, /\/api\/employees/);
  assert.match(empView, /suggestions\/.*\/accept/);
  assert.match(empView, /locks\/release/);
  assert.match(picker, /quick-employee-pill/);
  assert.match(picker, /quick-role-pill/);
});

test('Rust 后端路线 B 契约（独立 employees.sqlite、无 Node 路由新增、核心模块齐全）', () => {
  const coreMod = read('native/core/src/employee_store/mod.rs');
  const leases = read('native/core/src/employee_store/leases.rs');
  const suggestions = read('native/core/src/employee_store/suggestions.rs');
  const gwMod = read('native/gateway/src/app/employees.rs');
  const paths = read('native/addon/src/app_paths.rs');
  const staticAssets = read('native/core/src/static_assets_routes.rs');

  assert.match(coreMod, /pub const FILE_NAME: &str = "employees\.sqlite"/);
  assert.match(coreMod, /pub fn build_skill_allowlist_hint/);
  assert.match(leases, /BTreeMap/);
  assert.match(leases, /hold_on_waiting/);
  assert.match(suggestions, /curated_memory::scan/);
  assert.match(gwMod, /Route::SuggestionAccept/);
  assert.match(gwMod, /Route::LocksRelease/);
  assert.match(paths, /employeesDbFile/);
  assert.match(staticAssets, /"employees"/);
});

test('已有独立任务可关联、幂等重试、忙碌拒绝与解除虚拟员工', t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'employee-assign-existing-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const script = `
    const assert = require('node:assert/strict');
    const path = require('node:path');
    const { DatabaseSync } = require('node:sqlite');
    const b = require('./src/native/binding');
    b.employeeStore.taskDefaults('emp_missing', {});
    const db = new DatabaseSync(path.join(process.env.MULTICC_DATA_DIR, 'employees.sqlite'));
    db.prepare('INSERT INTO employees(id,name,avatar,role_prompt,created_at,updated_at) VALUES(?,?,?,?,?,?)')
      .run('emp_1234567890123456', 'Multicc主程序员', '👨‍💻', '负责主线开发', 1, 1);
    db.prepare('INSERT INTO employees(id,name,avatar,role_prompt,created_at,updated_at,archived_at) VALUES(?,?,?,?,?,?,?)')
      .run('emp_archived12345678', '归档员工', '📦', '旧SOP', 1, 1, 2);
    db.close();
    const cleanup = [];
    const indexed = [];
    const synced = [];
    const f = require('./tests/helpers/task-shell').fixture({ after: fn => cleanup.push(fn) }, {
      getDirectory: id => ({ id }),
      unifiedAdmission: true,
      indexTask: task => { indexed.push({ ...task }); return { ok: true }; },
      syncSessionEmployee: (sid, empId, snap, ver) => {
        synced.push({ sid, empId, snap, ver });
        const rec = f.records.get(sid);
        if (rec) Object.assign(rec, { assigneeEmployeeId: empId, assigneeSnapshot: snap, employeeAssignmentVersion: ver });
      },
    });
    (async () => {
      const created = await f.runtime.createStandalone({ dirId: 'd1', title: '已有程序员会话', clientMsgId: 'existing-1' });
      const rec = f.records.get(created.sessionId);
      rec.rolePrompt = '负责主线开发';

      // 1. 关联已有任务到虚拟员工（并去重相同的原有角色）
      const assigned = await f.runtime.assignEmployee(created.taskId, { assigneeEmployeeId: 'emp_1234567890123456' });
      assert.equal(assigned.ok, true);
      assert.equal(assigned.unchanged, false);
      assert.equal(assigned.assigneeEmployeeId, 'emp_1234567890123456');
      assert.equal(assigned.assigneeSnapshot.name, 'Multicc主程序员');
      assert.equal(assigned.employeeAssignmentVersion, 1);
      assert.equal(assigned.roleBindings.bindings.length, 1);
      assert.equal(assigned.roleBindings.bindings[0].locked, true);
      assert.equal(f.records.get(created.sessionId).assigneeEmployeeId, 'emp_1234567890123456');
      assert.equal(indexed.at(-1).assigneeEmployeeId, 'emp_1234567890123456');
      assert.equal(synced.at(-1).ver, 1);

      const detail = await f.runtime.taskEntry(created.taskId, { includeMessages: false });
      assert.equal(detail.task.assigneeEmployeeId, 'emp_1234567890123456');

      // 2. 相同员工重复关联为幂等 no-op
      const again = await f.runtime.assignEmployee(created.taskId, { assigneeEmployeeId: 'emp_1234567890123456' });
      assert.equal(again.unchanged, true);
      assert.equal(again.employeeAssignmentVersion, 1);

      // 3. 运行中拒绝切换
      f.statuses.set(created.sessionId, { busy: true, turnId: 'turn-live' });
      await assert.rejects(f.runtime.assignEmployee(created.taskId, { assigneeEmployeeId: null }), { code: 'task_busy' });
      f.statuses.set(created.sessionId, { busy: false, turnId: null });

      // 4. 已归档员工拒绝关联
      await assert.rejects(f.runtime.assignEmployee(created.taskId, { assigneeEmployeeId: 'emp_archived12345678' }), { code: 'invalid_employee_input' });

      // 5. 解除关联同步清理 TaskStore、SessionRecord 与 TaskBoard
      const cleared = await f.runtime.assignEmployee(created.taskId, { assigneeEmployeeId: null });
      assert.equal(cleared.ok, true);
      assert.equal(cleared.assigneeEmployeeId, null);
      assert.equal(cleared.employeeAssignmentVersion, 2);
      assert.equal(cleared.roleBindings.bindings.length, 0);
      assert.equal(f.records.get(created.sessionId).assigneeEmployeeId, null);
      assert.equal(indexed.at(-1).assigneeEmployeeId, null);
    })().catch(e => { console.error(e); process.exitCode = 1; }).finally(() => cleanup.forEach(fn => fn()));`;
  const child = spawnSync(process.execPath, ['-e', script], {
    cwd: ROOT, env: { ...process.env, MULTICC_DATA_DIR: dir }, encoding: 'utf8', timeout: 30000,
  });
  assert.equal(child.status, 0, child.stderr);
});

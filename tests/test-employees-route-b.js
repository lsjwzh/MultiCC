'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const os = require('node:os');
const { spawnSync } = require('node:child_process');

const ROOT = path.resolve(__dirname, '..');
const read = rel => fs.readFileSync(path.join(ROOT, rel), 'utf8');

test('员工宿主桥使用配置的数据目录定位数据库', t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'employee-path-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const child = spawnSync(process.execPath, ['-e',
    "const b=require('./src/native/binding'); const r=b.employeeStore.taskDefaults('emp_missing', {}); if(r.code !== 'employee_not_found') { console.error(JSON.stringify(r)); process.exit(1); }"],
  { cwd: ROOT, env: { ...process.env, MULTICC_DATA_DIR: dir }, encoding: 'utf8' });
  assert.equal(child.status, 0, child.stderr);
  assert.ok(fs.existsSync(path.join(dir, 'employees.sqlite')));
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
    const air = require('./tests/helpers/air-host').mountAir({
      getBoard: () => board, records: new Map(), directories: new Map(), clis: [],
      admission: { snapshot: () => ({workspaces:[],leases:[],budgets:{}}), capacityReason: () => null },
      shell: { taskAccessBatch: ts => new Map(ts.map(t => [t.id,{status:'active',readOnly:false}])) }
    });
    (async () => {
      const read = async () => (await air.snapshot()).json.tasks.find(t => t.id === 't1').assignee;
      assert.equal((await read()).name, '小林');
      db.prepare('UPDATE employees SET name=?, archived_at=? WHERE id=?').run('小李',2,'emp_1234567890123456');
      const changed = await read(); assert.equal(changed.name, '小李'); assert.equal(changed.archived, true);
      db.prepare('DELETE FROM employees WHERE id=?').run('emp_1234567890123456');
      assert.equal((await read()).name, '原名');
      db.close();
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

test('任务指派与执行链接线（task-actions、context-plan、admission、Flutter 对齐）', () => {
  const actions = read('src/task-shell/task-actions.js');
  const ctxPlan = read('src/task-shell/context-plan.js');
  const admission = read('native/addon/src/workspace_admission/delivery.rs');
  const locks = read('native/addon/src/workspace_admission/employee_locks.rs');
  const admissionRuntime = read('native/addon/src/workspace_admission/mod.rs');
  const release = read('native/addon/src/workspace_admission/release.rs');
  const flutterAir = read('app/lib/services/air_service.dart');
  const flutterPanels = read('app/lib/widgets/air/air_panels.dart');

  assert.match(actions, /assigneeEmployeeId/);
  assert.match(actions, /employeeStore/);
  assert.match(ctxPlan, /employee:skills:/);
  assert.match(admission, /employee_locks::acquire/);
  assert.match(release, /employee_locks::release/);
  assert.match(admissionRuntime, /employee_locks::recover/);
  assert.match(locks, /store\.acquire_locks/);
  assert.match(flutterAir, /assigneeEmployeeId/);
  assert.match(flutterAir, /listEmployees/);
  assert.match(flutterPanels, /task\.assigneeEmployeeId/);
});

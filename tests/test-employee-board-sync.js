'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { mkRuntime } = require('./helpers/task-board-runtime');
const { createTaskBoardRuntime } = require('../src/native/binding').taskBoardRuntime;

test('任务板员工注册区分字段缺失与解绑，失败回滚且重放后可重载', t => {
  let fail = false;
  const f = mkRuntime({ atomicWriteJson: (file, value) => {
    if (fail) throw new Error('injected persistence failure');
    fs.writeFileSync(file, JSON.stringify(value));
  } });
  t.after(() => fs.rmSync(path.dirname(f.file), { recursive: true, force: true }));
  const base = { id:'tsk_emp', dirId:'dir-1', sessionId:'sess-1', title:'验货', createdAt:1 };
  const snapshot = { id:'emp_1', name:'小林', avatar:'🐱' };
  assert.equal(f.runtime.registerShellTask({ ...base, assigneeEmployeeId:'emp_1', assigneeSnapshot:snapshot, employeeAssignmentVersion:1 }).ok, true);
  assert.equal(f.runtime.registerShellTask(base).ok, true);
  assert.equal(f.runtime.getBoard().tasks.tsk_emp.assigneeEmployeeId, 'emp_1');
  assert.deepEqual(f.runtime.getBoard().tasks.tsk_emp.assigneeSnapshot, snapshot);
  const before = JSON.parse(fs.readFileSync(f.file, 'utf8'));
  const unassign = { ...base, assigneeEmployeeId:null, assigneeSnapshot:null, employeeAssignmentVersion:2 };
  fail = true;
  assert.equal(f.runtime.registerShellTask(unassign).error, 'persistence_failed');
  assert.equal(f.runtime.getBoard().tasks.tsk_emp.assigneeEmployeeId, 'emp_1');
  assert.deepEqual(JSON.parse(fs.readFileSync(f.file, 'utf8')), before);
  fail = false;
  assert.equal(f.runtime.registerShellTask(unassign).ok, true);
  assert.equal(f.runtime.registerShellTask(unassign).ok, true);
  const restored = createTaskBoardRuntime(f.deps).getBoard().tasks.tsk_emp;
  assert.equal(restored.assigneeEmployeeId, null);
  assert.equal(restored.assigneeSnapshot, null);
  assert.equal(restored.employeeAssignmentVersion, 2);
});

test('员工投影 CAS 保留并发写入，失败回滚，成功可从磁盘重放', t => {
  let fail = false;
  let race = false;
  const f = mkRuntime({ atomicWriteJson: (file, value) => {
    if (fail) throw new Error('injected persistence failure');
    fs.writeFileSync(file, JSON.stringify(value));
  } });
  t.after(() => fs.rmSync(path.dirname(f.file), { recursive: true, force: true }));
  const id = 'tsk_cas';
  assert.equal(f.runtime.registerShellTask({ id, dirId: 'dir-1', sessionId: 'sess-1', title: '核验', createdAt: 1 }).ok, true);
  const before = f.runtime.getEmployeeAssignmentTask(id);
  const after = { ...before, assigneeEmployeeId: 'emp_1', assigneeSnapshot: { id: 'emp_1' }, employeeAssignmentVersion: 1 };
  const original = JSON.parse(fs.readFileSync(f.file));
  fail = true;
  assert.equal(f.runtime.compareAndSetEmployeeAssignment(id, before, after).error, 'persistence_failed');
  assert.deepEqual(JSON.parse(fs.readFileSync(f.file)), original);
  assert.deepEqual(f.runtime.getEmployeeAssignmentTask(id), before);
  assert.equal(f.runtime.getBoard().tasks[id].assigneeEmployeeId ?? null, null);
  fail = false;

  const repo = f.deps.taskBoardRepository;
  const save = repo.save;
  repo.save = (value, expected, options) => {
    if (race && options.onConflict === 'reject') {
      race = false;
      const other = JSON.parse(fs.readFileSync(f.file));
      other.revision++;
      other.externalUpdate = true;
      fs.writeFileSync(f.file, JSON.stringify(other));
    }
    return save(value, expected, options);
  };
  race = true;
  assert.equal(f.runtime.compareAndSetEmployeeAssignment(id, before, after).error, 'board_cas_conflict');
  assert.equal(f.runtime.getBoard().tasks[id].assigneeEmployeeId ?? null, null);
  assert.equal(JSON.parse(fs.readFileSync(f.file)).externalUpdate, true);

  const fresh = createTaskBoardRuntime(f.deps);
  // 重新加载时任务板会规范化字段。完整旧值 CAS 必须在规范化结果
  // 持久化后才能继续，不能以员工字段相同掩盖其余记录不一致。
  const stale = fresh.getEmployeeAssignmentTask(id);
  const staleAfter = { ...stale, assigneeEmployeeId:'emp_1', assigneeSnapshot:{id:'emp_1'}, employeeAssignmentVersion:1 };
  assert.equal(fresh.compareAndSetEmployeeAssignment(id, stale, staleAfter).error, 'board_cas_conflict');
  assert.equal(fresh.registerShellTask({ id, dirId:'dir-1', sessionId:'sess-1', title:'核验', createdAt:1 }).ok, true);
  const reloaded = fresh.getEmployeeAssignmentTask(id);
  const recovered = { ...reloaded, assigneeEmployeeId:'emp_1', assigneeSnapshot:{id:'emp_1'}, employeeAssignmentVersion:1 };
  const result = fresh.compareAndSetEmployeeAssignment(id, reloaded, recovered);
  assert.equal(result.ok, true, JSON.stringify(result));
  assert.deepEqual(fresh.getEmployeeAssignmentTask(id).assigneeSnapshot, { id: 'emp_1' });
  assert.equal(fresh.compareAndSetEmployeeAssignment(id, reloaded, recovered).replayed, true);
  assert.equal(createTaskBoardRuntime(f.deps).getEmployeeAssignmentTask(id).employeeAssignmentVersion, 1);
});

test('员工任务板 CAS 比对完整旧值并隔离输入对象', t => {
  const f = mkRuntime();
  t.after(() => fs.rmSync(path.dirname(f.file), { recursive: true, force: true }));
  const id = 'tsk_alias';
  const task = { id, dirId:'dir-1', sessionId:'sess-1', title:'原名称', createdAt:1 };
  assert.equal(f.runtime.registerShellTask(task).ok, true);
  const before = f.runtime.getEmployeeAssignmentTask(id);
  const after = { ...before, assigneeEmployeeId:'emp_1', assigneeSnapshot:{id:'emp_1'}, employeeAssignmentVersion:1 };
  assert.equal(f.runtime.compareAndSetEmployeeAssignment(id, before, { ...after, title:'篡改' }).error, 'invalid_employee_assignment');
  assert.equal(f.runtime.registerShellTask({ ...task, ownerShellId:'shell-2' }).ok, true);
  assert.equal(f.runtime.compareAndSetEmployeeAssignment(id, before, after).error, 'board_cas_conflict');

  const live = f.runtime.getBoard().tasks[id];
  const expected = JSON.parse(JSON.stringify(live));
  const next = { ...live, assigneeEmployeeId:'emp_1', assigneeSnapshot:{id:'emp_1'}, employeeAssignmentVersion:1 };
  assert.equal(f.runtime.compareAndSetEmployeeAssignment(id, live, next).ok, true);
  assert.deepEqual(JSON.parse(JSON.stringify(live)), expected, '活动对象作为基线时不能被写入连带修改');
  assert.equal(f.runtime.compareAndSetEmployeeAssignment(id, live, next).replayed, true);
  next.assigneeSnapshot.id = 'external-change';
  assert.equal(f.runtime.getBoard().tasks[id].assigneeSnapshot.id, 'emp_1');
  assert.equal(f.runtime.getEmployeeAssignmentTask(id).assigneeSnapshot.id, 'emp_1');
});

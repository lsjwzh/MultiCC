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
  const reloaded = fresh.getEmployeeAssignmentTask(id);
  assert.equal(fresh.compareAndSetEmployeeAssignment(id, reloaded, after).ok, true);
  assert.deepEqual(fresh.getEmployeeAssignmentTask(id).assigneeSnapshot, { id: 'emp_1' });
  assert.equal(fresh.compareAndSetEmployeeAssignment(id, reloaded, after).replayed, true);
  assert.equal(createTaskBoardRuntime(f.deps).getEmployeeAssignmentTask(id).employeeAssignmentVersion, 1);
});

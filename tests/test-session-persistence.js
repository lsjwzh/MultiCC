'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const {
  PersistenceError,
  createSessionPersistence,
} = require('../src/native/binding');
const { recordsOf } = require('./helpers/session-records');
const { sessionRecordsOwner } = require('../src/native/binding').sessionRecordsHost;

test('员工会话投影 CAS 验证磁盘、失败回滚并支持重放', t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-session-employee-cas-'));
  const file = path.join(dir, 'sessions.json');
  const marker = path.join(dir, 'fail');
  const oldEnv = process.env.NODE_ENV;
  const oldMarker = process.env.MULTICC_TEST_SESSION_PERSISTENCE_FAIL_FILE;
  t.after(() => {
    if (oldEnv === undefined) delete process.env.NODE_ENV; else process.env.NODE_ENV = oldEnv;
    if (oldMarker === undefined) delete process.env.MULTICC_TEST_SESSION_PERSISTENCE_FAIL_FILE; else process.env.MULTICC_TEST_SESSION_PERSISTENCE_FAIL_FILE = oldMarker;
    fs.rmSync(dir, { recursive: true, force: true });
  });
  const initial = { id: 's1', taskBoundTaskId: 'tsk_1' };
  const records = recordsOf([['s1', initial], ['s2', { id:'s2', label:'初始' }]]);
  const service = createSessionPersistence({ records, file, root: dir });
  const owner = sessionRecordsOwner(records);
  service.mutate('test.seed', () => {});
  const before = owner.loadEmployeeAssignmentSession('s1');
  const after = { ...before, assigneeEmployeeId:'emp_1', assigneeSnapshot:{id:'emp_1'}, employeeAssignmentVersion:1 };
  const disk = fs.readFileSync(file, 'utf8');
  process.env.NODE_ENV = 'test';
  process.env.MULTICC_TEST_SESSION_PERSISTENCE_FAIL_FILE = marker;
  fs.writeFileSync(marker, 'fail');
  assert.equal(owner.compareAndSetEmployeeAssignmentSession('s1', before, after).status, 'persistence_failed');
  assert.equal(fs.readFileSync(file, 'utf8'), disk);
  assert.deepEqual(records.get('s1'), before);
  fs.unlinkSync(marker);

  const second = recordsOf([['s1', before], ['s2', { id:'s2', label:'其他进程更新' }]]);
  const secondService = createSessionPersistence({ records:second, file, root:dir });
  secondService.mutate('test.external', () => {});
  assert.equal(owner.compareAndSetEmployeeAssignmentSession('s1', before, after).status, 'session_cas_conflict');
  assert.deepEqual(records.get('s1'), before);
  assert.equal(owner.loadEmployeeAssignmentSession('s1').assigneeEmployeeId, undefined);

  const fresh = recordsOf([['s1', before], ['s2', { id:'s2', label:'其他进程更新' }]]);
  const freshService = createSessionPersistence({ records:fresh, file, root:dir });
  const freshOwner = sessionRecordsOwner(fresh);
  assert.equal(freshOwner.compareAndSetEmployeeAssignmentSession('s1', before, after).status, 'ok');
  assert.deepEqual(before, { id:'s1', taskBoundTaskId:'tsk_1' }, 'CAS 基线即使被误用为记录对象也不能被修改');
  assert.deepEqual(freshOwner.loadEmployeeAssignmentSession('s1'), after);
  assert.equal(freshOwner.compareAndSetEmployeeAssignmentSession('s1', before, after).status, 'replayed');
  after.assigneeSnapshot.id = 'changed-outside';
  assert.equal(fresh.get('s1').assigneeSnapshot.id, 'emp_1', '目标对象修改不能绕开持久化');
  assert.equal(freshOwner.loadEmployeeAssignmentSession('s1').assigneeSnapshot.id, 'emp_1');
  assert.equal(fresh.get('s2').label, '其他进程更新');
  service.stop(); secondService.stop(); freshService.stop();
});

test('员工会话 CAS 拒绝过期的非员工字段和目标中的其他改动', t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-session-employee-fields-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const records = recordsOf([['s1', { id:'s1', taskBoundTaskId:'tsk_1', label:'原名称' }]]);
  const service = createSessionPersistence({ records, file:path.join(dir, 'sessions.json'), root:dir });
  t.after(() => service.stop());
  const owner = sessionRecordsOwner(records);
  service.mutate('test.seed', () => {});
  const before = owner.loadEmployeeAssignmentSession('s1');
  const after = { ...before, assigneeEmployeeId:'emp_1', assigneeSnapshot:{id:'emp_1'}, employeeAssignmentVersion:1 };
  assert.equal(owner.compareAndSetEmployeeAssignmentSession('s1', before, { ...after, label:'篡改' }).status, 'invalid_employee_assignment');
  service.mutate('test.rename', map => { map.get('s1').label = '新名称'; });
  assert.equal(owner.compareAndSetEmployeeAssignmentSession('s1', before, after).status, 'session_cas_conflict');
  assert.equal(owner.loadEmployeeAssignmentSession('s1').label, '新名称');
  assert.equal(owner.loadEmployeeAssignmentSession('s1').assigneeEmployeeId, undefined);
});

test('required mutation saves a detached snapshot before retaining memory changes', () => {
  const records = recordsOf([['s1', { id: 's1', label: 'before' }]]);
  const writes = [];
  const service = createSessionPersistence({ records, store: { save: value => writes.push(value) } });
  const result = service.mutate('http.patch-session', map => {
    map.get('s1').label = 'after';
    return 'committed';
  });
  assert.equal(result, 'committed');
  assert.equal(records.get('s1').label, 'after');
  assert.equal(writes[0][0].label, 'after');
  records.get('s1').label = 'later-memory-change';
  assert.equal(writes[0][0].label, 'after', 'store payload cannot retain mutable record references');
  assert.equal(service.status().dirty, false);
});

test('required save failure rolls back create, update and delete and throws stable PersistenceError', () => {
  for (const [name, mutate] of [
    ['create', map => map.set('s2', { id: 's2' })],
    ['update', map => { map.get('s1').label = 'changed'; }],
    ['delete', map => map.delete('s1')],
  ]) {
    const records = recordsOf([['s1', { id: 's1', label: 'before' }]]);
    const failures = [];
    const service = createSessionPersistence({
      records,
      store: { save() { throw new Error(`injected ${name} EIO`); } },
      onFailure: event => failures.push(event),
    });
    assert.throws(
      () => service.mutate(`http.${name}`, mutate),
      error => error instanceof PersistenceError
        && error.code === 'SESSION_PERSISTENCE_FAILED'
        && error.status === 500
        && error.source === `http.${name}`,
    );
    assert.deepEqual([...records.values()], [{ id: 's1', label: 'before' }]);
    assert.equal(failures.length, 1);
    assert.equal(failures[0].mode, 'required');
    assert.equal(service.status().dirty, false, 'rolled-back HTTP failure does not create dirty memory');
  }
});

test('mutator failure rolls memory back without attempting a save', () => {
  const records = recordsOf([['s1', { id: 's1', nested: { value: 1 } }]]);
  let saves = 0;
  const service = createSessionPersistence({ records, store: { save() { saves += 1; } } });
  assert.throws(() => service.mutate('http.validation', map => {
    map.get('s1').nested.value = 2;
    throw new Error('validation failed');
  }), /validation failed/);
  assert.equal(records.get('s1').nested.value, 1);
  assert.equal(saves, 0);
});

test('manual transaction can roll back validation or commit only after response data is prepared', () => {
  const records = recordsOf([['s1', { id: 's1', label: 'before' }]]);
  const writes = [];
  const service = createSessionPersistence({ records, store: { save: value => writes.push(value) } });
  let tx = service.begin('http.patch.validation');
  records.get('s1').label = 'invalid-partial-change';
  tx.rollback();
  assert.equal(records.get('s1').label, 'before');
  assert.equal(writes.length, 0);

  tx = service.begin('http.patch.valid');
  records.get('s1').label = 'after';
  const response = { ...records.get('s1') };
  tx.commit();
  assert.equal(response.label, 'after');
  assert.equal(writes.length, 1);
});

test('best-effort failure remains dirty, logs every attempt and retries only to the bound', () => {
  const records = recordsOf([['s1', { id: 's1', captured: 'native-id' }]]);
  const scheduled = [];
  const failures = [];
  let saves = 0;
  const service = createSessionPersistence({
    records,
    store: { save() { saves += 1; throw new Error('disk unavailable'); } },
    onFailure: event => failures.push({ mode: event.mode, attempt: event.attempt }),
    setTimeoutFn: callback => { scheduled.push(callback); return { unref() {} }; },
    clearTimeoutFn: () => {},
    maxRetries: 2,
  });
  assert.equal(service.bestEffort('timer.capture-session-id'), false);
  assert.equal(service.status().dirty, true);
  assert.equal(scheduled.length, 1);
  scheduled.shift()();
  assert.equal(scheduled.length, 1);
  scheduled.shift()();
  assert.equal(scheduled.length, 0, 'retry queue is bounded');
  assert.equal(saves, 3, 'one initial attempt plus two retries');
  assert.deepEqual(failures, [
    { mode: 'best_effort', attempt: 0 },
    { mode: 'best_effort_retry', attempt: 1 },
    { mode: 'best_effort_retry', attempt: 2 },
  ]);
  assert.equal(service.status().dirty, true);
});

test('a later successful required mutation flushes prior dirty runtime state', () => {
  const records = recordsOf([['s1', { id: 's1', value: 1 }]]);
  let fail = true;
  const writes = [];
  const service = createSessionPersistence({
    records,
    store: { save(value) { if (fail) throw new Error('temporary'); writes.push(value); } },
    setTimeoutFn: () => ({ unref() {} }),
    clearTimeoutFn: () => {},
  });
  records.get('s1').value = 2;
  service.bestEffort('runtime');
  assert.equal(service.status().dirty, true);
  fail = false;
  service.mutate('http.patch', map => { map.get('s1').label = 'saved'; });
  assert.equal(service.status().dirty, false);
  assert.deepEqual(writes.at(-1), [{ id: 's1', value: 2, label: 'saved' }]);
});

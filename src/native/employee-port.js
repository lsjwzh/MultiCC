'use strict';

// 虚拟员工权威存储与设备租约锁的 N-API 薄桥接（所有业务逻辑与事务均在 native/core::employee_store）。
module.exports = function installEmployeePort(exports, exposeHostApi, getNative) {
  exposeHostApi('employeeStore', () => {
    const native = getNative();
    const dbPath = () => exports.appPaths.createPaths({ dataDir: process.env.MULTICC_DATA_DIR }).employeesDbFile;
    const parse = raw => { try { return JSON.parse(raw); } catch (_) { return null; } };
    return {
      async skillPolicy(id) {
        return JSON.parse(await native.employeeSkillPolicyAsync(dbPath(), String(id)));
      },
      get(id) {
        if (!id || typeof id !== 'string' || typeof native.employeeGet !== 'function') return null;
        return parse(native.employeeGet(dbPath(), id));
      },
      epoch() {
        if (typeof native.employeeEpoch !== 'function') return 0;
        return Number(native.employeeEpoch(dbPath()) || 0);
      },
      taskDefaults(employeeId, runtime) {
        if (typeof native.employeeTaskDefaults !== 'function') return { ok: false, code: 'employee_native_unavailable', status: 503 };
        return parse(native.employeeTaskDefaults(dbPath(), String(employeeId), JSON.stringify(runtime || {}))) || { ok: false, code: 'employee_native_unavailable', status: 503 };
      },
      async taskDefaultsAsync(employeeId, runtime) {
        if (typeof native.employeeTaskDefaultsAsync !== 'function') return { ok: false, code: 'employee_native_unavailable', status: 503 };
        return parse(await native.employeeTaskDefaultsAsync(dbPath(), String(employeeId), JSON.stringify(runtime || {}))) || { ok: false, code: 'employee_native_unavailable', status: 503 };
      },
      heartbeatLocks(taskId, now = Date.now()) {
        if (typeof native.employeeHeartbeatLocks !== 'function') return 0;
        return Number(native.employeeHeartbeatLocks(dbPath(), String(taskId), Number(now)) || 0);
      },
      acquireLocks(taskId, sessionId, employeeId, now = Date.now()) {
        if (!employeeId) return { ok: true, leases: [] };
        if (typeof native.employeeAcquireLocks !== 'function') return { ok: false, code: 'employee_native_unavailable', backpressure: false };
        return parse(native.employeeAcquireLocks(dbPath(), String(taskId || ''), String(sessionId || ''), String(employeeId), Number(now))) || { ok: false, code: 'employee_native_unavailable', backpressure: false };
      },
      releaseLocks(taskId, isWaitingUser = false, now = Date.now()) {
        if (!taskId || typeof native.employeeReleaseLocks !== 'function') return 0;
        return Number(native.employeeReleaseLocks(dbPath(), String(taskId), !!isWaitingUser, Number(now)) || 0);
      },
      recoverLocks(now = Date.now(), dropNonWaiting = true) {
        if (typeof native.employeeRecoverLocks !== 'function') return 0;
        return Number(native.employeeRecoverLocks(dbPath(), Number(now), !!dropNonWaiting) || 0);
      },
      createSuggestion(employeeId, taskId, segmentKey, content) {
        if (typeof native.employeeCreateSuggestion !== 'function') return { ok: false, code: 'unavailable' };
        return parse(native.employeeCreateSuggestion(dbPath(), String(employeeId || ''), String(taskId || ''), String(segmentKey || ''), String(content || ''))) || { ok: false };
      },
    };
  });
};

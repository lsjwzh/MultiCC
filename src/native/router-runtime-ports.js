'use strict';

const crypto = require('node:crypto');

class RouterToolError extends Error {
  constructor(code, message, statusCode = 400) {
    super(message);
    Object.assign(this, { name: 'RouterToolError', code, statusCode, safe: true });
    if (['task_identity_mismatch', 'task_shell_route_required', 'idempotency_conflict',
      'OPERATION_CONFLICT', 'invalid_arguments', 'task_deleted', 'task_archived'].includes(code)) this.retryable = false;
  }
}

// Keep AbortSignal, unref'ed timers and the N-API watch callback on their
// originating JS event loop. The Rust router decides when each is acquired.
function sleep(ms, signal, setTimer, clearTimer) {
  const cancelled = () => new RouterToolError('tool_call_cancelled', 'tool call was cancelled', 499);
  if (signal?.aborted) return Promise.reject(cancelled());
  return new Promise((resolve, reject) => {
    const finish = () => { signal?.removeEventListener('abort', abort); resolve(); };
    const abort = () => { clearTimer(timer); reject(cancelled()); };
    const timer = setTimer(finish, ms);
    timer?.unref?.();
    signal?.addEventListener('abort', abort, { once: true });
  });
}

function connect(addon, root) {
  if (!root) return null;
  return {
    async listMachines() { return JSON.parse(await addon.machineOperation(String(root), 'list', '{}')); },
    async requestJson(machine, method, route, body) {
      return JSON.parse(await addon.crossMachineRequestJson(String(root), machine, method, route,
        body == null ? null : JSON.stringify(body)));
    },
    watchStart: (id, onEvent) => addon.crossMachineWatchStart(String(root), id, onEvent),
    watchStop: id => addon.crossMachineWatchStop(id),
  };
}

module.exports = function routerRuntimePorts(addon, audit) {
  return addon.routerToolRuntimeApi({
    addon, audit, RouterToolError, crypto, sleep, connect: root => connect(addon, root),
    now: Date.now, setTimeout, clearTimeout,
  });
};

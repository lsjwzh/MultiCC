'use strict';

const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

// V8 owns the per-key Promise tails. A lease must register synchronously because
// the outbox can query isLocked before the next microtask runs.
function coordination() {
  const tails = new Map();
  const operations = new Set();
  let sweep;
  async function acquire(id) {
    const previous = tails.get(id) || Promise.resolve();
    let release;
    const gate = new Promise(resolve => { release = resolve; });
    const tail = previous.catch(() => {}).then(() => gate);
    tails.set(id, tail);
    await previous.catch(() => {});
    let released = false;
    return () => {
      if (released) return;
      released = true;
      release();
      tail.finally(() => { if (tails.get(id) === tail) tails.delete(id); });
    };
  }
  return {
    acquire,
    isLocked: id => tails.has(id),
    async serialized(id, run) {
      const release = await acquire(id);
      const operation = Promise.resolve().then(run);
      operations.add(operation);
      try { return await operation; }
      finally { operations.delete(operation); release(); }
    },
    once(run) {
      if (!sweep) sweep = run().finally(() => { sweep = null; });
      return sweep;
    },
    sweeping: () => !!sweep,
    active: () => operations.size,
    join: capacity => Promise.allSettled([...(sweep ? [sweep] : []), capacity, ...operations, ...tails.values()]),
  };
}

// Snapshot IDs while retaining the live Map lookup. Startup progress is reported
// after each processed record, including skipped entries and async Git work.
async function visitRecords(records, phase, onProgress, visit) {
  const ids = [...records.keys()];
  const total = ids.length;
  onProgress?.({ phase, completed: 0, total });
  let next = Date.now() + 2000;
  for (let i = 0; i < total; ++i) {
    if (records.has(ids[i])) {
      const pending = visit(records.get(ids[i]));
      if (pending != null) await pending;
    }
    if (onProgress && (i + 1 === total || Date.now() >= next)) {
      onProgress({ phase, completed: i + 1, total });
      next = Date.now() + 2000;
    }
  }
}

module.exports = native => native.sessionHibernationApi({
  native, coordination, visitRecords,
  existsSync: fs.existsSync, homeDir: os.homedir, path, moduleDir: path.join(__dirname, '..', 'session'),
  noop() {}, empty: () => [], close: async () => ({ closed: true }),
  pathExists: record => !!record?.worktreePath && fs.existsSync(record.worktreePath),
});

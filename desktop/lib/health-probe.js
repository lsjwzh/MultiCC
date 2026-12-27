'use strict';

// Readiness gate for the desktop shell. The window must not show the web UI
// before the Rust backend reports /readyz 200, the same readiness signal used
// by process managers.

const DEFAULT_READY_PATH = '/readyz';

function isReadyStatus(status) {
  return status === 200;
}

function matchesGatewayPid(response, pid) {
  return Number.isInteger(pid) && pid > 0
    && response.headers?.get?.('x-multicc-gateway-pid') === String(pid);
}

// A first boot after upgrading may convert the task database before serving
// and report a 503 with phase:'data-migration' and progress. Progress extends
// the deadline up to this cap so a slow machine can finish the migration.
const MIGRATION_TIMEOUT_MS = 30 * 60_000;

async function readMigration(res) {
  try {
    if (!/json/.test(res.headers?.get?.('content-type') || '')) return null;
    const body = await res.json();
    return body && body.phase === 'data-migration' && body.migration ? body.migration : null;
  } catch (_) { return null; }
}

// Limit the whole HTTP exchange, including a body that stops streaming. The
// overall inactivity deadline is reevaluated between requests so out-of-band
// worktree progress still counts while the gateway is waiting for Node.
async function probeOnce(url, fetchImpl, signal, budgetMs, expectedPid) {
  const controller = new AbortController();
  const abort = () => controller.abort();
  const timer = setTimeout(abort, budgetMs);
  signal?.addEventListener('abort', abort, { once: true });
  try {
    const res = await fetchImpl(url, { cache: 'no-store', redirect: 'error', signal: controller.signal });
    if (expectedPid !== undefined && !matchesGatewayPid(res, expectedPid)) {
      await res.body?.cancel();
      throw new Error('unexpected gateway PID on the selected port');
    }
    const migration = res.status === 503 ? await readMigration(res) : null;
    try { await res.arrayBuffer(); } catch (_) {}
    controller.signal.throwIfAborted();
    return { status: res.status, migration };
  } finally {
    clearTimeout(timer);
    signal?.removeEventListener('abort', abort);
  }
}

// Poll `${origin}${path}` every intervalMs until it answers 200 or timeoutMs
// elapses. Connection-refused / 503 answers during boot are expected and keep
// the poller running; only a timeout (or a failed data migration) rejects.
async function waitForReadiness({
  origin,
  expectedPid,
  path: readyPath = DEFAULT_READY_PATH,
  fetchImpl = fetch,
  intervalMs = 400,
  timeoutMs = 90_000,
  migrationTimeoutMs = MIGRATION_TIMEOUT_MS,
  onMigration,
  getWorkspaceProgressAt,
  signal,
} = {}) {
  if (!origin) throw new TypeError('[desktop] waitForReadiness requires origin');
  const url = `${origin.replace(/\/$/, '')}${readyPath}`;
  const startedAt = Date.now();
  let deadline = startedAt + timeoutMs;
  let lastError = null;

  for (;;) {
    if (signal && signal.aborted) {
      const error = new Error('readiness probe aborted');
      error.code = 'READY_ABORTED';
      throw error;
    }
    if (getWorkspaceProgressAt) {
      deadline = Math.max(deadline, getWorkspaceProgressAt() + timeoutMs);
    }
    const remaining = deadline - Date.now();
    if (remaining <= 0) {
      const error = new Error(`server not ready within ${Math.round(timeoutMs / 1000)}s (${lastError || 'no response'})`);
      error.code = 'READY_TIMEOUT';
      throw error;
    }
    try {
      const { status, migration } = await probeOnce(url, fetchImpl, signal, remaining, expectedPid);
      if (isReadyStatus(status)) return { url, status };
      lastError = `HTTP ${status}`;
      if (migration && migration.state === 'failed' && !(migration.error && migration.error.retrying)) {
        const error = new Error(`task data upgrade failed: ${(migration.error && migration.error.message) || 'unknown'}`);
        error.code = 'DATA_MIGRATION_FAILED';
        error.migration = migration;
        throw error;
      }
      if (migration) {
        lastError = `data migration ${migration.state === 'failed' ? 'waiting for disk space' : `${migration.percent}%`}`;
        deadline = Math.max(deadline, Math.min(Date.now() + timeoutMs, startedAt + migrationTimeoutMs));
        if (typeof onMigration === 'function') { try { onMigration(migration); } catch (_) {} }
      }
    } catch (cause) {
      if (cause && cause.code === 'DATA_MIGRATION_FAILED') throw cause;
      // ECONNREFUSED while the child boots — keep polling.
      lastError = cause && cause.code ? cause.code : (cause && cause.message) || 'fetch failed';
    }
    await new Promise(resolve => setTimeout(resolve, Math.min(intervalMs, Math.max(1, deadline - Date.now()))));
  }
}

module.exports = { DEFAULT_READY_PATH, MIGRATION_TIMEOUT_MS, waitForReadiness, isReadyStatus, matchesGatewayPid };

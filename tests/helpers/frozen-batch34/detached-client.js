'use strict';

const { callBridge } = require('../../../scripts/multicc-router-mcp');

// A handle belongs to one caller. Keep the handled version until the server
// confirms receipt so a lost ACK response never reruns the business callback.
function detachedJob(operationId) {
  if (typeof operationId !== 'string' || !operationId) throw new Error('operationId is required');
  const args = { operation_id: operationId };
  const read = () => callBridge('detached_result', args);
  const acknowledge = version => {
    if (!version) throw new Error('result_version is required');
    return callBridge('detached_result', { ...args, acknowledge_version: version });
  };

  let handledVersion;
  let inFlight;
  // A poll returns null until the final result is available. A handler that
  // persists side effects can use operationId + resultVersion for deduplication
  // across process restarts, then resume with acknowledge(savedVersion).
  async function consumeOnce(handleResult) {
    if (!handledVersion) {
      const receipt = await read();
      if (!receipt.result_version) return null;
      await handleResult(receipt.result, { operationId, resultVersion: receipt.result_version, status: receipt.status });
      handledVersion = receipt.result_version;
    }
    return acknowledge(handledVersion);
  }

  function consume(handleResult) {
    if (typeof handleResult !== 'function') throw new TypeError('handleResult is required');
    if (!inFlight) {
      inFlight = consumeOnce(handleResult).finally(() => { inFlight = null; });
    }
    return inFlight;
  }
  return { operationId, read, consume, acknowledge };
}

async function startDetached(spec) {
  const { MULTICC_BASE_URL: baseUrl, MULTICC_SESSION_ID: sessionId } = process.env;
  if (!baseUrl || !sessionId) throw new Error('MultiCC session environment is unavailable');
  const path = '/api/sessions/' + encodeURIComponent(sessionId) + '/run-detached';
  const response = await fetch(new URL(path, baseUrl), {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    redirect: 'error',
    body: JSON.stringify(spec),
  });
  const started = await response.json();
  if (!response.ok || !started.ok) throw new Error(started.error || 'run-detached failed: ' + response.status);
  return { ...started, ...detachedJob(started.operationId) };
}

module.exports = { startDetached, detachedJob };

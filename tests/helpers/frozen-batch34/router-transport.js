'use strict';

async function readNdjson(response, onProgress) {
  if (!response.body) throw new Error('router stream ended without a body');
  const reader = response.body.getReader();
  const decoder = new TextDecoder();
  let buffer = '';
  let finalResult;
  for (;;) {
    const { value, done } = await reader.read();
    buffer += decoder.decode(value || new Uint8Array(), { stream: !done });
    const lines = buffer.split('\n');
    buffer = lines.pop() || '';
    for (const line of lines) {
      if (!line.trim()) continue;
      const frame = JSON.parse(line);
      if (frame.type === 'progress') onProgress?.(frame.progress || {});
      if (frame.type === 'result') finalResult = frame.result;
      if (frame.type === 'error') {
        const error = new Error(frame.message || frame.code || 'router_error');
        error.code = frame.code || 'router_error';
        error.retryable = frame.retryable;
        throw error;
      }
    }
    if (done) break;
  }
  if (buffer.trim()) {
    const frame = JSON.parse(buffer);
    if (frame.type === 'progress') onProgress?.(frame.progress || {});
    if (frame.type === 'result') finalResult = frame.result;
    if (frame.type === 'error') {
      const error = new Error(frame.message || frame.code || 'router_error');
      error.code = frame.code || 'router_error';
      error.retryable = frame.retryable;
      throw error;
    }
  }
  if (finalResult === undefined) throw new Error('router stream ended without a result');
  return finalResult;
}

async function callBridge(name, args, signal, onProgress) {
  const baseUrl = String(process.env.MULTICC_BASE_URL || '').replace(/\/+$/, '');
  const capability = process.env.MULTICC_ROUTER_CAPABILITY;
  if (!baseUrl || !capability) throw new Error('MultiCC router environment is unavailable');
  const response = await fetch(`${baseUrl}/api/internal/router-tools/${encodeURIComponent(name)}`, {
    method: 'POST',
    headers: {
      'content-type': 'application/json',
      'x-multicc-router-capability': capability,
    },
    body: JSON.stringify({ arguments: args || {} }),
    signal,
  });
  const contentType = String(response.headers.get('content-type') || '').toLowerCase();
  if (contentType.includes('application/x-ndjson')) {
    return readNdjson(response, onProgress);
  }
  let payload = null;
  try { payload = await response.json(); } catch (_) { /* handled below */ }
  if (!response.ok) {
    const code = payload && typeof payload.code === 'string' ? payload.code : 'router_error';
    const detail = payload && (payload.error || payload.message);
    const error = new Error(detail ? `${code}: ${detail}` : code);
    error.code = code;
    error.retryable = payload?.retryable;
    throw error;
  }
  return payload && Object.prototype.hasOwnProperty.call(payload, 'result')
    ? payload.result
    : payload;
}

module.exports = { callBridge };

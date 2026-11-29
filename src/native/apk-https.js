'use strict';

// Adapt the injected Node HTTPS response stream and its byte/time limits.
function httpError(message, statusCode = null) {
  const error = new Error(message);
  if (statusCode != null) error.statusCode = statusCode;
  return error;
}

function requestText(deps, url, options = {}, redirectCount = 0) {
  let parsed;
  try { parsed = new URL(url); } catch (_) { return Promise.reject(httpError('invalid_url')); }
  if (parsed.protocol !== 'https:' || !options.allowHost(parsed.hostname)) {
    return Promise.reject(httpError('untrusted_host'));
  }

  return new Promise((resolve, reject) => {
    let settled = false;
    const finish = (fn, value) => {
      if (settled) return;
      settled = true;
      fn(value);
    };
    const request = deps.https.get(parsed.href, {
      headers: options.headers || {},
      timeout: deps.timeoutMs || 5000,
    }, (response) => {
      const status = Number(response.statusCode || 0);
      if ([301, 302, 303, 307, 308].includes(status)) {
        const location = response.headers && response.headers.location;
        if (!location || redirectCount >= options.maxRedirects) {
          finish(reject, httpError('redirect_rejected', status));
          return;
        }
        let next;
        try { next = new URL(location, parsed).href; } catch (_) {
          finish(reject, httpError('redirect_rejected', status));
          return;
        }
        response.resume?.();
        requestText(deps, next, options, redirectCount + 1).then(
          value => finish(resolve, value),
          error => finish(reject, error),
        );
        return;
      }
      if (status !== 200) {
        response.resume?.();
        finish(reject, httpError('unexpected_status', status));
        return;
      }
      const declared = Number(response.headers && response.headers['content-length']);
      if (Number.isFinite(declared) && declared > options.maxBytes) {
        response.destroy?.();
        finish(reject, httpError('response_too_large'));
        return;
      }
      let body = '';
      let bytes = 0;
      response.setEncoding?.('utf8');
      response.on('data', (chunk) => {
        if (settled) return;
        const text = String(chunk);
        bytes += Buffer.byteLength(text);
        if (bytes > options.maxBytes) {
          response.destroy?.();
          finish(reject, httpError('response_too_large'));
          return;
        }
        body += text;
      });
      response.on('end', () => finish(resolve, body));
      response.on('error', error => finish(reject, error));
    });
    request.on('timeout', () => request.destroy(httpError('timeout')));
    request.on('error', error => finish(reject, error));
  });
}

module.exports = { requestText };

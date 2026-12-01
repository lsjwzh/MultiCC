'use strict';
// Node owns ClientRequest, UTF-8 stream decoding, AbortSignal listeners and timer
// handles. Retire this port when native HTTP owns compatible cancellation and
// injected transport semantics. Wire parsing and all tool-loop policy are Rust.
const http = require('node:http');
const https = require('node:https');
function createPost(decode) {
  function postJson(target, body, headers, timeoutMs, signal) {
    return new Promise((resolve, reject) => {
      let url;
      try { url = new URL(target.url); } catch (_) { return reject(new Error(`Doctor Provider URL 无效：${target.url || ''}`)); }
      const isHttps = url.protocol === 'https:';
      let settled = false, timer;
      const finish = (err, value) => {
        if (settled) return;
        settled = true; clearTimeout(timer);
        if (signal) signal.removeEventListener('abort', onAbort);
        if (err) reject(err); else resolve(value);
      };
      const req = (isHttps ? https : http).request({
        hostname: url.hostname, port: url.port || (isHttps ? 443 : 80),
        path: url.pathname + url.search, method: 'POST', headers,
      }, res => {
        let data = '';
        res.setEncoding('utf8');
        res.on('data', c => { data += c; if (data.length > 16 * 1024 * 1024) { const e = new Error('Doctor response too large'); finish(e); req.destroy(e); } });
        res.on('aborted', () => finish(new Error('Doctor response disconnected')));
        res.on('end', () => {
          try { finish(null, decode(target, res.statusCode, res.headers['content-type'], data)); }
          catch (e) { finish(e); }
        });
      });
      const onAbort = () => { const e = new Error('cancelled'); e.cancelled = true; finish(e); req.destroy(e); };
      req.on('error', finish);
      if (signal) { if (signal.aborted) return onAbort(); signal.addEventListener('abort', onAbort); }
      timer = setTimeout(() => { const e = new Error('timeout'); finish(e); req.destroy(e); }, timeoutMs);
      req.end(JSON.stringify(body));
    });
  }

  return postJson;
}
module.exports = { createPost };

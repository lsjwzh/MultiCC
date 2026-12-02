'use strict';
const { test } = require('node:test');
const assert = require('node:assert/strict');
const { EventEmitter } = require('node:events');
const { fixture } = require('./helpers/frozen-batch36/load.cjs');
const addon = require('../src/native/binding').getNative();
function ports(mode, trace, stage = {}) {
  const hooks = { createRequestHooks(options) { trace.push('hooks'); return options; }, createRequestStage(_hooks, context) { trace.push(['stage', context.protocol]); return { text: '{}', prepare: async () => trace.push('stage.prepare'), repair: async () => false, ...stage }; } };
  return fixture({ addon, binding: { outbound: { policy: { proxyForUrl: async url => { trace.push(['proxy', url]); return undefined; } } } }, resolutions: { 'cli-provider-router': '/cpr/index.js' }, dependencies: {
    'node:crypto': { randomUUID: () => 'uuid' }, '/cpr/proxy/request-hook': hooks,
    '/cpr/proxy/hop-credentials': { createHopCredentialStore: () => ({}), authorizeManagedRequest() {} },
  } })[mode]('cprStreamPorts');
}
async function scenario(mode, config) {
  const trace = [], api = ports(mode, trace, config.repair ? { repair: async ({ attempt }) => { trace.push(['repair', attempt]); return attempt === 1; } } : {});
  const res = Object.assign(new EventEmitter(), { headersSent: false, writableEnded: false, destroyed: false,
    writeHead(status, headers) { this.headersSent = true; trace.push(['head', status, headers]); },
    write(data) { trace.push(['write', data.toString()]); if (config.backpressure) { queueMicrotask(() => { trace.push('drain'); this.emit('drain'); }); return false; } return true; },
    end(data) { this.writableEnded = true; trace.push(['end', data?.toString()]); }, flushHeaders() { trace.push('flush'); }, destroy() { trace.push('destroy'); this.destroyed = true; } });
  let selected = 0, created = 0;
  const native = { async cprCreateExchange(input) {
    trace.push(['exchange', JSON.parse(input)]); const id = ++created; let reads = 0;
    return { open: async () => { if (config.openError) throw Error('MODEL_CONNECT_TIMEOUT test'); return JSON.stringify({ status: (config.error || config.switch || config.repair) && id === 1 ? 401 : 200, headers: { x: 'y' }, isStream: true }); },
      async errorBody() { trace.push('errorBody'); return { complete: !config.incomplete, data: Buffer.from('denied'), detail: { message: 'denied' } }; },
      async read() { trace.push(['read', ++reads]); return { data: Buffer.from('piece'), meta: JSON.stringify({ done: true, firstByte: true, modelProgress: true }) }; },
      close: async () => { trace.push(['close', id]); if (config.closeError) throw config.closeError; }, abort() { trace.push(['abort', id]); }, streamTimeoutCode: () => null, finishStreamWatch: () => null,
    };
  }, codexOfficialError: () => '{"error":"codex"}' };
  const cause = config.admission ? Object.assign(Error('admission'), { name: 'ProviderProxyAdmissionError' }) : null;
  const handler = api.createHandler(native, config.protocol || 'codex', {
    nativeConnectTimedOut: () => trace.push('connectTimeout'), nativeStreamStarted: () => true,
    nativeStreamProgress: () => trace.push('streamProgress'),
  }, () => ({ request: { cancel: () => trace.push('cancel'), commit: () => trace.push('commit') },
    settle: (...args) => trace.push(['settle', ...args]), activity: (...args) => trace.push(['activity', ...args]), terminal: () => false,
    route: async body => { trace.push(['route', body]); if (cause) throw cause; return { apiPath: '/' }; }, authorize: async () => ({ ok: !config.unauthorized, reason: 'test' }),
    prepareCandidate: async () => { trace.push(['candidate', ++selected]); return { plan: { mode: 'direct', body: '{}', url: 'https://upstream/' }, input: {}, provider: { id: 'p' }, virtual: !!config.switch, virtualRuntime: { outcome: () => true }, context: {} }; },
    prepare: async input => ({ plan: { url: 'https://upstream/', body: input.body } }), heldAuth: () => !!config.held,
    errorHeaders: headers => headers, recordChunk: () => true, finishChunk: () => trace.push('finishChunk'),
    upstreamError: error => ({ code: 'UPSTREAM', status: 502, body: { error: error.message }, detail: null }),
  }));
  const req = { body: { x: 1 }, method: config.head ? 'HEAD' : 'POST' };
  if (config.closed) await handler.close();
  if (config.closeError || cause) await assert.rejects(handler.handle(req, res), error => error === (config.closeError || cause)); else await handler.handle(req, res);
  trace.push(['listeners', res.listenerCount('close'), res.listenerCount('error')]);
  if (!config.closeError) await handler.close();
  return trace;
}
for (const config of [{}, { backpressure: true }, { error: true }, { error: true, held: true }, { error: true, incomplete: true, backpressure: true }, { switch: true }, { repair: true }, { openError: true }, { unauthorized: true }, { protocol: 'claude', head: true }, { closed: true }, { admission: true }]) {
  test('CPR independent lifecycle trace ' + JSON.stringify(config), async () => assert.deepEqual(await scenario('current', config), await scenario('oracle', config)));
}
test('CPR cleanup rejection overrides success and preserves the baseline listener boundary', async () => {
  const cause = Error('close'); assert.deepEqual(await scenario('current', { closeError: cause }), await scenario('oracle', { closeError: cause }));
});
test('Codex proxy computes URL lazily and binds request methods to the original request', () => {
  for (const mode of ['oracle', 'current']) {
    const api = ports(mode, []), req = { params: { providerId: 'a/b', sessionId: 's', role: 'x y' }, method() { return this; } };
    api.codexRequest(proxy => { assert.equal(proxy.url, '/a%2Fb/s/x%20y/responses'); assert.equal(proxy.method(), req); req.params.sessionId = ''; assert.equal(proxy.url, '/a%2Fb/responses'); })(req, {});
  }
});

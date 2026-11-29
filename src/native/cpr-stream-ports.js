'use strict';
// Express streams, CPR plugin callbacks and transport backpressure belong to the
// owning Node isolate. The request policy and candidate lifecycle live in Rust.
const path = require('node:path');
const { randomUUID } = require('node:crypto');
const cprRoot = path.dirname(require.resolve('cli-provider-router'));
const { createRequestHooks, createRequestStage } = require(path.join(cprRoot, 'proxy/request-hook'));
const { createHopCredentialStore, authorizeManagedRequest } = require(path.join(cprRoot, 'proxy/hop-credentials'));
function safeCall(fn, ...args) { try { return fn?.(...args); } catch (_) {} }

function createHandler(native, protocol, options, beginRequest) {
  const hooks = createRequestHooks(options);
  const credentials = options.hopCredentials || createHopCredentialStore({ paths: options.paths, cprHome: options.cprHome });
  const exchanges = new Set();
  const observedResponses = new WeakSet();
  let closed = false;
  async function handle(req, res) {
    if (closed) return reply(res, 503, { error: 'Rust CPR 已关闭' });
    let gone = !!res.destroyed, exchange, diagnosticPlan;
    const policy = beginRequest(options, req, protocol);
    const { request, settle, activity, prepare } = policy;
    const disconnect = () => {
      if (res.writableEnded || policy.terminal()) return;
      gone = true; request.cancel(); settle('error', 'CLIENT_DISCONNECTED'); exchange?.abort();
    };
    res.once('close', disconnect);
    if (!observedResponses.has(res)) { observedResponses.add(res); res.on('error', () => {}); }
    res.on('error', disconnect);
    try {
      const body = await readBody(req);
      if (gone) return;
      const route = await policy.route(body);
      if (protocol === 'claude' && req.method === 'HEAD' && route.apiPath === '/') return reply(res, 200, {});
      const auth = await policy.authorize(route, credentials);
      if (!auth.ok) return reply(res, 401, { error: '路由能力凭据无效', reason: auth.reason });
      candidate: for (;;) {
        if (gone || closed) { request.cancel(); return; }
        const candidate = await policy.prepareCandidate();
        if (candidate.errorBody) return reply(res, candidate.status, candidate.errorBody);
        const { plan, input, provider, virtual, virtualRuntime, context } = candidate;
        diagnosticPlan = plan;
        const stage = createRequestStage(hooks, { ...context, protocol: protocol === 'claude' ? 'anthropic-messages' : 'openai-responses', mode: plan.mode, body: plan.body });
        await stage.prepare();
        if (options.resolveUpstreamAgent) {
          const resolver = options.resolveUpstreamAgent;
          const args = { ...context, ...(virtual ? { providerId: provider.id } : {}), provider, url: plan.url, isOfficialOAuth: !!input.officialToken };
          if (typeof resolver.resolveProxyUrl === 'function') plan.proxyUrl = await resolver.resolveProxyUrl(args);
          else if (await resolver(args)) throw Object.assign(new Error('Rust CPR 需要出口地址接口，无法使用 Node 专属 Agent'), { code: 'RUST_CPR_EGRESS_UNSUPPORTED' });
        }
        // 复用宿主统一网络策略（含 macOS 系统代理和旁路规则），避免原生请求绕过它。
        plan.proxyUrl ||= await require('../native/binding').outbound.policy.proxyForUrl(plan.url) || undefined;
        for (let attempt = 1; ; attempt++) {
          if (gone) return;
          // 修复后重新进入 Rust，统一重新计算模型和 Content-Length。
          input.body = stage.text;
          const updated = (await prepare(input)).plan;
          updated.proxyUrl = plan.proxyUrl;
          diagnosticPlan = updated;
          const connectTimeoutMs = options.nativeConnectTimeoutMs?.();
          if (connectTimeoutMs !== undefined) updated.connectTimeoutMs = connectTimeoutMs;
          exchange = await native.cprCreateExchange(JSON.stringify(updated));
          const transportId = randomUUID();
          exchanges.add(exchange);
          if (gone || closed) { exchange.abort(); return; }
          let head;
          try { head = JSON.parse(await exchange.open()); }
          catch (error) {
            if (error?.message?.startsWith('MODEL_CONNECT_TIMEOUT')) options.nativeConnectTimedOut?.();
            throw error;
          }
          if (virtual && head.rateLimit) {
            try { await virtualRuntime.observe(provider, head.rateLimit); } catch (_) { /* observation is best effort */ }
          }
          context.isStream = head.isStream;
          if (head.status < 200 || head.status >= 300) {
            if (virtual && (options.getProviderAsync
              ? await virtualRuntime.outcomeAsync(provider, head.status, res.headersSent, undefined, request)
              : virtualRuntime.outcome(provider, head.status, res.headersSent, undefined, request))) {
              // No response bytes have left the host. Close the rejected
              // exchange before resolving another member; never replay a stream.
              await exchange.close(); exchanges.delete(exchange); exchange = null;
              activity('end', { status: 'switching' });
              continue candidate;
            }
            // 宿主 OAuth 暂存器必须在读取错误正文前收到响应头，才有机会超时取消。
            const heldAuth = policy.heldAuth(head.status);
            if (heldAuth && !gone) res.writeHead(head.status, head.headers);
            const errorBody = await exchange.errorBody();
            if (!errorBody.complete) {
              if (input.codexCredential) {
                settle('error', 'UPSTREAM_HTTP_ERROR', null, head.status);
                if (!gone) reply(res, head.status, JSON.parse(native.codexOfficialError(JSON.stringify({ status: head.status }))));
                return;
              }
              if (!heldAuth && !gone) res.writeHead(head.status, head.headers);
              if (!gone && !res.write(errorBody.data)) await waitWritable(res);
              while (!gone) {
                const chunk = await exchange.read();
                if (chunk.data.length && !res.write(chunk.data)) await waitWritable(res);
                if (JSON.parse(chunk.meta).done) break;
              }
              settle('error', 'UPSTREAM_HTTP_ERROR', null, head.status, undefined, errorBody.detail);
              if (!gone) res.end();
              return;
            }
            const detail = errorBody.data.toString('utf8');
            await exchange.close(); exchanges.delete(exchange);
            if (!heldAuth && !gone && await stage.repair({ status: head.status, message: detail, attempt, errorCode: 'UPSTREAM_HTTP_ERROR' })) continue;
            // 额度墙（订阅窗口/余额耗尽）在 CLI 的秒级重试里不可能成功：带 x-should-retry: false
            // 让它立刻停手；普通 429 限流仍然交给 CLI 自己退避。
            if (input.codexCredential) {
              settle('error', 'UPSTREAM_HTTP_ERROR', null, head.status, undefined, errorBody.detail);
              if (!gone) reply(res, head.status, JSON.parse(native.codexOfficialError(JSON.stringify({
                status: head.status, body: detail, credential: input.codexCredential }))));
              return;
            }
            const headers = policy.errorHeaders(head.headers, errorBody);
            let rejection;
            try { if (typeof errorBody.rejection === 'string') rejection = JSON.parse(errorBody.rejection); } catch (_) { /* 旧原生模块或损坏 JSON：不带归因。 */ }
            if (!heldAuth && !gone) res.writeHead(head.status, headers);
            settle('error', 'UPSTREAM_HTTP_ERROR', null, head.status, rejection, errorBody.detail);
            if (!gone) res.end(errorBody.data);
            return;
          }
          if (gone) return;
          if (head.rateLimit) safeCall(options.onRateLimit, { ...context, rateLimitInfo: head.rateLimit });
          request.commit();
          const nativeProgress = options.nativeStreamStarted?.(exchange) === true;
          res.writeHead(head.status, head.headers);
          res.flushHeaders?.();
          while (!gone) {
            const chunk = await exchange.read();
            const timedOut = exchange.streamTimeoutCode();
            if (timedOut) throw new Error(timedOut);
            const meta = JSON.parse(chunk.meta);
            const firstByte = policy.recordChunk(meta, transportId, chunk.data.length);
            if (chunk.data.length) {
              if (nativeProgress && meta.modelProgress) options.nativeStreamProgress?.();
              if (firstByte) activity('first_byte');
              if (!res.write(chunk.data)) await waitWritable(res);
            }
            if (meta.done) {
              const terminalCause = exchange.finishStreamWatch();
              if (terminalCause) throw new Error(terminalCause);
              policy.finishChunk(meta);
              if (!gone) res.end();
              return;
            }
          }
        }
      }
    } catch (error) {
      // 宿主授权必须保留原异常，让 admission 转成 409；不得掩盖成上游错误。
      if (error?.name === 'ProviderProxyAdmissionError' || error?.code === 'PROVIDER_PROXY_ADMISSION_REJECTED') throw error;
      const failure = policy.upstreamError(error, diagnosticPlan);
      if (failure.timeout) options.nativeStreamTimedOut?.(error.message, exchange?.streamProgressed?.() === true);
      settle('error', failure.code, null, undefined, undefined, failure.detail);
      if (gone || res.destroyed) return;
      if (res.headersSent) res.destroy();
      else reply(res, failure.status, failure.body);
    } finally {
      request.cancel();
      if (exchange) { await exchange.close(); exchanges.delete(exchange); }
      res.removeListener('close', disconnect); res.removeListener('error', disconnect);
    }
  }
  return { handle, async close() { closed = true; for (const item of exchanges) item.abort(); await Promise.allSettled([...exchanges].map(item => item.close())); exchanges.clear(); } };
}
function codexRequest(handle) {
  return (req, res) => handle(new Proxy(req, { get(target, key) {
    if (key === 'url') return `/${encodeURIComponent(req.params.providerId)}/${req.params.sessionId ? `${encodeURIComponent(req.params.sessionId)}/${encodeURIComponent(req.params.role)}/` : ''}responses`;
    const value = Reflect.get(target, key, target);
    return typeof value === 'function' ? value.bind(target) : value;
  } }), res);
}
function reply(res, code, value) {
  res.writeHead(code, { 'content-type': 'application/json' }); res.end(JSON.stringify(value));
}
async function readBody(req) {
  if (req.body && typeof req.body === 'object' && Object.keys(req.body).length) return JSON.stringify(req.body);
  const chunks = []; let bytes = 0;
  for await (const chunk of req) {
    bytes += chunk.length;
    if (bytes > 50 * 1024 * 1024) throw Object.assign(new Error('请求正文超过限制'), { statusCode: 413 });
    chunks.push(chunk);
  }
  return Buffer.concat(chunks).toString('utf8');
}
function waitWritable(res) {
  return new Promise(resolve => {
    function done() { res.removeListener('drain', done); res.removeListener('close', done); res.removeListener('error', done); resolve(); }
    res.once('drain', done); res.once('close', done); res.once('error', done);
    if (res.destroyed || res.writableEnded) done();
  });
}
module.exports = { createHandler, codexRequest, authorizeManaged: authorizeManagedRequest, randomUUID };

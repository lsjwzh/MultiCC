// Bare SSH transport adapter. Tool catalog and policy remain on the local MultiCC.
const http = require('http');
const readline = require('readline');
const catalog = JSON.parse(Buffer.from('__MULTICC_ROUTER_CATALOG__', 'base64').toString('utf8'));
if (process.env.MULTICC_IMAGE_BRIDGE !== '1') catalog.tools = catalog.tools.filter(t => t.name !== 'generate_image');
// `multicc_router` tunnels back to the Client user's local Gateway (never the remote/donor host),
// so desktop tools operate the Client's own desktop unless explicitly disabled via =0.
if (process.env.MULTICC_REMOTE_DESKTOP_TOOLS === '0') catalog.tools = catalog.tools.filter(t => t.name !== 'desktop_inspect' && t.name !== 'desktop_snap' && t.name !== 'desktop_act');
const known = new Set([...catalog.tools, ...catalog.hidden].map(t => t.name));
const pending = new Map();
const send = value => process.stdout.write(JSON.stringify(value) + '\n');
const reply = (id, result) => send({jsonrpc:'2.0', id, result});
const fail = (code, message) => ({ok:false, code, message});
const interrupted = () => ({...fail('router_call_interrupted', 'The router call ended without a terminal receipt. Call dispatch_status before re-routing.'), recovery_tool:'dispatch_status'});
const toolReply = (id, result, isError) => reply(id, {content:[{type:'text',text:JSON.stringify(result)}], structuredContent:result, isError});
function call(id, params) {
  const name = params.name;
  if (!known.has(name)) return toolReply(id, {ok:false,code:'unknown_tool'}, true);
  const key = JSON.stringify(id);
  if (pending.has(key)) return send({jsonrpc:'2.0',id,error:{code:-32600,message:'Request id already in use'}});
  const token = process.env.MULTICC_ROUTER_CAPABILITY || '';
  let endpoint;
  try {
    endpoint = new URL(process.env.MULTICC_BASE_URL || '');
    if (endpoint.protocol !== 'http:' || !['127.0.0.1','localhost','[::1]'].includes(endpoint.hostname) || endpoint.username || endpoint.password || endpoint.search || endpoint.hash || !['','/'].includes(endpoint.pathname) || !token || !/^[\x21-\x7e]+$/.test(token)) throw new Error();
  } catch (_) { return toolReply(id, fail('router_error', 'MultiCC router environment is unavailable'), true); }
  const payload = JSON.stringify({arguments:params.arguments || {}});
  let finished = false;
  const done = (value, isError) => { if (finished) return; finished = true; pending.delete(key); toolReply(id, value, isError); };
  const req = http.request({hostname:endpoint.hostname === 'localhost' ? '127.0.0.1' : endpoint.hostname.replace(/^\[|\]$/g,''), port:endpoint.port || 80, method:'POST', path:'/api/internal/router-tools/'+name, headers:{'content-type':'application/json','x-multicc-router-capability':token,'content-length':Buffer.byteLength(payload)}}, res => {
    const stream = res.statusCode >= 200 && res.statusCode < 300 && (res.headers['content-type'] || '').toLowerCase().includes('application/x-ndjson');
    let data = '', result, progress = 0;
    const frame = line => {
      if (!line.trim()) return;
      let item; try { item = JSON.parse(line); } catch (_) { req.destroy(); return done(fail('router_error','Invalid router stream frame'), true); }
      if (item.type === 'result') result = item.result;
      if (item.type === 'error') { const code = item.code || 'router_error'; return done(code === 'tool_call_cancelled' ? interrupted() : {...fail(code, item.message || code), ...(typeof item.retryable === 'boolean' ? {retryable:item.retryable} : {})}, true); }
      if (item.type === 'progress' && params._meta && params._meta.progressToken != null) {
        progress++; const p = item.progress || {};
        send({jsonrpc:'2.0',method:'notifications/progress',params:{progressToken:params._meta.progressToken,progress,message:String(p.message || p.kind || 'worker progress')}});
      }
    };
    res.setEncoding('utf8');
    res.on('data', chunk => { data += chunk; if (stream) { const lines = data.split('\n'); data = lines.pop(); lines.forEach(frame); } });
    res.on('error', () => done(interrupted(), true));
    res.on('end', () => {
      if (stream) { frame(data); return result === undefined ? done(interrupted(), true) : done(result, false); }
      let value, parsed = true; try { value = JSON.parse(data); } catch (_) { value = null; parsed = false; }
      if (res.statusCode < 200 || res.statusCode >= 300) { const detail = value && typeof value === 'object' ? value : {}; return done(fail(detail.code || 'router_error', (detail.code || 'router_error') + (detail.error || detail.message ? ': ' + (detail.error || detail.message) : '')), true); }
      if (!parsed) return done(interrupted(), true);
      done(value != null && Object.prototype.hasOwnProperty.call(value, 'result') ? value.result : value, false);
    });
  });
  pending.set(key, req);
  req.setTimeout(21660000, () => req.destroy());
  req.on('error', error => done(error.code === 'ECONNREFUSED' ? fail('router_error','MultiCC router connection failed') : interrupted(), true));
  req.end(payload);
}
readline.createInterface({input:process.stdin}).on('line', line => {
  let request; try { request = JSON.parse(line); } catch (_) { return; }
  if (request.jsonrpc !== '2.0') return;
  const params = request.params || {}, id = request.id;
  if (request.method === 'notifications/cancelled') { const req = pending.get(JSON.stringify(params.requestId)); if (req) req.destroy(); return; }
  if (id == null) return;
  if (request.method === 'initialize') return reply(id, {protocolVersion:params.protocolVersion || '2025-06-18',capabilities:{tools:{listChanged:false}},serverInfo:{name:catalog.name,version:catalog.version}});
  if (request.method === 'ping') return reply(id, {});
  if (request.method === 'tools/list') return reply(id, {tools:catalog.tools});
  if (request.method === 'tools/call') return call(id, params);
  send({jsonrpc:'2.0',id,error:{code:-32601,message:'Method not found'}});
});

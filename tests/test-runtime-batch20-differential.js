'use strict';
// No real transports, service commands, listeners or user stores. Frozen
// baseline bytes are the oracle; every writable path belongs to this fixture.
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const os = require('node:os');
const crypto = require('node:crypto');
const { EventEmitter } = require('node:events');
const { load } = require('./helpers/frozen-runtime-batch20/load');
const manifest = require('./helpers/frozen-runtime-batch20/manifest.json');
const binding = require('../src/native/binding');
const current = binding.eventPushPorts;
const { assertTestDir } = require('../src/native/binding').appPaths;
const root = path.resolve(__dirname, '..');
const scratch = assertTestDir(fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-b20-diff-')));
test.after(() => fs.rmSync(assertTestDir(scratch), { recursive: true, force: true }));
let serial = 0;
const file = () => path.join(scratch, `store-${++serial}.json`);
const clone = v => structuredClone(v);
const settle = () => new Promise(resolve => setImmediate(resolve));
const quiet = { warn() {}, log() {}, error() {} };
const errorOf = fn => { try { return { value: fn() }; } catch (e) { return { error: e.message, name: e.name, code: e.code, field: e.field, status: e.status, statusCode: e.statusCode }; } };
const event = (type = 'task.finished', overrides = {}) => ({ eventId: 'evt-1', seq: 1, ts: 1800000000000, type, sessionId: 's', dirId: 'd',
  data: { goal: '验证😀迁移', conclusion: 'done', phase: '已完成' }, depth: 0, origin: null, ...overrides });

test('B20 freezes and retires exactly ten original sources; factories remain lazy', () => {
  assert.equal(Object.keys(manifest.sources).length, 10);
  for (const [source, hash] of Object.entries(manifest.sources)) {
    assert.equal(crypto.createHash('sha256').update(fs.readFileSync(path.join(__dirname, 'helpers/frozen-runtime-batch20', source))).digest('hex'), hash);
    assert.equal(fs.existsSync(path.join(root, source)), false, source);
    const api = manifest.apis[source];
    if (api !== 'service') assert.deepEqual(Object.keys(current[api]).sort(), Object.keys(load(api)).sort(), api);
  }
  assert.equal(typeof binding.getNative().eventPushPortsApi, 'function');
  assert.equal(typeof current.service.createPushService, 'function');
  assert.equal(current.runtime.CLASSIFY_PROMPT, load('runtime').CLASSIFY_PROMPT);
  assert.equal(current.runtime.PUSH_ANSI_RE.source, load('runtime').PUSH_ANSI_RE.source);
});

test('business schema, code-point bounds, field order, null prototypes and shared errors match', () => {
  const base = { title: '信号😀', body: 'line\nnext\tword', type: 'strategy-actionable', tag: 't.x', url: '/manage', dedupeKey: 'a|b:+1' };
  for (const input of [base, null, [], 'no', Object.assign(Object.create(null), base), { ...base, extra: 1 }, {},
    ...['title','body','type','tag','url','dedupeKey'].flatMap(key => [null, 42, '', ' x', 'x\u0000', '😀'.repeat(2100)].map(v => ({ ...base, [key]: v }))),
    { ...base, title: '😀'.repeat(80) }, { ...base, url: 'https://example.test/' }, { ...base, tag: 'x/y' }]) {
    assert.deepEqual(errorOf(() => current.business.validateBusinessPushRequest(input)), errorOf(() => load('business').validateBusinessPushRequest(input)));
  }
  for (const name of ['BusinessPushRequestError','BarkDeviceError','ChannelSubscriptionError']) {
    const api = name.startsWith('Business') ? 'business' : name.startsWith('Bark') ? 'bark' : 'channels';
    class Derived extends current[api][name] {}
    const e = new Derived('code', 'field', 'message');
    assert(e instanceof Error); assert(e instanceof current[api][name]); assert(e instanceof Derived);
  }
});

test('business in-flight sharing, conflict, failed receipt write and durable retry match', async () => {
  async function scenario(api) {
    const input = { title: 'hi', body: 'message', type: 'strategy-test', tag: 'test', url: '/manage', dedupeKey: 'key' };
    let sends = 0, writes = 0, release;
    const held = new Promise(resolve => { release = resolve; });
    const receipt = file(), calls = [];
    const service = api.createBusinessPushService({ receiptsFile: receipt, now: () => 1800000000000, logger: quiet,
      sendPushToAll: async payload => { sends++; calls.push(clone(payload)); await held; return { subscriberCount: 1, deliveryCount: 1, failureCount: 0, staleCount: 0, remainingSubscriberCount: 1 }; },
      writeJson: (f, doc) => { if (++writes === 1) throw new Error('disk full'); fs.writeFileSync(f, JSON.stringify(doc)); } });
    const first = service.notify(input), second = service.notify(input);
    let conflict; try { await service.notify({ ...input, body: 'different' }); } catch (e) { conflict = [e.code, e.statusCode, e instanceof api.BusinessPushRequestError]; }
    release(); const replies = await Promise.all([first, second]);
    replies.push(await service.notify(input));
    const persisted = JSON.parse(fs.readFileSync(receipt, 'utf8'));
    const reloaded = api.createBusinessPushService({ receiptsFile: receipt, now: () => 1800000000001, logger: quiet, sendPushToAll: () => { throw new Error('must not resend'); } });
    replies.push(await reloaded.notify(input));
    return { sends, writes, calls, conflict, replies, persisted };
  }
  assert.deepEqual(await scenario(current.business), await scenario(load('business')));
});

test('webhook whitelist, private target checks, signature and retry sequence match', async () => {
  const old = load('actions');
  for (const address of ['0.0.0.0','10.1.2.3','127.0.0.1','169.254.0.1','172.16.0.1','100.127.0.1','192.168.1.1','8.8.8.8','::','::1','fc00::1','fe80::1','::ffff:127.0.0.1','2001:4860::8888','invalid']) {
    assert.equal(current.actions.isPrivateAddress(address), old.isPrivateAddress(address), address);
  }
  const sample = event('task.failed', { data: { goal: '😀'.repeat(90), stderr: 'private', conclusion: 'yes', summary: 'short', cancelled: 1 } });
  for (const include of [false, true, 1]) assert.equal(current.actions.webhookBody(sample, include), old.webhookBody(sample, include));
  assert.equal(current.actions.sign('fixture-only', 'body', '100'), old.sign('fixture-only', 'body', '100'));
  async function scenario(api) {
    const calls = []; let attempts = 0;
    const ctx = { now: () => 1800000000000, lookup: async host => { calls.push(['lookup', host]); return [{ address: '8.8.8.8' }]; },
      resolveSecret: (name, context) => { calls.push(['secret',name,context]); return 'fixture-only'; },
      sleep: async ms => calls.push(['sleep',ms]), httpPost: async (url, headers, body, timeout) => {
        calls.push(['post',String(url),headers,body,timeout]); if (++attempts === 1) throw { code: 'ETIMEDOUT' }; return attempts === 2 ? 429 : 204;
      } };
    const result = await api.ACTIONS.webhook(sample, { action: { url: 'https://fixture.test/hook', secretName: 'TEST' } }, ctx);
    const blocked = await api.ACTIONS.webhook(sample, { action: { url: 'http://localhost/blocked' } }, ctx);
    return { result, blocked, calls };
  }
  assert.deepEqual(await scenario(current.actions), await scenario(old));
});

test('inject and channel actions retain admission outcomes and task creation keys', async () => {
  async function scenario(api) {
    const calls = [], ctx = { now: () => 123, sessionInfo: () => ({ dirId: 'workspace', cli: 'codex' }),
      createSession: async request => { calls.push(['create',request]); return { sessionId: 'target' }; },
      injectPrompt: async (sid,prompt) => { calls.push(['inject',sid,prompt]); return { ok: false, code: 'target_busy' }; },
      notify: (...a) => { calls.push(['notify',...a]); return false; },
      deliverChannel: async (plugin,payload) => { calls.push(['channel',plugin,payload]); return { ok: true, deliveryId: 'receipt' }; } };
    const results = [await api.ACTIONS['inject-prompt'](event(), { id: 'r1', name: 'rule', action: { newSession: {}, prompt: 'continue {{conclusion}}' } }, ctx),
      await api.ACTIONS.notify(event(), { action: {} }, ctx),
      await api.ACTIONS.channel(event(), { id: 'r1', action: { plugin: 'wechat', target: 'friend' } }, ctx)];
    return { results, calls };
  }
  assert.deepEqual(await scenario(current.actions), await scenario(load('actions')));
});

test('hub subscriber snapshots, shallow freeze and runner guard retain ordering', () => {
  function scenario(api) {
    const calls = [], bus = new EventEmitter(); let uid = 0, currentRunner = true;
    const hub = api.createEventHub({ bus, now: () => 1000, randomUUID: () => `event-${++uid}`, logger: quiet, dirIdOf: () => 'd' });
    hub.start(); let unsubscribe;
    hub.subscribe(e => { calls.push(['a',e]); unsubscribe(); hub.subscribe(v => calls.push(['late',v])); });
    unsubscribe = hub.subscribe(e => calls.push(['b',e]));
    const value = hub.emit('task.finished','s',{ nested: {} });
    assert(Object.isFrozen(value)); assert(Object.isFrozen(value.data)); assert(!Object.isFrozen(value.data.nested));
    hub.subscribe(() => { currentRunner = false; }); hub.subscribe(e => calls.push(['guarded-last',e]));
    bus.emit('chat:turn-complete','s',{}, { resultDurable: true, turnId: 't', lineage: { kind: 'trigger' }, isCurrentRunner() { return currentRunner; } });
    const recent = hub.recent(); hub.stop(); return { calls, recent, listeners: bus.eventNames() };
  }
  assert.deepEqual(scenario(current.hub), scenario(load('hub')));
});

test('engine chains follow live edits, lineage and one-shot persistence', async () => {
  async function scenario(api) {
    const calls = [], writes = []; let listener, now = 1800000000000;
    const rule = { id: 'r', name: 'chain', enabled: true, on: ['task.finished'], cooldownMs: 0, once: true,
      action: { kind: 'inject-prompt', targetSessionId: 'target', prompt: 'work' }, then: [{ kind: 'notify', message: 'finished' }] };
    const engine = api.createEventRuleEngine({ hub: { subscribe(fn) { listener=fn;return () => {}; }, emit(...a) { calls.push(['emit',...a]); } },
      persistedSessions: new Map(), now: () => now, logger: quiet, store: { read: () => ({ rules: [clone(rule)] }), write: v => writes.push(clone(v)) },
      injectPrompt: async (...a) => { calls.push(['inject',...a]); return true; }, notify: (...a) => { calls.push(['notify',...a]); return true; } });
    engine.start(); listener(event()); await settle(); const parked = engine.pendingChains();
    listener(event('turn.completed', { sessionId: 'target', data: { lineageKind: 'user' } }));
    listener(event('task.finished', { sessionId: 'target' })); await settle();
    const waiting = engine.pendingChains();
    listener(event('turn.completed', { sessionId: 'target', data: { lineageKind: 'trigger' } }));
    const edited=engine.findGlobal('r'); edited.then[0].message='edited live';engine.replaceGlobal('r',edited);
    now++;listener(event('task.finished', { sessionId: 'target' })); await settle();
    const result = { calls, writes, parked, waiting, pending:engine.pendingChains(), rules:engine.listGlobal(), all:engine.listAll(), recent:engine.recentResults() };
    engine.stop(); return result;
  }
  assert.deepEqual(await scenario(current.engine), await scenario(load('engine')));
});

test('event host preserves missing/busy/admission failures and corrupt store errors', async () => {
  async function scenario(api) {
    const calls=[], rulesFile=file(); fs.writeFileSync(rulesFile,JSON.stringify({rules:[{id:'r',enabled:true,on:['task.finished'],action:{kind:'inject-prompt',prompt:'next'}}]}));
    const sessions=new Map([['s',{dirId:'d',cli:'codex'}]]),bus=new EventEmitter();
    const host=api.createEventsHost({bus,persistedSessions:sessions,chatSessions:new Map(),rulesFile,logger:quiet,saveBestEffort(){},
      latestAssistantConclusion:()=> 'conclusion',notify(){},admit:async(...a)=>{calls.push(a);throw new Error('refused');}});
    host.start();host.engine.handle(event());await settle();const runs=host.engine.recentResults().map(({ts,...r})=>r);await host.stop();
    fs.writeFileSync(rulesFile,'broken');const corrupt=errorOf(()=>api.readJsonFile(rulesFile));delete corrupt.error;
    return {calls,runs,corrupt,missing:api.readJsonFile(file()),listeners:bus.eventNames()};
  }
  assert.deepEqual(await scenario(current.host),await scenario(load('host')));
});

test('FCM in-flight unregistered result does not remove replacement binding', async () => {
  async function scenario(api) {
    let release, expired = true;
    const held = new Promise(resolve => { release = resolve; }), calls = [], storeFile = file();
    const store = api.createFcmDevices({ file: storeFile, now: () => 1800000000000, transport: {
      projectId: 'project', async send(token, data) {
        calls.push([token, clone(data)]); await held;
        return expired ? { ok: false, code: 'unregistered' } : { ok: true };
      },
    } });
    const first = { id: 'device_1234567890', binding: 'binding_1234567890', token: 'token_12345678901234567890', projectId: 'project', locale: 'en' };
    assert.equal(store.register(first).status, 200);
    assert.equal(store.register({ ...first, id: 'device_2234567890', token: 'token_22345678901234567890' }).status, 200);
    const pending = store.send(d => ({ title: d.locale }));
    const replacement = { ...first, binding: 'binding_0987654321', token: 'token_09876543210987654321' };
    assert.equal(store.register(replacement).status, 200); release();
    const result = await pending, status = store.status();
    assert.deepEqual(result, { ok: false, accepted: 0, failed: 2 });
    assert.equal(status.devices, 1, 'only the unchanged expired binding is removed');
    assert.deepEqual(JSON.parse(fs.readFileSync(storeFile, 'utf8')).devices,
      [{ id: replacement.id, binding: replacement.binding, token: replacement.token, locale: 'en', updatedAt: 1800000000000 }]);
    assert.equal(calls.length, 2);
    const firstId = calls[0][1].eventId;
    for (const [, data] of calls) {
      assert.match(data.eventId, /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/i);
      assert.equal(data.eventId, firstId, 'one broadcast shares one event ID');
    }
    expired = false;
    const nextResult = await store.send(d => ({ title: d.locale }));
    assert.deepEqual(nextResult, { ok: true, accepted: 1, failed: 0 });
    assert.equal(calls.length, 3);
    assert.match(calls[2][1].eventId, /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/i);
    assert.notEqual(calls[2][1].eventId, firstId, 'a later broadcast gets a new ID');
    return { result, status, nextResult, nextStatus: store.status(), calls: calls.map(([token, data], i) =>
      [token, { ...data, eventId: i < 2 ? '<broadcast-1>' : '<broadcast-2>' }]) };
  }
  assert.deepEqual(await scenario(current.fcm),await scenario(load('fcm')));
});

test('Bark URL normalization and channel storage/offline editing match frozen behavior', async () => {
  for(const url of ['https://api.day.app/key/example/message?x=1#tail','https://custom.test/prefix/key','http://user:pass@host/key','https://api.day.app/YOUR_KEY','https://api.day.app/',' bad url ']){
    assert.deepEqual(errorOf(()=>current.bark.normalizeBarkUrl(url)),errorOf(()=>load('bark').normalizeBarkUrl(url)));
  }
  async function scenario(api){
    let offline=false;const calls=[],f=file();
    const store=api.createChannelSubscriptions({file:f,now:()=>1800000000000,idFactory:()=> 'id1',logger:quiet,
      checkTarget:()=>offline?'channel plugin not running':null,deliver:async(plugin,payload)=>{calls.push([plugin,payload]);return {ok:true,receipt:'accepted'};}});
    store.upsert({plugin:'wechat',target:'friend'});offline=true;
    const edited=store.upsert({plugin:'wechat',target:'friend',categories:['error','question','error']});
    const sent=await store.dispatch({sessionId:'s',category:'error',summary:'failure',occurredAt:1800000000000});
    const result={edited,sent,calls,list:store.list(),disk:JSON.parse(fs.readFileSync(f,'utf8'))};store.stop();return result;
  }
  assert.deepEqual(await scenario(current.channels),await scenario(load('channels')));
});

test('runtime strips secrets, invalidates queued classifications and sends localized notifications', async () => {
  const tails=['\x1b[31mred\x1b[0m\u0000x','Bearer token-123 api_key=secret /Users/person/folder /home/person/x','TOKEN is "somevalue" sk-fixturelongvalue ?access_token=longvalue'];
  for(const value of tails){assert.equal(current.runtime.stripAnsi(value),load('runtime').stripAnsi(value));assert.equal(current.runtime.redactClassifierTail(value),load('runtime').redactClassifierTail(value));}
  async function scenario(api){
    const calls=[],jobs=[],timers=[];let release;const held=new Promise(r=>{release=r;});
    const push={cfg:{BARK_URL:'',WEBHOOK_URL:''},subscriptions:new Map([['fixture',{}]]),globalStats:{},businessPush:{notify(){}},saveSubscriptions(){},
      sendPushToAll:factory=>{calls.push(['web',factory({locale:'en'})]);},sendBarkNotification:(...a)=>calls.push(['bark',...a]),sendWebhookNotification:v=>calls.push(['webhook',v]),
      channelSubscriptions:{hasEnabled:()=>true,dispatch:v=>calls.push(['plugin',v])}};
    const runtime=api.createPushRuntime({push,sessions:new Map([['s',{cwd:'/fixture'}]]),persistedSessions:new Map([['s',{label:'task',cwd:'/fixture'}]]),workspaceClients:new Map(),chatSessions:new Map(),
      getAuxQueue:()=>({enqueue:async spec=>{jobs.push(spec);return held;}}),getTaskState:()=>({classifyState:'P'}),setTaskState:(...a)=>calls.push(['set',...a]),
      parseClassifyResult:v=>({state:'D',text:v}),dispatchStateAction:(...a)=>calls.push(['dispatch',...a]),logger:quiet,now:()=>1800000000000,
      timers:{setTimeout(fn){timers.push(fn);return timers.length;},clearTimeout(){}},minChars:1,cooldownMs:0});
    runtime.onOutput('s','Bearer secret task');timers.at(-1)();await settle();runtime.onInput('s');release({text:'done'});await settle();
    const sent=runtime.notify('s','waiting','message',{classifyState:'B'});
    runtime.notify('s','error','shutdown',{errorCategory:'cancel_shutdown'});runtime.notifyHost({title:'plugin failed',source:'wechat',key:'offline'});
    runtime.stop();timers[0]();return {calls,jobs,sent,after:runtime.onOutput('s','ignored')};
  }
  assert.deepEqual(await scenario(current.runtime),await scenario(load('runtime')));
});

test('service keeps Map identity, delivery accounting and SDK singleton behavior', async () => {
  const previous=process.env.MULTICC_DATA_DIR, webpush=require('web-push'),original=webpush.sendNotification;
  const oldDate=Date.now;Date.now=()=>1800000000000;
  try{
    const data=path.join(scratch,'service');fs.mkdirSync(data);process.env.MULTICC_DATA_DIR=data;
    webpush.sendNotification=async sub=>{if(sub.endpoint==='gone'){throw Object.assign(new Error('gone'),{statusCode:410});}};
    async function scenario(push){
      const identities=[push.subscriptions,push.cfg,push.healthStats];push.subscriptions.clear();push.healthStats.clear();
      for(const endpoint of ['good','gone'])push.subscriptions.set(endpoint,{endpoint});
      const result=await push.sendPushToAll({title:'fixture'});push.saveSubscriptions();push.loadSubscriptions();push.applyEnvUpdates({BARK_URL:'fixture',WEBHOOK_URL:''});
      assert.strictEqual(push.subscriptions,identities[0]);assert.strictEqual(push.cfg,identities[1]);assert.strictEqual(push.healthStats,identities[2]);
      const out={result,subscriptions:[...push.subscriptions],health:[...push.healthStats],stats:clone(push.globalStats),cfg:clone(push.cfg)};
      push.channelSubscriptions.stop();return out;
    }
    assert.deepEqual(await scenario(current.service.createPushService()),await scenario(load('service')));
  }finally{Date.now=oldDate;webpush.sendNotification=original;if(previous===undefined)delete process.env.MULTICC_DATA_DIR;else process.env.MULTICC_DATA_DIR=previous;}
});

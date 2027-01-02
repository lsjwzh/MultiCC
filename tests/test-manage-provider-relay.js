'use strict';

// Client-side guard for public/manage-provider-relay.js: the share-code parser
// must round-trip the server's relay-share payload (src/routes/providers.js)
// and reject anything malformed — the import dialog pastes untrusted text.

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const ROOT = path.join(__dirname, '..');
const SOURCE_PATH = path.join(ROOT, 'public', 'manage-provider-relay.js');
const BASE_URL_OPTIONS_PATH = path.join(ROOT, 'public', 'base-url-options.js');

function loadModule() {
  const context = vm.createContext({
    atob,
    URL,
    document: { createElement: () => ({ style: {}, querySelector: () => null }), body: { appendChild() {} } },
    location: { origin: 'http://127.0.0.1:3000' },
    navigator: {},
  });
  // The candidate-address list is shared with the session-share dialog, so
  // manage.html loads base-url-options.js first and the relay module reads it.
  // Run both here for the same reason: loading the relay module alone would
  // leave this test passing against a collector the page no longer uses.
  vm.runInContext(fs.readFileSync(BASE_URL_OPTIONS_PATH, 'utf8'), context, { filename: 'base-url-options.js' });
  vm.runInContext(fs.readFileSync(SOURCE_PATH, 'utf8'), context, { filename: 'manage-provider-relay.js' });
  return context;
}

function encode(payload) {
  return 'mcrelay1.' + Buffer.from(JSON.stringify(payload), 'utf8').toString('base64url');
}

test('parseRelayShareCode round-trips the server relay-share payload', () => {
  const ctx = loadModule();
  const payload = {
    v: 1,
    kind: 'multicc-relay',
    name: 'GLM · 借道',
    appType: 'claude',
    baseUrl: 'https://relay.example/claude-proxy/glm/remote',
    authToken: 'relay-pxy',
  };
  const { payload: parsed, error } = ctx.parseRelayShareCode(encode(payload));
  assert.equal(error, undefined);
  // JSON-normalize: the parsed object lives in the vm realm, so its prototype
  // is not this realm's Object.prototype and deepStrictEqual would trip.
  assert.deepEqual(JSON.parse(JSON.stringify(parsed)), payload);
});

test('relayProviderInput carries the shared model catalog into provider creation', () => {
  const ctx = loadModule();
  const input = ctx.relayProviderInput({
    appType: 'codex',
    name: 'OpenAI Official · 借道',
    baseUrl: 'https://relay.example/codex-proxy/official',
    authToken: 'relay-pxy',
    model: 'gpt-5.6-sol',
    models: ['gpt-5.6-sol', 'gpt-5.6-terra', 'gpt-5.6-sol', ''],
  });
  assert.deepEqual(JSON.parse(JSON.stringify(input)), {
    appType: 'codex',
    name: 'OpenAI Official · 借道',
    baseUrl: 'https://relay.example/codex-proxy/official',
    authToken: 'relay-pxy',
    model: 'gpt-5.6-sol',
    models: ['gpt-5.6-sol', 'gpt-5.6-terra'],
  });

  // 分享方式写在分享码里（v3 起），导入端照着建线路，不再自己勾选。
  const withCliRelay = ctx.relayProviderInput({
    appType: 'claude',
    name: 'Claude · 借道',
    baseUrl: 'https://relay.example/claude-proxy/abc/remote',
    authToken: 'mcr1.tok',
    mode: 'cli',
  });
  assert.equal(withCliRelay.cliRelay, true);
  const withProxy = ctx.relayProviderInput({
    appType: 'claude',
    name: 'Claude · 借道',
    baseUrl: 'https://relay.example/claude-proxy/abc/remote',
    authToken: 'mcr1.tok',
    mode: 'proxy',
  });
  assert.equal(withProxy.cliRelay, undefined);
});

test('v3 share codes carry the share mode chosen at share time', () => {
  const ctx = loadModule();
  for (const [appType, mode, expected] of [
    ['claude', 'proxy', 'proxy'],
    ['claude', 'cli', 'cli'],
    ['codex', 'cli', 'cli'],
    // 反重力没有 HTTP 反代通道：码里写什么都没用，解析结果必须是 cli。
    ['agy', 'proxy', 'cli'],
    ['agy', undefined, 'cli'],
  ]) {
    const payload = {
      v: 3,
      kind: 'multicc-relay',
      name: 'X · 借道',
      appType,
      baseUrl: 'https://relay.example/a/remote',
      authToken: 'mcr1.abcdefghijklmnop.secret',
      ...(mode ? { mode } : {}),
    };
    const parsed = ctx.parseRelayShareCode(encode(payload));
    assert.equal(parsed.error, undefined, `${appType}/${mode}`);
    assert.equal(parsed.payload.mode, expected, `${appType}/${mode}`);
  }
  // 旧版分享码没有 mode：导入仍看成反代，但界面要如实说明而不是猜。
  const legacy = ctx.parseRelayShareCode(encode({
    v: 2, kind: 'multicc-relay', name: 'GLM', appType: 'claude',
    baseUrl: 'https://relay.example/claude-proxy/glm/remote', authToken: 'mcr1.a.b',
  }));
  assert.equal(legacy.error, undefined);
  assert.equal(legacy.payload.mode, undefined);
  assert.match(fs.readFileSync(SOURCE_PATH, 'utf8'), /旧版分享码没有记录分享方式/);
});

test('v2 share codes preserve the independently-scoped relay credential', () => {
  const ctx = loadModule();
  const payload = {
    v: 2,
    kind: 'multicc-relay',
    relayShareId: 'abcdefghijklmnop',
    name: 'GLM · 借道',
    appType: 'claude',
    baseUrl: 'https://relay.example/claude-proxy/glm/remote',
    authToken: 'mcr1.abcdefghijklmnop.manual-secret',
  };
  const parsed = ctx.parseRelayShareCode(encode(payload));
  assert.equal(parsed.error, undefined);
  assert.deepEqual(JSON.parse(JSON.stringify(parsed.payload)), payload);
});

test('parseRelayShareCode rejects malformed or untrusted codes', () => {
  const ctx = loadModule();
  const bad = [
    ['', 'empty'],
    ['not-a-code', 'missing prefix'],
    ['mcrelay1.!!!', 'corrupt base64'],
    [encode({ kind: 'other' }), 'wrong kind'],
    [encode({ kind: 'multicc-relay', appType: 'gpt', baseUrl: 'https://x', authToken: 't' }), 'bad appType'],
    [encode({ kind: 'multicc-relay', appType: 'claude', baseUrl: 'javascript:alert(1)', authToken: 't' }), 'non-http baseUrl'],
    [encode({ kind: 'multicc-relay', appType: 'codex', baseUrl: 'https://x', authToken: '' }), 'missing token'],
  ];
  for (const [code, label] of bad) {
    const result = ctx.parseRelayShareCode(code);
    assert.ok(result.error, `must reject: ${label}`);
    assert.equal(result.payload, undefined, `must not leak payload: ${label}`);
  }
});

test('_relayBaseOptions collects, filters and dedupes candidate addresses', async () => {
  const ctx = loadModule();
  ctx.providerApi = {
    json: async (url) => {
      if (url === '/api/server-info') return {
        ip: '192.168.1.10', port: 3000,
        lanUrls: ['http://192.168.1.10:3000', 'http://10.0.0.10:3000'],
      };
      if (url === '/api/settings/tunnel') return {
        config: {
          tailscale: { url: '' },
          phddns: { url: 'https://abc.vicp.fun/manage' },
          natapp: { url: 'ftp://bad-scheme' },
        },
        providers: { tailscale: { publicUrl: 'https://x.tailnet.ts.net/' }, phddns: {} },
      };
      throw new Error(`unexpected url: ${url}`);
    },
  };
  const opts = JSON.parse(JSON.stringify(await ctx._relayBaseOptions()));
  assert.deepEqual(opts.map(o => o.url), [
    'http://127.0.0.1:3000',
    'http://192.168.1.10:3000',
    'http://10.0.0.10:3000',
    'https://x.tailnet.ts.net',
    'https://abc.vicp.fun/manage',
  ]);
  // scope 是「外面的人打不打得开」，分享对话框据此挑默认根域：没有它就只能
  // 按列表位置猜，而第 0 项永远是本机地址。
  assert.deepEqual(opts.map(o => o.scope), ['local', 'lan', 'lan', 'public', 'public']);
  // origin 是剥掉路径的根域。分享链接以根为基准拼 /share/<token>，照搬带路径的
  // url 会拼出一条指错地方的链接，所以两个字段都要有。
  assert.equal(opts[4].url, 'https://abc.vicp.fun/manage');
  assert.equal(opts[4].origin, 'https://abc.vicp.fun');
});

test('base-url-options drops credentialed addresses and labels reachability', async () => {
  const ctx = loadModule();
  const opts = JSON.parse(JSON.stringify(await ctx.multiccBaseUrlOptions({
    json: async (url) => {
      if (url === '/api/server-info') {
        return { lanUrls: ['http://192.168.1.10:3000', 'http://user:pw@192.168.1.10:3000', 'http://127.0.0.1:3000'] };
      }
      if (url === '/api/settings/tunnel') {
        return {
          config: { tailscale: { url: 'https://mac.example-host.ts.net/' }, natapp: { url: 'ftp://bad-scheme' } },
          providers: { cpolar: { publicUrl: 'https://abc.cpolar.cn' } },
        };
      }
      throw new Error(`unexpected url: ${url}`);
    },
  })));
  assert.deepEqual(opts.map(o => o.origin), [
    'http://127.0.0.1:3000',
    'http://192.168.1.10:3000',
    'https://mac.example-host.ts.net',
    'https://abc.cpolar.cn',
  ]);
  assert.deepEqual(opts.map(o => o.scope), ['local', 'lan', 'public', 'public']);
  // 带凭据的地址一旦拼进分享链接就是把凭据递给了接收方。
  assert.equal(opts.some(o => o.url.includes('user:pw')), false);
});

test('base-url-options still offers the page address when every probe is dead', async () => {
  const ctx = loadModule();
  // 上下文里没有 fetch：探活接口全挂时也必须给出可选项，否则选根域的对话框
  // 会是一个空下拉，用户连生成按钮都点不下去。
  const opts = JSON.parse(JSON.stringify(await ctx.multiccBaseUrlOptions()));
  assert.deepEqual(opts.map(o => o.origin), ['http://127.0.0.1:3000']);
  assert.equal(opts[0].scope, 'local');
});

test('base-url choices dedupe by root and default to the reachable one', async () => {
  const ctx = loadModule();
  // 把同一个根域写成三种样子：带路径、带尾斜杠、裸根。选根域的下拉里出现三条
  // 一模一样的地址只会让人犹豫，所以按 origin 收敛成一条。
  const choices = JSON.parse(JSON.stringify(await ctx.multiccBaseUrlChoices({
    json: async (url) => {
      if (url === '/api/server-info') return { lanUrls: ['http://192.168.1.10:3000'] };
      if (url === '/api/settings/tunnel') return { config: { tailscale: { url: 'https://abc.vicp.fun/manage/' } } };
      throw new Error(`unexpected url: ${url}`);
    },
  })));
  assert.deepEqual(choices.map(o => o.origin), [
    'http://127.0.0.1:3000',
    'http://192.168.1.10:3000',
    'https://abc.vicp.fun',
  ]);
  // 列表第一项永远是「当前页面地址」，多半是 127.0.0.1 —— 默认值必须另算。
  assert.equal(ctx.multiccPreferredBaseUrl(choices).origin, 'https://abc.vicp.fun');
  assert.equal(ctx.multiccPreferredBaseUrl([]), null);
  // 没有公网时，局域网次之，本机垫底。
  const lanOnly = choices.filter(o => o.scope === 'lan');
  assert.equal(ctx.multiccPreferredBaseUrl(lanOnly).origin, 'http://192.168.1.10:3000');
  assert.equal(ctx.multiccPreferredBaseUrl(choices.filter(o => o.scope === 'local')).origin, 'http://127.0.0.1:3000');
});

test('the share dialog and the relay dialog pick roots from one collector', () => {
  const chat = fs.readFileSync(path.join(ROOT, 'public', 'chat.html'), 'utf8');
  const chatModalsPath = path.join(ROOT, 'public', 'chat-modals.js');
  const chatJs = [
    fs.readFileSync(path.join(ROOT, 'public', 'chat.js'), 'utf8'),
    fs.existsSync(chatModalsPath) ? fs.readFileSync(chatModalsPath, 'utf8') : '',
  ].join('\n');
  const air = fs.readFileSync(path.join(ROOT, 'public', 'air.html'), 'utf8');
  const relay = fs.readFileSync(SOURCE_PATH, 'utf8');

  // 两个对话框问的是同一个问题。分成两份实现就会各自漂移 —— 一边加了新的穿透
  // 方式，另一边不知道。
  const tag = '<script src="base-url-options.js"></script>';
  assert.ok(chat.includes(tag), 'chat.html must load the shared collector for the share dialog');
  assert.ok(air.indexOf(tag) >= 0 && air.indexOf(tag) < air.indexOf('<script src="manage-provider-relay.js"></script>'),
    'air.html must load the shared collector before the relay module');
  assert.match(relay, /multiccBaseUrlOptions\(\{ json: \(url\) => providerApi\.json\(url\) \}\)/);
  // 两个分享对话框（整个会话 / 选中的消息）都用同一个下拉、都要把选中的根域发上去。
  assert.equal(chatJs.split('multiccMountBaseUrlSelect(baseSel);').length - 1, 2,
    '两个分享对话框都要用同一个下拉填充');
  assert.equal(chatJs.split('if (baseSel.value) body.publicBaseUrl = baseSel.value;').length - 1, 2,
    '两个分享对话框都要把选中的根域发上去');
  // 探活只能有一份。这两个文件里再出现这些路径，就说明有人又抄了一遍。
  assert.doesNotMatch(chatJs, /\/api\/settings\/tunnel/);
  assert.doesNotMatch(relay, /\/api\/settings\/tunnel/);
  assert.doesNotMatch(chatJs, /\/api\/server-info/);
});

test('air.html loads the relay module before the panel that mounts its buttons', () => {
  const html = fs.readFileSync(path.join(ROOT, 'public', 'air.html'), 'utf8');
  const panel = fs.readFileSync(path.join(ROOT, 'public', 'air-provider-advanced.js'), 'utf8');
  const relay = html.indexOf('<script src="manage-provider-relay.js"></script>');
  const advanced = html.indexOf('<script src="air-provider-advanced.js"></script>');
  assert.ok(relay >= 0 && advanced > relay, 'relay module must be loaded before air-provider-advanced.js');
  // 旧页那两颗按钮写在 HTML 里（onclick="manageRelayShares()"）；现在由面板画，
  // 调的还是模块导出的同两个全局函数。
  assert.match(panel, /root\.manageRelayShares\?\.\(\)/);
  assert.match(panel, /root\.importRelayProvider\?\.\(\)/);
});

test('all providers can be shared; only the two terminal-following routes hide delete', () => {
  const source = fs.readFileSync(path.join(ROOT, 'public', 'air-provider.js'), 'utf8');
  const start = source.indexOf('function renderProviderCard(provider)');
  assert.ok(start >= 0, 'renderProviderCard must exist');
  const body = source.slice(start, source.indexOf('\n  }', start));
  const relay = body.indexOf("t('airProviderRelayShare')");
  const guard = body.indexOf('if (!terminal)');
  const del = body.indexOf("t('airProviderDelete')");
  // 官方 Provider 也能借道：服务端 relay-share 与代理链路都支持，接收方只拿
  // provider 范围凭据。把分享按钮关进 !isOfficial 分支就是「官方账号无法对外借道」
  // 的那个 bug，这里守住它不能再回去。
  assert.ok(relay >= 0, 'relay-share action must render');
  assert.ok(guard >= 0 && relay < guard,
    'relay-share must not be gated behind terminal/account identity');
  // 独立账号和 API Key 都能删；只有“同终端”两条内置线路不可删。
  assert.ok(del > guard,
    'delete must be shown for every route except the fixed terminal route');
});

test('new device sharing generates a per-link credential and exposes inventory/revocation controls', () => {
  const source = fs.readFileSync(SOURCE_PATH, 'utf8');
  assert.match(source, /function _newRelayCredential\(\)/);
  assert.match(source, /json: \{ publicBaseUrl:[^}]+token: shareCredential/);
  assert.doesNotMatch(source, /data-k="token"|data-act="tokengen"/,
    'the UI generates an independent credential without asking the user to understand or type one');
  assert.match(source, /\/api\/provider-relay-shares\?/);
  assert.match(source, /share\.totalTokens/);
  assert.match(source, /share\.todayTokens/);
  assert.match(source, /method: 'DELETE'/);
  assert.doesNotMatch(source, /\/api\/settings\/proxy-token/);
  assert.doesNotMatch(source, /RELAY_TOKEN_UNSET/);
});

test('imported relay lines and recorded shares expose a copy-again action', () => {
  const ctx = loadModule();
  const imported = { appType: 'claude', hasToken: true, baseUrl: 'https://lender.example:3000/claude-proxy/acct/remote' };
  assert.equal(ctx.isRelayImportProvider(imported), true);
  assert.equal(ctx.isRelayImportProvider({ appType: 'codex', hasToken: true, baseUrl: 'https://l.example/codex-proxy/official' }), true);
  assert.equal(ctx.isRelayImportProvider({ ...imported, hasToken: false }), false, 'no stored credential, nothing to copy');
  assert.equal(ctx.isRelayImportProvider({ ...imported, baseUrl: 'http://127.0.0.1:3000/claude-proxy/acct/remote' }), false, 'loopback is the local CPR pipeline');
  assert.equal(ctx.isRelayImportProvider({ appType: 'claude', hasToken: true, baseUrl: 'https://api.deepseek.com/anthropic' }), false);
  assert.equal(ctx.isRelayImportProvider({ appType: 'codex', hasToken: true, baseUrl: 'https://l.example/claude-proxy/acct/remote' }), false, 'protocol must match');

  const card = fs.readFileSync(path.join(ROOT, 'public', 'air-provider.js'), 'utf8');
  assert.match(card, /isRelayImportProvider\?\.\(provider\)/);
  assert.match(card, /t\('airProviderRelayCopyImport'\)/);
  const source = fs.readFileSync(SOURCE_PATH, 'utf8');
  assert.match(source, /\/relay-import-code/);
  assert.match(source, /\/api\/provider-relay-shares\/\$\{encodeURIComponent\(shareId\)\}\/code/);
  assert.match(source, /share\.recoverable/);
  const zh = JSON.parse(fs.readFileSync(path.join(ROOT, 'app', 'assets', 'i18n', 'zh.json'), 'utf8'));
  const en = JSON.parse(fs.readFileSync(path.join(ROOT, 'app', 'assets', 'i18n', 'en.json'), 'utf8'));
  assert.equal(zh.airProviderRelayCopyImport, '复制原始导入信息');
  assert.ok(en.airProviderRelayCopyImport);
});

test('the copy-import button primes the Air globals the dialog depends on', () => {
  // Air never loads manage.js; providerApi/showToast exist only after prepare().
  // Skipping it made the click a silent ReferenceError (no dialog, empty clipboard).
  const card = fs.readFileSync(path.join(ROOT, 'public', 'air-provider.js'), 'utf8');
  const at = card.indexOf("t('airProviderRelayCopyImport')");
  assert.ok(at >= 0);
  const handler = card.slice(at, card.indexOf('}));', at));
  const prepare = handler.indexOf('MultiCCAirProviderAdvanced?.prepare(context)');
  const copy = handler.indexOf('copyRelayImportInfo');
  assert.ok(prepare >= 0 && copy > prepare, 'prepare(context) must run before copyRelayImportInfo');

  // And the failure path must render inside the overlay, not depend on showToast.
  const src = fs.readFileSync(SOURCE_PATH, 'utf8');
  const fn = src.slice(src.indexOf('async function copyRelayImportInfo'), src.indexOf('async function copyRelayShareCode'));
  assert.doesNotMatch(fn, /showToast/);
  assert.match(fn, /无法复制原始导入信息/);
});

test('copy reports the real clipboard outcome instead of always claiming success', async () => {
  const ctx = loadModule();
  const el = () => ({ focus() {}, select() {}, setSelectionRange() {} });
  // Secure context: the async clipboard API wins.
  let written = null;
  ctx.navigator = { clipboard: { writeText: async text => { written = text; } } };
  assert.equal(await ctx._relayCopyText('mcrelay1.abc', el()), true);
  assert.equal(written, 'mcrelay1.abc');
  // Plain-http LAN access: no clipboard API, execCommand decides.
  ctx.navigator = {};
  ctx.document.execCommand = () => true;
  assert.equal(await ctx._relayCopyText('mcrelay1.abc', el()), true);
  ctx.document.execCommand = () => false;
  assert.equal(await ctx._relayCopyText('mcrelay1.abc', el()), false, 'a refused copy must not be reported as success');
  // Clipboard API present but rejecting (permission denied) falls back, then reports honestly.
  ctx.navigator = { clipboard: { writeText: async () => { throw new Error('denied'); } } };
  ctx.document.execCommand = () => { throw new Error('blocked'); };
  assert.equal(await ctx._relayCopyText('mcrelay1.abc', el()), false);

  const status = { textContent: '', className: '' };
  ctx._relayCopyResult(status, true);
  assert.match(status.textContent, /已复制/);
  assert.match(status.className, /ok/);
  ctx._relayCopyResult(status, false);
  assert.match(status.textContent, /手动复制/);
  assert.match(status.className, /err/);

  // The dialogs must show the result inside the overlay (a toast is hidden behind it).
  const source = fs.readFileSync(SOURCE_PATH, 'utf8');
  assert.doesNotMatch(source, /showToast\('分享码已复制'\)/);
});

test('advanced provider options use goal-based choices instead of advanced-account jargon', () => {
  const panel = fs.readFileSync(path.join(ROOT, 'public', 'air-provider-advanced.js'), 'utf8');
  const zh = JSON.parse(fs.readFileSync(path.join(ROOT, 'app', 'assets', 'i18n', 'zh.json'), 'utf8'));
  assert.doesNotMatch(panel, /choice\('official'/);
  assert.match(panel, /choice\('device'/);
  assert.match(panel, /choice\('native'/);
  assert.match(panel, /panel\.hidden = panel\.dataset\.section !== key/);
  assert.equal(zh.airAdminAdvancedAccounts, '更多连接方式');
  assert.equal(zh.airProviderAdvRelayTitle, '跨设备共享线路');
  assert.equal(zh.airProviderRelayShare, '共享到其他设备');
  for (const key of ['airAdminAdvancedAccounts', 'airProviderAdvancedTitle', 'airProviderAdvRelayTitle',
    'airProviderAdvRelayImport', 'airProviderAdvRelayRecords', 'airProviderRelayShare']) {
    assert.doesNotMatch(zh[key], /高级账号|借道/, `${key} should use plain, task-oriented language`);
  }
});

test('Flutter Provider settings put accounts in New Provider and keep only low-frequency deep links', () => {
  const app = fs.readFileSync(path.join(ROOT, 'app', 'lib', 'screens', 'provider_screen.dart'), 'utf8');
  for (const text of [
    '更多连接方式',
    '使用 API Key',
    '添加登录账号',
    '连接或共享另一台设备',
    '单独登录 ZCode / Kimi',
  ]) assert.ok(app.includes(text), `Flutter Provider screen should include: ${text}`);
  assert.ok(!app.includes('切换 Claude / Codex 登录账号'));
  assert.doesNotMatch(app, /高级账号与借道|借道分享|打开完整 Provider 控制器/);
  assert.match(app, /createProviderAccount\(vendor/);
  assert.match(app, /'providerConnection': section/);
  assert.match(app, /buildHttpUrl\('\/air'\)/);
});

test('远程 CLI 开关在新建时就能出现，可见性跟随 Base URL 输入而不是已保存的 provider', () => {
  const web = fs.readFileSync(path.join(ROOT, 'public', 'air-provider.js'), 'utf8');
  // 可见性按当前输入现算：类型 + Base URL，新建（provider 为 null）同样生效。
  assert.match(web, /function syncCliRelayVisibility\(\)/);
  assert.match(web, /form\.elements\.baseUrl\.value\.trim\(\)/);
  assert.match(web, /box\.hidden = !relay/);
  assert.match(web, /form\.elements\.baseUrl\.addEventListener\('input', syncCliRelayVisibility\)/);
  assert.match(web, /form\.elements\.cliRelay\.checked = provider\?\.cliRelay === true;\s+syncCliRelayVisibility\(\);/);
  // 旧的「只有已保存的借道线路才显示」判断必须消失。
  assert.doesNotMatch(web, /const isRelayImport = !!provider/);

  const app = fs.readFileSync(path.join(ROOT, 'app', 'lib', 'screens', 'provider_screen.dart'), 'utf8');
  assert.match(app, /bool get _showCliRelay =>/);
  assert.match(app, /isRelayBaseUrl\(_baseUrl\.text\.trim\(\)\)/);
  assert.match(app, /_baseUrl\.addListener\(_onBaseUrlChanged\)/);
  assert.match(app, /if \(_showCliRelay\) \.\.\.\[/);
  assert.equal((app.match(/cliRelay: _showCliRelay \? _cliRelay : null/g) || []).length, 2);
});

// SSH 借用码（mcssh1.）不是借道码：载荷里带私钥，导入后会写成 0600 文件并
// 走 transport=ssh。两种码必须互不串味，否则导入端会拿着私钥去当 Bearer 用。
const FAKE_SSH_KEY_BEGIN = ['-----BEGIN', 'OPENSSH PRIVATE KEY-----'].join(' ');
const FAKE_SSH_KEY_END = ['-----END', 'OPENSSH PRIVATE KEY-----'].join(' ');

function encodeSsh(payload) {
  return 'mcssh1.' + Buffer.from(JSON.stringify(payload), 'utf8').toString('base64url');
}

test('parseSshShareCode round-trips the ssh borrow payload', () => {
  const ctx = loadModule();
  const payload = {
    v: 1,
    kind: 'multicc-ssh',
    name: '本机反重力 · SSH 借用',
    appType: 'agy',
    sshTarget: 'me@10.0.0.5',
    sshPort: 2222,
    identityKey: `${FAKE_SSH_KEY_BEGIN}\nabc\n${FAKE_SSH_KEY_END}\n`,
    fileMode: 'mutagen',
    shareId: '0123456789abcdef',
  };
  const { payload: parsed, error } = ctx.parseSshShareCode(encodeSsh(payload));
  assert.equal(error, undefined);
  assert.deepEqual(JSON.parse(JSON.stringify(parsed)), payload);
});

test('parseSshShareCode defaults a missing fileMode to mutagen', () => {
  const ctx = loadModule();
  const parsed = ctx.parseSshShareCode(encodeSsh({
    kind: 'multicc-ssh',
    appType: 'agy',
    sshTarget: 'me@host',
    identityKey: `${FAKE_SSH_KEY_BEGIN}\nx\n${FAKE_SSH_KEY_END}`,
  })).payload;
  assert.equal(parsed.fileMode, 'mutagen');
});

test('parseSshShareCode rejects malformed or cross-kind codes', () => {
  const ctx = loadModule();
  assert.match(ctx.parseSshShareCode('mcrelay1.abc').error, /mcssh1\./);
  assert.match(ctx.parseSshShareCode('').error, /mcssh1\./);
  assert.match(ctx.parseSshShareCode(encodeSsh({ kind: 'multicc-relay', appType: 'agy' })).error, /不是 MultiCC SSH 借用码/);
  assert.match(ctx.parseSshShareCode(encodeSsh({ kind: 'multicc-ssh', appType: 'claude', sshTarget: 'h' })).error, /只支持反重力/);
  assert.match(ctx.parseSshShareCode(encodeSsh({ kind: 'multicc-ssh', appType: 'agy', sshTarget: '' })).error, /缺少 SSH 目标/);
  assert.match(ctx.parseSshShareCode(encodeSsh({ kind: 'multicc-ssh', appType: 'agy', sshTarget: 'h' })).error, /缺少借用的私钥/);
  assert.match(
    ctx.parseSshShareCode(encodeSsh({ kind: 'multicc-ssh', appType: 'agy', sshTarget: 'h', identityKey: FAKE_SSH_KEY_BEGIN, fileMode: 'weird' })).error,
    /同步方式无效/,
  );
});

test('the relay parser does not accept an ssh borrow code', () => {
  const ctx = loadModule();
  const { error } = ctx.parseRelayShareCode(encodeSsh({ kind: 'multicc-ssh', appType: 'agy' }));
  assert.match(error, /mcrelay1\./);
});

// 两个独立导入入口（Remote MCP / Mutagen）共用解析器：选错类型要指回正确入口。
test('shareCodeKindError points a mismatched code at the other import entry', () => {
  const ctx = loadModule();
  const relayCode = encode({ kind: 'multicc-relay', appType: 'agy', baseUrl: 'https://h/p', token: 'mcr1.a.b' });
  const sshCode = encodeSsh({ kind: 'multicc-ssh', appType: 'agy', sshTarget: 'me@h', identityKey: FAKE_SSH_KEY_BEGIN });
  assert.equal(ctx.shareCodeKindError('relay', relayCode), '');
  assert.equal(ctx.shareCodeKindError('ssh', sshCode), '');
  assert.match(ctx.shareCodeKindError('ssh', relayCode), /Remote MCP 分享码/);
  assert.match(ctx.shareCodeKindError('relay', sshCode), /Mutagen（SSH）分享码/);
  assert.equal(ctx.shareCodeKindError('', sshCode), '');
});

// 撤销分享后的“是否一并删除自动建账号”判断：只有分享流程自动建的账号
// （source=share-local）且已没有任何在用分享时才提示删除。
test('sharedAccountCleanupDecision only offers deletion for the last share of a share-local account', () => {
  const ctx = loadModule();
  const account = { id: 'aaaaaaaaaaaaaaaa', source: 'share-local' };
  assert.equal(ctx.sharedAccountCleanupDecision(null, [], []), false);
  assert.equal(ctx.sharedAccountCleanupDecision({ id: 'a', source: 'import' }, [], []), false);
  assert.equal(ctx.sharedAccountCleanupDecision(account, [{ status: 'active' }], []), false);
  assert.equal(ctx.sharedAccountCleanupDecision(account, [], [{ accountId: 'aaaaaaaaaaaaaaaa' }]), false);
  assert.equal(ctx.sharedAccountCleanupDecision(account, [{ status: 'revoked' }], []), true);
  assert.equal(ctx.sharedAccountCleanupDecision(account, [], []), true);
});

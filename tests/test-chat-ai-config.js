'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const ai = require('../public/chat-ai-config');
const autoEditor = require('../public/auto-provider-editor');
const providerCatalog = require('../public/provider-catalog');

const ROOT = path.join(__dirname, '..');
// 显示名只有一份（2026-09-26 扶正）：Anthropic 这条常驻车道的**大字**是产品名
// Claude，**小字**才是引擎名 Claude Agent SDK（内部 id 仍是 claude-exp）。这张表
// 原本在四个地方各有一份（chat.js 的 CLI_META、air-task-settings.js 的 CLI_LABELS…），
// 现在 Web 侧只有 public/provider-catalog.js 一份，服务端权威表在
// src/cli/cli-capability.js；三端一致性由 tests/test-cli-display-parity.js 锁。
test('the retired claude-exp id shows as "Claude" with the engine line "Claude Agent SDK", never "Claude Exp"', () => {
  assert.equal(providerCatalog.cliDisplayName('claude-exp'), 'Claude');
  assert.equal(providerCatalog.cliMeta('claude-exp').label, 'Claude');
  assert.equal(providerCatalog.cliMeta('claude-exp').engine, 'Claude Agent SDK');
  assert.deepEqual([...providerCatalog.cliMeta('claude-exp').kinds], ['chat', 'terminal']);
  assert.equal(providerCatalog.cliDisplayName('claude'), 'Claude');
  assert.equal(providerCatalog.cliEngine('claude'), 'Claude Agent SDK');
  assert.equal(providerCatalog.cliShortMark('claude-exp'), 'C');
  // 页面不再各持一份标签表：这些文件里不该再出现 claude-exp 的字面标签。
  const anyUi = ['public/chat.js', 'public/air-task-settings.js', 'native/addon/src/claude_adapter.rs', 'native/addon/src/cli_switch_host.rs'];
  for (const file of anyUi) {
    const source = fs.readFileSync(path.join(ROOT, file), 'utf8');
    assert.ok(!source.includes('Claude Exp'), `${file} still says "Claude Exp"`);
  }
});

const CLAUDE_MODELS = [
  { value: '', label: 'Default' },
  { value: 'claude-opus-4-8', label: 'Opus 4.8' },
  { value: '__custom__', label: 'Custom' },
];

function state(overrides = {}) {
  return {
    cli: 'claude',
    providers: [{
      id: 'relay',
      appType: 'claude',
      name: 'Relay',
      model: 'glm-5.2[1M]',
      modelOptions: ['glm-5.2[1M]', 'glm-4.7'],
      aliasMap: {
        opus: { model: 'glm-5.2', name: 'GLM 5.2' },
        sonnet: { model: 'glm-4.7', name: 'GLM 4.7' },
      },
    }],
    defaults: { claude: 'relay', codex: null },
    claudeModelOptions: CLAUDE_MODELS,
    translate: key => ({ default: 'Default', custom: 'Custom' }[key] || key),
    modelShortName: model => `short:${model}`,
    aliasTiersFromMap: map => ['opus', 'sonnet', 'haiku', 'fable']
      .filter(tier => map && map[tier] && map[tier].model)
      .map(tier => [tier, map[tier]]),
    formatAliasTierLabel: (tier, entry) => `${tier} · ${entry.name} · ${entry.model}`,
    ...overrides,
  };
}

test('effort policy is deterministic for every supported CLI', () => {
  assert.equal(ai.defaultEffort('claude'), 'medium');
  assert.equal(ai.defaultEffort('codex'), 'xhigh');
  assert.equal(ai.defaultEffort('opencode'), '');
  assert.equal(ai.effortLabel('codex'), 'Reasoning Level');
  assert.equal(ai.effortLabel('opencode'), 'Variant');
  assert.deepEqual(ai.effortOptions('codex').map(item => item.value),
    ['none', 'minimal', 'low', 'medium', 'high', 'xhigh', 'max', 'ultra']);
  assert.equal(ai.effortShortName('codex', 'xhigh'), 'Extra high');
  assert.equal(ai.effortShortName('opencode', 'high'), 'Variant high');
  assert.equal(ai.effortShortName('zcode', 'high'), '');
  assert.equal(ai.defaultEffort('qoder'), '');
  assert.equal(ai.effortLabel('qoder'), 'Reasoning Effort');
  assert.equal(ai.effortShortName('qoder', 'xhigh'), 'Extra high');
  assert.deepEqual(ai.effortOptions('qoder').map(item => item.value),
    ['', 'low', 'medium', 'high', 'xhigh', 'max']);
  assert.deepEqual(ai.effortOptions('claude', 'claude-sonnet-4-6[1m]').map(item => item.value), ['low', 'medium', 'high', 'max']);
  assert.deepEqual(ai.effortOptions('claude', 'claude-haiku-4-5'), []);
  assert.deepEqual(ai.effortOptions('claude').map(item => item.value),
    ['low', 'medium', 'high', 'xhigh', 'max']);
});

test('provider defaults, alias tiers and concrete model choices keep old picker semantics', () => {
  const s = state();
  assert.equal(ai.effectiveProviderId('', s), 'relay');
  assert.deepEqual(ai.providerAliasTiers('', s).map(([tier]) => tier), ['opus', 'sonnet']);
  assert.equal(ai.normalizeModel('', 'glm-5.2', s), 'opus');
  assert.deepEqual(ai.buildModelChoices('', s), ['opus', 'sonnet', '__custom__']);
  assert.equal(ai.defaultModelChoice('', s), 'opus');
  assert.equal(ai.modelChoiceLabel('opus', '', s), 'opus · GLM 5.2 · glm-5.2');
  assert.equal(ai.modelDisplayName('opus', '', s), 'GLM 5.2');
  assert.equal(ai.modelDisplayName('glm-4.7', '', s), 'GLM 4.7');
});

test('the picker highlights the host-computed default model on that line', () => {
  const plain = state({
    providers: [{
      id: 'plain', appType: 'claude', name: 'Plain', model: null,
      modelOptions: ['p-main', 'p-fast'], aliasMap: {},
    }],
    defaults: { claude: 'plain', codex: null },
  });

  // Same line: the model the host will actually spawn wins over list-first.
  const sameLine = { ...plain, effectiveModel: 'p-fast', effectiveProvider: 'plain' };
  assert.equal(ai.defaultModelChoice('plain', sameLine), 'p-fast');

  // A stale terminal model is not in the lane list, so it never becomes the
  // highlighted default; list order decides.
  const stale = { ...plain, effectiveModel: 'deepseek-flash', effectiveProvider: 'plain' };
  assert.equal(ai.defaultModelChoice('plain', stale), 'p-main');

  // The computed value describes the line the session is on; a different line
  // on screen must not inherit it.
  const switched = { ...plain, effectiveModel: 'p-fast', effectiveProvider: 'somewhere-else' };
  assert.equal(ai.defaultModelChoice('plain', switched), 'p-main');

  // Bare official alias and the account-scoped id are one line.
  const official = state({
    providers: [{
      id: 'claude-official-0123456789abcdef', appType: 'claude', name: 'Official',
      builtinOfficial: true, modelOptions: ['claude-opus-5', 'claude-sonnet-5'], aliasMap: {},
    }],
    defaults: {},
    effectiveModel: 'claude-sonnet-5', effectiveProvider: 'claude-official',
  });
  assert.deepEqual(ai.buildModelChoices('claude-official-0123456789abcdef', official),
    ['claude-opus-5', 'claude-sonnet-5', '__custom__'],
    'the official picker has no blank follow-the-CLI row');
  assert.equal(ai.defaultModelChoice('claude-official-0123456789abcdef', official), 'claude-sonnet-5');
});

test('plain provider models and CLI fallback choices never retain a stale provider model', () => {
  const plain = state({
    providers: [{
      id: 'plain', appType: 'claude', name: 'Plain', model: 'p-main',
      modelOptions: ['p-main', 'p-fast'], aliasMap: {},
    }],
    defaults: { claude: 'plain', codex: null },
  });
  assert.deepEqual(ai.buildModelChoices('', plain), ['p-main', 'p-fast', '__custom__']);
  assert.equal(ai.defaultModelChoice('', plain), 'p-main');

  const noProvider = state({ providers: [], defaults: {}, cli: 'claude' });
  assert.deepEqual(ai.buildModelChoices('', noProvider), ['', 'claude-opus-4-8', '__custom__']);
  const codex = state({ providers: [], defaults: {}, cli: 'codex' });
  assert.deepEqual(ai.buildModelChoices('', codex), ['', '__custom__']);

  const qoder = state({ providers: [], defaults: {}, cli: 'qoder' });
  assert.deepEqual(ai.buildModelChoices('', qoder),
    ['', 'auto', 'ultimate', 'performance', 'efficient', 'lite', '__custom__']);
  assert.equal(ai.modelChoiceLabel('', '', qoder), '默认（跟随 Qoder CN 设置）');
  assert.equal(ai.modelChoiceLabel('performance', '', qoder), 'Performance（性能）');

  const codebuddy = state({ providers: [], defaults: {}, cli: 'codebuddy' });
  assert.deepEqual(ai.buildModelChoices('', codebuddy)[0], '');
  assert.ok(ai.buildModelChoices('', codebuddy).includes('default-model'));
  assert.ok(ai.buildModelChoices('', codebuddy).includes('glm-5.2'));
  assert.equal(ai.buildModelChoices('', codebuddy).at(-1), '__custom__');
  assert.equal(ai.modelChoiceLabel('', '', codebuddy), '默认（跟随 WorkBuddy 设置）');
  assert.equal(ai.modelChoiceLabel('fast-model', '', codebuddy), 'fast（快速档）');
  assert.deepEqual(ai.effortOptions('codebuddy').map(item => item.value),
    ['', 'minimal', 'low', 'medium', 'high', 'xhigh', 'max']);

  const dsh = state({ providers: [], defaults: {}, cli: 'dsh' });
  assert.deepEqual(ai.buildModelChoices('', dsh),
    ['', 'deepseek-v4-flash', 'deepseek-v4-pro', '__custom__']);
  assert.equal(ai.modelChoiceLabel('', '', dsh), '默认（跟随 DSH 配置）');
  assert.deepEqual(ai.effortOptions('dsh'), []);

  // gemini / grok ride the same ACP lane as opencode and manage their own
  // vendor login, so their model list is a suggestion shortcut, not a whitelist
  // (any id the account can reach is still accepted through 自定义…).
  const gemini = state({ providers: [], defaults: {}, cli: 'gemini' });
  assert.deepEqual(ai.buildModelChoices('', gemini),
    ['', 'gemini-2.5-pro', 'gemini-2.5-flash', '__custom__']);
  assert.equal(ai.modelChoiceLabel('', '', gemini), '默认（跟随 Gemini 配置）');
  assert.deepEqual(ai.effortOptions('gemini'), []);

  const grok = state({ providers: [], defaults: {}, cli: 'grok' });
  assert.deepEqual(ai.buildModelChoices('', grok),
    ['', 'grok-4.6', 'grok-4.5', '__custom__']);
  assert.equal(ai.modelChoiceLabel('', '', grok), '默认（跟随 Grok 配置）');
  assert.deepEqual(ai.effortOptions('grok'), []);

  const zcode = state({ providers: [], defaults: {}, cli: 'zcode' });
  assert.deepEqual(ai.buildModelChoices('', zcode), ['', '__custom__']);
  assert.equal(ai.modelChoiceLabel('', '', zcode), '默认（跟随 ZCode 设置）');

  const zcodeProvider = state({
    cli: 'zcode',
    defaults: {},
    providers: [{
      id: 'zai', appType: 'claude', name: 'Z.ai', model: 'glm-5.2',
      modelOptions: ['glm-5.2', 'glm-5-turbo'],
      aliasMap: { sonnet: { model: 'glm-5.2', name: 'GLM' } },
    }],
  });
  assert.deepEqual(ai.buildModelChoices('zai', zcodeProvider),
    ['glm-5.2', 'glm-5-turbo', '__custom__']);
  assert.equal(ai.defaultModelChoice('zai', zcodeProvider), 'glm-5.2');
});

test('vendor-managed CLIs stay providerless while ZCode exposes MultiCC providers', () => {
  const page = fs.readFileSync(path.join(ROOT, 'public', 'chat.js'), 'utf8');
  // qoder / codebuddy / dsh / gemini / grok are all vendor-auth CLIs: no MultiCC
  // provider pick (gemini and grok log in with their own vendor credentials).
  // The id list lives in the CLI catalog now — both ends derive it, so a sixth
  // vendor CLI cannot be providerless on one page and not the other. Parity is
  // pinned by tests/test-cli-display-parity.js.
  assert.equal(providerCatalog.cliProviderless('qoder'), true);
  assert.equal(providerCatalog.cliProviderless('gemini'), true);
  assert.equal(providerCatalog.cliProviderless('zcode'), false);
  assert.match(page, /PROVIDERLESS_CLIS\.has\(_sessionCli\)/);
  assert.match(page, /const PROVIDERLESS_CLIS = _providerCatalog\.providerlessClis\(\);/);
  assert.doesNotMatch(page, /const PROVIDERLESS_CLIS = new Set\(\[/);
  assert.doesNotMatch(page, /_sessionCli !== 'qoder' && _sessionCli !== 'zcode'/);
});

test('Auto Provider picker exposes protocol pools, ordered candidates and the persisted contract', () => {
  const shared = fs.readFileSync(path.join(ROOT, 'public', 'auto-provider-editor.js'), 'utf8');
  const page = fs.readFileSync(path.join(ROOT, 'public', 'chat.js'), 'utf8');
  assert.equal(ai.autoOptionValue('anthropic'), '__auto__:anthropic');
  assert.equal(ai.autoProtocolFromValue('__auto__:openai_responses'), 'openai_responses');
  assert.equal(ai.autoProtocolLabel('openai_chat'), 'OpenAI Responses');
  assert.match(shared, /multicc-auto-editor-move-up/);
  // 混用官方与自管线路是默认允许的：编辑器里不再有跨信任确认这一步。
  assert.doesNotMatch(shared, /cross_trust_confirmation_required/);
  assert.doesNotMatch(shared, /multicc-auto-editor-cross-trust-confirm/);
  assert.match(shared, /allowCrossTrust: crossesTrust/);
  assert.match(shared, /@container \(max-width:520px\)/);
  assert.equal(autoEditor.defaultSelection([
    { id: 'official', protocol: 'anthropic', isOfficial: true },
    { id: 'relay-a', protocol: 'anthropic' },
    { id: 'relay-b', protocol: 'anthropic' },
    { id: 'relay-c', protocol: 'anthropic' },
  ], 'anthropic').candidates.length, 2);
  // 运行配置只有一个入口：Air 宿主页。对话帧里的按钮把对话框交给宿主，自己不再
  // 留一份药丸文案或对话框。
  assert.match(page, /window\.parent\?\.__multiccAirRunConfig\?\.\(\)/);
  assert.doesNotMatch(page, /MultiCCRunConfig\./);
  // 待生效那份 profile 里没有 providerName：展开时整份继承旧车道，药丸上就会写着
  // 「OpenCode · Claude 官方」。宿主必须在换道时放掉旧名字（名字表见
  // run-config.js 的 openCodeRouteName + chat-ai-config.js 的 OPENCODE_NATIVE_NAMES）。
  const air = fs.readFileSync(path.join(ROOT, 'public', 'air.js'), 'utf8');
  assert.match(air, /providerName: pending\.providerName \|\| null/);
  const run = require('../public/run-config');
  const selection = { mode: 'auto', candidates: [{ providerId: 'a' }, { providerId: 'b' }] };
  assert.equal(run.pillModel({ current: { providerSelection: selection },
    next: { providerSelection: selection }, currentRoute: 'Configured primary' }).turn, '',
    'Auto must not claim its configured primary before a physical attempt begins');
  assert.match(page, /\? _activeProviderId : effectiveProviderIdForChoices\(_sessionProvider\)/,
    'the quota bar must follow the physical Auto route after failover');
});

test('Auto Provider keeps Official in the same-protocol pool and authorizes only mixed trust', () => {
  const providers = [
    { id: 'official', protocol: 'anthropic', isOfficial: true },
    { id: 'relay-a', protocol: 'anthropic', isOfficial: false, model: 'relay-model' },
    { id: 'relay-b', protocol: 'anthropic', isOfficial: false },
    { id: 'chat', protocol: 'openai_chat', isOfficial: false },
  ];

  assert.deepEqual(
    ai.autoProvidersForProtocol('anthropic', providers).map(provider => provider.id),
    ['official', 'relay-a', 'relay-b'],
  );
  assert.equal(ai.autoSelectionCrossesTrust([
    { providerId: 'official' },
    { providerId: 'relay-a' },
  ], providers), true);
  assert.equal(ai.autoSelectionCrossesTrust([
    { providerId: 'relay-a' },
    { providerId: 'relay-b' },
  ], providers), false);
});

test('Auto Provider preserves an empty Official model as Provider default', () => {
  const official = { id: 'official', protocol: 'anthropic', isOfficial: true };
  const relay = { id: 'relay', protocol: 'anthropic', model: 'relay-model' };

  assert.equal(ai.autoCandidateModel(official, null), null);
  assert.equal(ai.autoCandidateModel(official, { model: null }), null);
  assert.equal(ai.autoCandidateModel(relay, null), 'relay-model');
  assert.equal(ai.autoCandidateModel(relay, { model: null }), null);
});

test('provider and session transport use MultiCCApi with token-free relative URLs', async () => {
  const calls = [];
  const api = {
    async json(url, options) {
      calls.push({ url, options });
      if (url.startsWith('/api/providers')) {
        return {
          defaults: { claude: 'safe', codex: null },
          providers: [{
            id: 'safe', appType: 'claude', name: 'Safe', model: 'm1',
            authToken: 'must-drop', modelOptions: ['m1'],
          }],
        };
      }
      if (options && options.method === 'PATCH') return { model: 'm2' };
      return { id: 's/1', model: 'm1' };
    },
  };

  const loaded = await ai.loadProviderList('claude', { api, providerCatalog });
  assert.deepEqual(loaded.providers.map(item => item.id), ['safe']);
  assert.equal(loaded.providers[0].authToken, undefined);
  // The catalog always carries the sub-agent family defaults (none stored here).
  assert.deepEqual(loaded.defaults, { claude: 'safe', codex: null, subagent: { claude: null, codex: null } });
  assert.equal(calls[0].url, '/api/providers?cli=claude');

  const session = await ai.loadSession('s/1', { api });
  assert.equal(session.model, 'm1');
  const saved = await ai.saveSession('s/1', { model: 'm2' }, { api });
  assert.equal(saved.model, 'm2');
  assert.deepEqual(calls.slice(1), [
    { url: '/api/sessions/s%2F1', options: undefined },
    { url: '/api/sessions/s%2F1', options: { method: 'PATCH', json: { model: 'm2' } } },
  ]);
  assert.equal(JSON.stringify(calls).includes('token='), false);
});

test('ZCode first-open setup check is native-only and once per session', async () => {
  const calls = [];
  const api = {
    async json(url) {
      calls.push(url);
      return { ok: true };
    },
  };
  const loadProviders = async () => {
    calls.push('providers');
    return [];
  };
  assert.equal(await ai.maybePromptZcodeSetup({
    cli: 'zcode', provider: 'managed', sessionId: 'z-managed', api, loadProviders,
  }), null);
  assert.equal(await ai.maybePromptZcodeSetup({
    cli: 'zcode', provider: '', sessionId: 'z-native', api, loadProviders,
  }), null);
  assert.equal(await ai.maybePromptZcodeSetup({
    cli: 'zcode', provider: '', sessionId: 'z-native', api, loadProviders,
  }), null);
  assert.deepEqual(calls, ['providers', '/api/zcode/auth/check']);
});

test('chat page loads the classic config boundary before chat.js and chat delegates the domain', () => {
  const html = fs.readFileSync(path.join(ROOT, 'public', 'chat.html'), 'utf8');
  const chat = fs.readFileSync(path.join(ROOT, 'public', 'chat.js'), 'utf8');
  const boundary = fs.readFileSync(path.join(ROOT, 'public', 'chat-ai-config.js'), 'utf8');
  const auth = html.indexOf('<script src="auth-client.js"></script>');
  const apiClient = html.indexOf('<script src="api-client.js"></script>');
  const catalog = html.indexOf('<script src="provider-catalog.js"></script>');
  const autoProvider = html.indexOf('<script src="auto-provider-editor.js"></script>');
  const config = html.indexOf('<script src="chat-ai-config.js"></script>');
  const page = html.indexOf('<script src="chat.js"></script>');

  assert.ok(auth > 0 && auth < apiClient && apiClient < catalog
    && catalog < autoProvider && autoProvider < config && config < page);
  assert.doesNotMatch(html, /<script[^>]+type=["']module["'][^>]+chat-ai-config/i);
  assert.match(chat, /MultiCCChatAiConfig\.loadProviderList/);
  assert.doesNotMatch(chat, /fetch\([^\n]*\/api\/providers/);
  assert.doesNotMatch(boundary, /(?:token|access_token)=/);
  assert.doesNotMatch(chat, /id="ai-provider"/);
});



test("providerLimitLabel renders the cached limit summary and freshness states", () => {
  const now = 1_000_000;
  const tr = (key, params) => {
    if (key === "limitUpdatedAgo") return `更新于 ${params.ago}`;
    if (key === "limitFetchFailed") return "查询失败";
    if (key === "limitStale") return "过期";
    return key;
  };
  // no cache entry → clean absence, option reads exactly as before
  assert.equal(ai.providerLimitLabel(null, tr, now), "");
  assert.equal(ai.providerLimitLabel({}, tr, now), "");
  assert.equal(ai.providerLimitLabel({ limit: null }, tr, now), "");
  // summary only
  assert.equal(ai.providerLimitLabel({ limit: { summaryText: "5h 80%" } }, tr, now), " · 5h 80%");
  // stale entry without a summary is indistinguishable from no-data (nothing to age)
  assert.equal(ai.providerLimitLabel({ limit: { stale: true } }, tr, now), "");
  // fresh summary + fetchedAt → updated time (20s ago → "20s 前")
  assert.equal(
    ai.providerLimitLabel({ limit: { summaryText: "5h 80%", fetchedAt: now - 20_000, stale: false } }, tr, now),
    " · 5h 80% · 更新于 20s 前",
  );
  // last fetch failed → failure marker keeps the cached summary but drops the age
  assert.equal(
    ai.providerLimitLabel({ limit: { summaryText: "5h 80%", fetchedAt: now - 20_000, lastError: "boom" } }, tr, now),
    " · 5h 80% · 查询失败",
  );
  // stale marker rides on a summary and shows alongside the age
  assert.equal(
    ai.providerLimitLabel({ limit: { summaryText: "5h 80%", fetchedAt: now - 20_000, stale: true } }, tr, now),
    " · 5h 80% · 更新于 20s 前 · 过期",
  );
  // failure without any cached summary still says so
  assert.equal(ai.providerLimitLabel({ limit: { lastError: "boom" } }, tr, now), " · 查询失败");
  // translator params reach the resolved ago string
  const trEn = (key, params) => key === "limitUpdatedAgo" ? `updated ${params.ago}` : key;
  assert.equal(
    ai.providerLimitLabel({ limit: { summaryText: "5h 80%", fetchedAt: now - 20_000 } }, trEn, now),
    " · 5h 80% · updated 20s 前",
  );
});

test("provider catalog preserves the normalized limit projection", () => {
  const p = providerCatalog.normalizeProvider({
    id: "relay", appType: "claude", name: "Relay", baseUrl: "https://relay.example.com/v1",
    limit: {
      kind: "window", status: "ok", summaryText: "5h 80%", fetchedAt: 123_456,
      updatedAt: 123_457, lastError: null, lastErrorAt: null, stale: false,
      summary: { provider: "glm" }, barText: "5h 80% {cd:12345}",
    },
  });
  assert.deepEqual(p.limit, {
    kind: "window", status: "ok", summaryText: "5h 80%", bar: null, fetchedAt: 123_456,
    updatedAt: 123_457, lastError: null, lastErrorAt: null, stale: false,
  });
  // no limit → null, never a frozen shell
  assert.equal(providerCatalog.normalizeProvider({ id: "r2", appType: "codex", name: "R2" }).limit, null);

  const cat = providerCatalog.normalizeCatalog({ providers: [], limitCacheStaleMs: 600_000 });
  assert.equal(cat.limitCacheStaleMs, 600_000);
  assert.equal(providerCatalog.normalizeCatalog({ providers: [] }).limitCacheStaleMs, null);
});

test('provider pickers resolve the same server bar as the cards, including reset and freshness', () => {
  const now = 1_700_000_000_000;
  const { providerLimitBar } = require('../src/native/binding').getQuotaBarView();
  const { resolveProviderLimit } = require('../public/quota-bar-view');
  const bar = providerLimitBar({ kind: 'claude', stale: true, fetchedAt: now - 60_000,
    summary: { windows: [{ window: '7d', usedPercent: 36, resetMs: now + 86_400_000 }] } }, now);
  const provider = providerCatalog.normalizeProvider({ id: 'p1', appType: 'claude',
    limit: { summaryText: '7d 36%', bar, fetchedAt: now - 60_000, stale: true } });
  const resolved = resolveProviderLimit(provider.limit, { now });
  assert.equal(resolved.text, '1wk 64% 1d · 更新于 1 分钟前 · 过期');
  assert.equal(ai.providerLimitLabel(provider, null, now), ` · ${resolved.text}`);
  assert.equal(ai.providerLimitLabel(provider, null, now + 3_600_000),
    ' · 1wk 64% 23h · 更新于 1 小时前 · 过期');
  assert.equal(provider.limit.bar, bar);
});

test("subagent routing policy is one shared rule for chat and Air", () => {
  // Only Claude and Codex can send sub-agents down another line.
  assert.equal(ai.supportsSubagentCli("claude"), true);
  assert.equal(ai.supportsSubagentCli("codex"), true);
  for (const cli of ["opencode", "zcode", "qoder", "codebuddy", "dsh", "gemini", "grok", "kimi", "", null, undefined]) {
    assert.equal(ai.supportsSubagentCli(cli), false, `${cli} cannot route sub-agents`);
    assert.equal(ai.resolveSubagent({ cli, providerId: "relay", model: "glm-5.2" }), null);
  }
  // 只挑线路不挑模型 = 没设：交 null 让服务端清空，子任务随主。
  assert.equal(ai.resolveSubagent({ cli: "claude", providerId: "relay", model: "" }), null);
  assert.equal(ai.resolveSubagent({ cli: "claude", providerId: "relay", model: "   " }), null);
  // 线路留空时落到这一轮实际生效的主 Provider（Auto 档下是池子里第一条）。
  assert.deepEqual(
    ai.resolveSubagent({ cli: "codex", providerId: "", primaryProviderId: "relay-a", model: "glm-4.7" }),
    { providerId: "relay-a", model: "glm-4.7" },
  );
  assert.equal(ai.resolveSubagent({ cli: "codex", providerId: "", primaryProviderId: "", model: "glm-4.7" }), null);
  // 显式线路优先；两侧都裁掉空白，免得存进一个带空格的 provider id。
  assert.deepEqual(
    ai.resolveSubagent({ cli: "claude", providerId: " relay-b ", primaryProviderId: "relay-a", model: " glm-5.2 " }),
    { providerId: "relay-b", model: "glm-5.2" },
  );
  assert.deepEqual(ai.resolveSubagent({ cli: "claude" }), null);
});

test('opencode native providers (Zen / Go) become Provider rows that filter the model list', () => {
  // The module binds `window` at load time, so load a private copy under a fake window.
  const modulePath = require.resolve('../public/chat-ai-config');
  const store = { 'multicc.opencode.models.v2': JSON.stringify({ at: Date.now(), models: [
    { provider: 'opencodego', model: 'kimi-k2', label: 'opencodego/kimi-k2' },
    { provider: 'opencode', model: 'big-pickle', label: 'opencode/big-pickle (OpenCode Zen)' },
    { provider: 'opencodego', model: 'glm-5', label: 'opencodego/glm-5' },
  ] }) };
  delete require.cache[modulePath];
  globalThis.window = { localStorage: { getItem: key => store[key] || null } };
  const ai = require(modulePath);
  try {
    assert.deepEqual(ai.openCodeNativeProviders().map(p => [p.value, p.label]), [
      ['opencode-native:opencodego', 'OpenCode 原生 · OpenCode Go'],
      ['opencode-native:opencode', 'OpenCode 原生 · OpenCode Zen'],
    ]);
    assert.equal(ai.openCodeNativeProviderOf('opencode-native:opencode'), 'opencode');
    assert.equal(ai.openCodeNativeProviderOf('prov-1'), '');
    const state = { cli: 'opencode', providers: [] };
    assert.deepEqual(ai.buildModelChoices('opencode-native:opencode', state), ['opencode/big-pickle', '__custom__']);
    assert.deepEqual(ai.buildModelChoices('opencode-native:opencodego', state),
      ['opencodego/kimi-k2', 'opencodego/glm-5', '__custom__']);
    assert.equal(ai.buildModelChoices('', state).length, 5);
  } finally {
    delete globalThis.window;
    delete require.cache[modulePath];
  }
});

test('opencode native ids are compared on alphanumerics so opencodego still finds opencode-go models', () => {
  // 配置改写会把 OpenCode Go 的线路 id 在 `opencodego`（手写）与 `opencode-go`
  // （内置）之间迁移，模型没变。刷新拿到新 id 后，旧会话选中的线路必须照旧匹配
  // 到模型，否则模型下拉会被过滤成空、看起来像「点刷新就清空了」。
  const modulePath = require.resolve('../public/chat-ai-config');
  const store = { 'multicc.opencode.models.v2': JSON.stringify({ at: Date.now(), models: [
    { provider: 'opencode-go', model: 'deepseek-v4-pro', label: 'opencode-go/deepseek-v4-pro' },
    { provider: 'opencode', model: 'big-pickle', label: 'opencode/big-pickle' },
  ] }) };
  delete require.cache[modulePath];
  globalThis.window = { localStorage: { getItem: key => store[key] || null } };
  const ai = require(modulePath);
  try {
    const state = { cli: 'opencode', providers: [] };
    assert.equal(ai.openCodeNativeIdKey('opencodego'), ai.openCodeNativeIdKey('opencode-go'));
    assert.equal(ai.openCodeNativeProviderLabel('opencode-go'), 'OpenCode Go');
    assert.deepEqual(ai.buildModelChoices('opencode-native:opencodego', state),
      ['opencode-go/deepseek-v4-pro', '__custom__']);
    assert.deepEqual(ai.buildModelChoices('opencode-native:opencode-go', state),
      ['opencode-go/deepseek-v4-pro', '__custom__']);
  } finally {
    delete globalThis.window;
    delete require.cache[modulePath];
  }
});

test('commandcode and grok pickers read the live catalog and keep the vendor grouping', () => {
  const modulePath = require.resolve('../public/chat-ai-config');
  const at = Date.now();
  const store = {
    'multicc.commandcode.models.v1': JSON.stringify({ at, models: [
      { model: 'deepseek/deepseek-v4.1-flash', group: 'Open Source' },
      { model: 'claude-sonnet-5-5', group: 'Anthropic' },
      { model: 'deepseek/deepseek-flash', group: 'DeepSeek Flash (byok)' },
    ] }),
    'multicc.grok.models.v1': JSON.stringify({ at, models: [{ model: 'grok-4.6' }, { model: 'grok-5' }] }),
  };
  delete require.cache[modulePath];
  globalThis.window = { localStorage: { getItem: key => store[key] || null } };
  const ai = require(modulePath);
  try {
    const cc = { cli: 'commandcode', providers: [] };
    assert.deepEqual(ai.buildModelChoices('', cc),
      ['', 'deepseek/deepseek-v4.1-flash', 'claude-sonnet-5-5', 'deepseek/deepseek-flash', '__custom__']);
    assert.equal(ai.modelChoiceGroup('claude-sonnet-5-5', cc), 'Anthropic');
    assert.equal(ai.modelChoiceGroup('deepseek/deepseek-flash', cc), 'DeepSeek Flash (byok)');
    assert.equal(ai.modelChoiceGroup('', cc), '');
    assert.equal(ai.modelChoiceGroup('__custom__', cc), '');
    assert.equal(ai.modelChoiceGroup('claude-sonnet-5-5', { cli: 'grok' }), '', 'only Command Code is grouped');
    assert.deepEqual(ai.buildModelChoices('', { cli: 'grok', providers: [] }), ['', 'grok-4.6', 'grok-5', '__custom__']);
    assert.equal(ai.modelChoiceLabel('claude-sonnet-5-5', '', cc), 'claude-sonnet-5-5');
    // empty model still means the BYOK DeepSeek Flash the adapter defaults to
    assert.equal(ai.modelChoiceLabel('', '', cc), '默认（DeepSeek Flash）');
  } finally {
    delete globalThis.window;
    delete require.cache[modulePath];
  }
});


// 载入一份独立的 public/shared/models.js：同一条 force 契约要在每个动态目录
// loader 上成立 —— 跳过 localStorage、请求 ?refresh=1、返回新列表。
function loadModelsModule({ store = {}, responses = [] } = {}) {
  const calls = [];
  const context = {
    Date, Promise, String, Set, Map, Array, Number, JSON, encodeURIComponent,
    setTimeout, clearTimeout,
    window: {
      localStorage: {
        getItem: key => (key in store ? store[key] : null),
        setItem: (key, value) => { store[key] = String(value); },
      },
      async fetch(url) {
        calls.push(url);
        const body = responses.shift() || { models: [] };
        return { ok: true, async json() { return body; } };
      },
    },
  };
  context.window.window = context.window;
  context.window.Date = Date;
  context.window.setTimeout = setTimeout;
  context.window.clearTimeout = clearTimeout;
  vm.createContext(context);
  vm.runInContext(fs.readFileSync(path.join(ROOT, 'public', 'shared', 'models.js'), 'utf8'), context);
  return { win: context.window, calls, store };
}

test('Claude offline model choices include the current model ids', () => {
  const { win } = loadModelsModule();
  const choices = new Map(win.CLAUDE_MODEL_OPTIONS.map(({ value, label }) => [value, label]));
  assert.equal(choices.get('claude-opus-5-5'), 'Opus 5.5');
  assert.equal(choices.get('claude-sonnet-5-5'), 'Sonnet 5.5');
  assert.equal(choices.get('claude-fable-5-2'), 'Fable 5.2');
  assert.equal(choices.get('claude-fable-5-1'), 'Fable 5.1');
  assert.equal(choices.get('claude-haiku-5-5'), 'Haiku 5.5');
});

test('every dynamic-catalog loader has the same force contract', async () => {
  const at = Date.now();
  const cases = [
    ['loadQoderModels', 'multicc.qoder.models.v1', '/api/qoder/models'],
    ['loadCodebuddyModels', 'multicc.codebuddy.models.v1', '/api/codebuddy/models'],
    ['loadCommandcodeModels', 'multicc.commandcode.models.v1', '/api/commandcode/models'],
    ['loadGrokModels', 'multicc.grok.models.v1', '/api/grok/models'],
    ['loadClaudeModels', 'multicc.claude.models.v1', '/api/claude/models'],
  ];
  for (const [loader, key, url] of cases) {
    const store = { [key]: JSON.stringify({ at, models: [{ model: 'stale-model', label: 'stale-model' }] }) };
    const { win, calls } = loadModelsModule({
      store,
      responses: [{ models: [{ model: 'live-model', label: 'live-model' }], source: 'cli' }],
    });
    // A warm browser cache wins without refresh ...
    assert.deepEqual((await win[loader]()).map(entry => entry.model), ['stale-model'], loader);
    assert.equal(calls.length, 0, `${loader} must not hit the network on a warm cache`);
    // ... and force skips both layers.
    assert.deepEqual((await win[loader]({ force: true })).map(entry => entry.model), ['live-model'], loader);
    assert.deepEqual(calls, [`${url}?refresh=1`], loader);
  }
});

test('codex loader force asks the server to skip its account cache', async () => {
  const { win, calls } = loadModelsModule({
    responses: [{ models: [{ model: 'gpt-new', label: 'GPT New' }], source: 'cli' }],
  });
  const catalog = await win.loadCodexModels({ force: true, providerId: 'codex-official-abc' });
  assert.equal(catalog.models[0].model, 'gpt-new');
  assert.deepEqual(calls, ['/api/codex/models?providerId=codex-official-abc&refresh=1']);
});

test('Claude 强刷的降级清单可覆盖旧缓存显示，下次正常加载能恢复 CLI 清单', async () => {
  const key = 'multicc.claude.models.v1';
  const previous = JSON.stringify({ at: Date.now(), models: [{ model: 'old' }] });
  const fallback = [{ model: 'offline' }], live = [{ model: 'live' }];
  const { win, store, calls } = loadModelsModule({
    store: { [key]: previous },
    responses: [{ source: 'fallback', models: fallback }, { source: 'cli', models: live }],
  });
  await win.loadClaudeModels({ force: true });
  assert.deepEqual(win.readClaudeModelsSync(), fallback);
  assert.equal(store[key], previous);
  await win.loadClaudeModels();
  assert.deepEqual(win.readClaudeModelsSync(), live);
  assert.deepEqual(JSON.parse(store[key]).models, live);
  assert.deepEqual(calls, ['/api/claude/models?refresh=1', '/api/claude/models']);
});

test('Claude 后返回的预热请求不会覆盖手动刷新的目录', async () => {
  const { win } = loadModelsModule();
  let finishWarm;
  const old = new Promise(resolve => { finishWarm = resolve; });
  const live = [{ model: 'latest' }];
  win.fetch = url => url.endsWith('?refresh=1')
    ? Promise.resolve({ ok: true, json: async () => ({ source: 'cli', models: live }) })
    : old;
  const warm = win.loadClaudeModels();
  await win.loadClaudeModels({ force: true });
  finishWarm({ ok: true, json: async () => ({ source: 'fallback', models: [{ model: 'offline' }] }) });
  await warm;
  assert.deepEqual(win.readClaudeModelsSync(), live);
});

test('refreshModelsForCli dispatches the roster and forwards force/providerId', async () => {
  const modulePath = require.resolve('../public/chat-ai-config');
  const seen = {};
  const store = {};
  delete require.cache[modulePath];
  globalThis.window = {
    localStorage: { getItem: key => store[key] || null, setItem: (key, value) => { store[key] = String(value); } },
    async loadQoderModels(options) { seen.qoder = options; return [{ model: 'qoder-live' }]; },
    async loadCodexModels(options) { seen.codex = options; return { models: [{ model: 'codex-live' }] }; },
    readCodexModelCatalogSync() { return null; },
  };
  const ai = require(modulePath);
  try {
    for (const cli of ['opencode', 'qoder', 'codebuddy', 'commandcode', 'grok', 'claude', 'claude-exp', 'codex', 'codex-exp']) {
      assert.ok(ai.REFRESHABLE_MODEL_CLIS.has(cli), `${cli} belongs on the roster`);
    }
    for (const cli of ['dsh', 'gemini', 'zcode', 'kimi', 'pi']) {
      assert.equal(ai.REFRESHABLE_MODEL_CLIS.has(cli), false, `${cli} has a static list`);
    }
    assert.deepEqual(JSON.parse(JSON.stringify(await ai.refreshModelsForCli('qoder', null, { force: true }))),
      [{ model: 'qoder-live' }]);
    assert.equal(seen.qoder.force, true);
    assert.deepEqual(JSON.parse(JSON.stringify(await ai.refreshModelsForCli('codex-exp', null,
      { force: true, providerId: 'account-a' }))), [{ model: 'codex-live' }]);
    assert.equal(seen.codex.force, true);
    assert.equal(seen.codex.providerId, 'account-a');
    assert.deepEqual(await ai.refreshModelsForCli('dsh', null, { force: true }), []);
  } finally {
    delete globalThis.window;
    delete require.cache[modulePath];
  }
});

test('借道 provider 先画静态 modelOptions，再异步换成 /api/providers/:id/models 的实时目录', async () => {
  const modulePath = require.resolve('../public/chat-ai-config');
  const store = {};
  const calls = [];
  globalThis.window = {
    localStorage: {
      getItem: key => store[key] || null,
      setItem: (key, value) => { store[key] = String(value); },
    },
    async fetch(url) {
      calls.push(url);
      if (!url.startsWith('/api/providers/plain/models')) throw new Error(`unexpected fetch ${url}`);
      return {
        ok: true, status: 200,
        async json() {
          return { models: [{ model: 'live-a', label: 'Live A' }, { model: 'live-b', label: 'live-b' }], source: 'live' };
        },
      };
    },
  };
  delete require.cache[modulePath];
  const relayAi = require(modulePath);
  const config = state({
    providers: [{
      id: 'plain', appType: 'claude', name: 'Plain', model: 'static-a',
      modelOptions: ['static-a', 'static-b'], aliasMap: {},
    }],
    defaults: { claude: 'plain', codex: null },
  });
  try {
    // 冷缓存：静态表先顶上。
    assert.deepEqual(relayAi.providerModelOptions('plain', config), ['static-a', 'static-b']);
    let warmed = 0;
    await relayAi.warmProviderModels('plain', () => { warmed += 1; });
    assert.deepEqual(calls, ['/api/providers/plain/models']);
    assert.equal(warmed, 1);
    // 实时目录落地后重建，缓存键里带 providerId。
    assert.deepEqual(relayAi.providerModelOptions('plain', config), ['live-a', 'live-b']);
    assert.deepEqual(relayAi.buildModelChoices('plain', config), ['live-a', 'live-b', '__custom__']);
    assert.equal(relayAi.modelChoiceLabel('live-a', 'plain', config), 'Live A');
    assert.ok(store['multicc.provider.models.v1:plain']);

    // 刷新按钮：绕过浏览器 + 服务端缓存。
    let rebuilt = 0;
    const models = await relayAi.refreshModelsForCli('claude', () => { rebuilt += 1; },
      { force: true, providerId: 'plain' });
    assert.deepEqual(models.map(entry => entry.model), ['live-a', 'live-b']);
    assert.deepEqual(calls, ['/api/providers/plain/models', '/api/providers/plain/models?refresh=1']);
    assert.equal(rebuilt, 1);

    // 官方账号 id 与静态 CLI 不走这条新路径（花名册/行为保持原样）。
    assert.equal(relayAi.isRelayProviderId('claude-official'), false);
    assert.equal(relayAi.isRelayProviderId('codex-official-0123456789abcdef'), false);
    assert.equal(relayAi.REFRESHABLE_MODEL_CLIS.has('dsh'), false);
    assert.deepEqual(await relayAi.refreshModelsForCli('dsh', null,
      { force: true, providerId: 'plain' }), []);
    assert.equal(calls.length, 2);
  } finally {
    delete globalThis.window;
    delete require.cache[modulePath];
  }
});

test('Pi follows native settings and never offers a stale managed provider model', () => {
  const config = state({ cli: 'pi' });
  assert.equal(providerCatalog.cliDisplayName('pi'), 'Pi');
  assert.equal(providerCatalog.cliProviderless('pi'), true);
  assert.deepEqual(ai.buildModelChoices('relay', config), ['', '__custom__']);
  assert.equal(ai.modelChoiceLabel('', '', config), '默认（跟随 Pi 配置）');
  assert.equal(ai.effortLabel('pi'), 'Thinking Level');
  assert.deepEqual(ai.effortOptions('pi').map(item => item.value),
    ['', 'off', 'minimal', 'low', 'medium', 'high', 'xhigh']);
  assert.equal(ai.effortShortName('pi', 'off'), 'Off');
});


test('Antigravity exposes only its live ACP models and its own thinking levels', async () => {
  const modulePath = require.resolve('../public/chat-ai-config');
  const cache = JSON.stringify({ at: Date.now(), models: [{ model: 'gemini-4-argon', label: 'Argon' }] });
  globalThis.window = {
    localStorage: { getItem: key => key === 'multicc.agy.models.v1' ? cache : null },
    async loadAgyModels() { return [{ model: 'gemini-4-argon', label: 'Argon' }]; },
  };
  delete require.cache[modulePath];
  const localAi = require(modulePath);
  try {
    assert.deepEqual(localAi.buildModelChoices('relay', state({ cli: 'agy' })), ['', 'gemini-4-argon', '__custom__']);
    assert.deepEqual(localAi.effortOptions('agy').map(item => item.value), ['', 'low', 'medium', 'high', 'xhigh', 'max']);
    // The tier is part of the model id: no second knob for a model that already
    // names its rung, and none at all for the single-tier Orchestrator family.
    for (const model of [
      'gemini-pro-orchestrator', 'gemini-pro-orchestrator-neon', 'gemini-pro-orchestrator-argon',
      'gemini-4-neon-high', 'gemini-4-neon-medium', 'claude-opus-5-5-low', 'gpt-oss-120b-medium',
    ]) {
      assert.deepEqual(localAi.effortOptions('agy', model), [], model);
    }
    assert.deepEqual(localAi.effortOptions('agy', 'gemini-4-argon').map(item => item.value),
      ['', 'low', 'medium', 'high']);
    assert.deepEqual(localAi.effortOptions('agy', 'gemini-4-neon').map(item => item.value),
      ['', 'low', 'medium', 'high', 'xhigh']);
    assert.deepEqual(localAi.effortOptions('agy', 'gpt-oss-120b').map(item => item.value), ['', 'medium']);
    // A lane with no strength knob exposes no control, whatever the model.
    for (const cli of ['zcode', 'kimi', 'dsh', 'gemini', 'grok', 'commandcode']) {
      assert.deepEqual(localAi.effortOptions(cli), [], cli);
      assert.equal(localAi.effortLabel(cli), 'Effort', cli);
    }
    assert.deepEqual((await localAi.refreshModelsForCli('agy')).map(m => m.model), ['gemini-4-argon']);
    // 目录没回报当前档位时，「默认」行只说跟随配置。
    assert.equal(localAi.modelChoiceLabel('', '', state({ cli: 'agy' })), '默认（跟随 Antigravity 配置）');
  } finally {
    delete globalThis.window;
    delete require.cache[modulePath];
  }
});

test('Antigravity default row names the tier the CLI is actually running', async () => {
  const modulePath = require.resolve('../public/chat-ai-config');
  const cache = JSON.stringify({ at: Date.now(), models: [{ model: 'gemini-4-neon', label: 'Gemini 4 Neon' }] });
  globalThis.window = {
    localStorage: { getItem: key => key === 'multicc.agy.models.v1' ? cache : null },
    readAgyCurrentSync() { return { model: 'gemini-4-neon-high', label: 'Gemini 4 Neon (High)' }; },
  };
  delete require.cache[modulePath];
  const localAi = require(modulePath);
  try {
    assert.equal(
      localAi.modelChoiceLabel('', '', state({ cli: 'agy' })),
      '默认 · Gemini 4 Neon (High)',
    );
    // 其它 CLI 的默认行不受影响。
    assert.equal(localAi.modelChoiceLabel('', '', state({ cli: 'pi' })), '默认（跟随 Pi 配置）');
  } finally {
    delete globalThis.window;
    delete require.cache[modulePath];
  }
});

test('agy 目录刷新后，族名选项和具体模型标签同步变化', () => {
  const before = providerCatalog.cliEffort('agy');
  try {
    providerCatalog.readAgyEfforts({ levels: [], default: '', tierSuffixes: ['-high'],
      modelLevels: { 'gemini-4-carbon': ['', 'low'], 'new-family': ['', 'high'] },
      concreteModels: { 'new-family-high': 'New Family (High)' } });
    const levels = model => ai.effortOptions('agy', model).map(row => row.value);
    assert.deepEqual(levels('gemini-4-carbon'), ['', 'low']);
    assert.deepEqual(levels('new-family'), ['', 'high']);
    assert.deepEqual(levels('new-family-high'), []);
    assert.deepEqual(levels('gemini-4-neon'), []);
    assert.equal(providerCatalog.agyModelLabel('new-family', 'high'), 'New Family (High)');
    assert.equal(providerCatalog.agyModelLabel('gemini-4-carbon', 'high'), 'gemini-4-carbon');
  } finally {
    providerCatalog.readAgyEfforts(before);
  }
});

test('agy 运行配置卡片首次打开即按固定账号读取具体档位，默认账号独立', async () => {
  const model = 'gemini-4-carbon';
  const current = { model: model + '-high', label: 'Carbon (High)' };
  const spec = { levels: [], modelLevels: { [model]: ['', 'high'] }, concreteModels: { [current.model]: current.label } };
  const before = providerCatalog.cliEffort('agy');
  try {
    providerCatalog.readAgyEfforts({ levels: [], concreteModels: { [current.model]: 'Default account model' } });
    const { win, calls } = loadModelsModule({ responses: [{ source: 'relay', models: [{ model }], current, efforts: { agy: spec } }] });
    win.MultiCCProviderCatalog = providerCatalog;
    const account = 'pinned-card';
    await new Promise(resolve => {
      assert.equal(win.runConfigModelLabel('agy', model, 'high', account, '默认', resolve), model);
    });
    assert.deepEqual(calls, ['/api/agy/models?accountId=pinned-card']);
    assert.equal(win.runConfigModelLabel('agy', model, 'high', account, '默认'), current.label);
    assert.equal(win.runConfigModelLabel('agy', '', '', account, '默认'), '默认 · Carbon (High)');
    assert.equal(providerCatalog.agyModelLabel(model, 'high'), 'Default account model');
  } finally { providerCatalog.readAgyEfforts(before); }
});

'use strict';

// 「运行配置」这一层的纯逻辑：CLI×线路 兼容矩阵、池子草稿 → providerSelection 线格式、
// 固定一条的 PATCH、顶栏胶囊的文案。DOM 部分（open() 里那些 render）不在这里测 ——
// 它们由 CDP 实拍覆盖（npm run test:task-first:cdp）。
const test = require('node:test');
const assert = require('node:assert/strict');

const run = require('../public/run-config');

test('内置执行器本机源只用该线路的模型，手选后保留线路和原始模型 ID', async () => {
  const catalog = require('../public/provider-catalog');
  const ai = require('../public/chat-ai-config');
  const controls = require('../public/run-config-controls');
  const editor = require('../public/auto-provider-editor');
  const local = [
    ['builtin-opencode-go', 'OpenCode Go', 'kimi-k2.5'],
    ['builtin-opencode', 'OpenCode Zen', 'gpt-5'],
    ['builtin-commandcode', 'Command Code', 'openai/gpt-5'],
    ['builtin-cc-deepseek', 'DeepSeek', 'deepseek-flash'],
  ].map(([id, name, model]) => ({
    id, name, appType: 'codex', compatibleClis: ['builtin'], builtinSource: true,
    baseUrl: 'https://example.com/v1', model, modelOptions: [model, 'second'],
  }));
  const state = await ai.loadProviderList('builtin', {
    providerCatalog: catalog, api: { json: async url => {
      assert.equal(url, '/api/providers?cli=builtin');
      return { providers: local };
    } },
  });
  assert.equal(state.providers.length, local.length);
  assert.equal(catalog.providersForCli(state, 'codex').length, 0);
  assert.equal(editor.defaultSelection(state.providers, 'openai_responses'), null);
  for (const provider of state.providers) {
    const { id, model } = provider;
    const selected = { ...state, cli: 'builtin' };
    assert.deepEqual(ai.buildModelChoices(id, selected), [model, 'second', '__custom__']);
    assert.equal(ai.defaultModelChoice(id, selected), model);
    const saved = run.buildFixedPatch({ cli: 'builtin', providerId: id, model }).value;
    assert.equal(saved.provider, id);
    assert.equal(saved.model, model);
    assert.equal(controls.isOriginalProviderForCli(provider, 'builtin'), false);
    const choices = run.cliChoicesForLine(run.lineShape(id, provider));
    assert.deepEqual(choices.filter(choice => choice.ok).map(choice => choice.cli), ['builtin']);
    controls.createModelCatalogSync({
      getState: () => ({ currentCli: 'builtin', providerValue: id }),
      providerById: () => provider, providerless: () => false,
      aiApi: { warmProviderModels: () => assert.fail('本机源无需探测通用 Provider 接口') },
    }).warmRelay();
  }
});

test('browser scripts load the extracted subagent summaries before run config', () => {
  const fs = require('node:fs');
  const path = require('node:path');
  const vm = require('node:vm');
  const window = {};
  const context = vm.createContext({ window });
  for (const name of ['provider-catalog.js', 'run-config-controls.js', 'run-config.js']) {
    vm.runInContext(fs.readFileSync(path.join(__dirname, '../public', name), 'utf8'), context, { filename: name });
  }
  assert.equal(window.MultiCCRunConfig.syncSummary({ state: 'loading' }).text, '正在检查要更新的任务…');
  assert.match(window.MultiCCRunConfig.clearSummary({ family: 'codex', counts: { applied: 1 } }), /1 个.*Codex/);
});

// 显示名/短标记在三端只有一份（public/provider-catalog.js）。这里挂一个最小目录，
// 让 pillModel 走真实分支，而不是它自己的 clean(cli) 兜底。
function withCatalog(fn) {
  global.window = {
    MultiCCProviderCatalog: {
      cliDisplayName: cli => ({ codex: 'Codex', 'codex-exp': 'Codex', opencode: 'OpenCode', codebuddy: 'WorkBuddy', zcode: 'ZCode', agy: 'Antigravity' }[cli] || cli),
      cliShortMark: cli => ({ codex: 'X', 'codex-exp': 'X', opencode: 'O', codebuddy: 'W', zcode: 'Z', agy: 'A' }[cli] || cli.slice(0, 1).toUpperCase()),
      nativeRouteLabel: cli => ({ codebuddy: 'WorkBuddy', agy: 'Antigravity' }[cli] || ''),
    },
    // 原生线路名表在 chat-ai-config.js（OPENCODE_NATIVE_NAMES），这里给同一份。
    MultiCCChatAiConfig: {
      openCodeNativeProviderLabel: id => ({ opencode: 'OpenCode Zen', opencodego: 'OpenCode Go' }[id] || id),
    },
  };
  try { return fn(); } finally { delete global.window; }
}

const anthropicLine = { id: 'zhipu', protocol: 'anthropic', hasToken: true, baseUrl: 'https://open.bigmodel.cn/api/anthropic' };
const openaiLine = { id: 'codex-official', protocol: 'openai_responses', hasToken: true, baseUrl: 'https://chatgpt.com/backend-api/codex' };
const noCredLine = { id: 'deepseek', protocol: 'openai_responses', hasToken: false, baseUrl: '' };
const nativeLine = { id: 'opencode-native:opencodego', native: true };

test('内置线路消失时保留禁用的原选项，明确选择默认线路后才解除', () => {
  const id = 'builtin-commandcode';
  const unavailable = run.missingBuiltinLine('builtin', id, [{ id: 'other' }]);
  assert.equal(unavailable.value, id);
  assert.equal(unavailable.disabled, true);
  assert.match(unavailable.label, /重新选择/);
  assert.equal(run.missingBuiltinLine('builtin', '', []), null);
  assert.equal(run.missingBuiltinLine('builtin', id, [{ id }]), null);
  assert.equal(run.missingBuiltinLine('codex', id, []), null);
});

test('内置执行器默认跟随 AI 助手，官方账号仅在显式选择时保存', () => {
  const catalog = require('../public/provider-catalog');
  const lines = [{ id: 'claude-official-0123456789abcdef' }, openaiLine];
  for (const providers of [[], lines, [openaiLine]]) {
    const item = run.fixedDefaultLine('builtin', providers, catalog);
    assert.deepEqual(item, { value: '', label: '默认（跟随 AI 助手配置）' });
    assert.equal(run.buildFixedPatch({ cli: 'builtin', providerId: item.value }).value.provider, null);
  }
  for (const { id } of lines) {
    assert.equal(run.buildFixedPatch({ cli: 'builtin', providerId: id }).value.provider, id);
  }
  assert.equal(run.fixedDefaultLine('claude', lines, catalog).value, lines[0].id);
  assert.equal(run.fixedDefaultLine('codex', lines, catalog).value, openaiLine.id);
});

// ── 常量 ─────────────────────────────────────────────────────────────────────
test('导出面：模式、挑选方式、档位、池子上限', () => {
  assert.equal(run.MODE_FIXED, 'fixed');
  assert.equal(run.MODE_AUTO, 'auto');
  assert.equal(run.PICK_ORDER, 'order');
  assert.equal(run.PICK_DIFFICULTY, 'difficulty');
  assert.deepEqual([...run.TIERS], ['simple', 'medium', 'complex']);
  assert.deepEqual({ ...run.TIER_KEYS }, { simple: 't1', medium: 't2', complex: 't3' });
  assert.equal(run.MIN_ATTEMPTS, 2);
  assert.equal(run.MAX_ATTEMPTS, 4);
  assert.equal(run.NATIVE_PREFIX, 'opencode-native:');
  assert.equal(run.AUTO_MODEL_VALUE, '__auto_model__');
  // 直连上游的那两条才要凭据；claude/codex/opencode 用 multicc 线路。
  assert.deepEqual([...run.CREDENTIAL_CLIS], ['zcode', 'kimi', 'dsh', 'grok']);
  // 协议矩阵：claude 家族 anthropic；codex/kimi openai_responses；opencode/zcode 两边都行。
  assert.equal(run.CLI_PROTOCOLS.claude, 'anthropic');
  assert.equal(run.CLI_PROTOCOLS.kimi, 'openai_responses');
  assert.equal(run.CLI_PROTOCOLS.opencode, 'both');
  assert.equal(run.CLI_PROTOCOLS.zcode, 'both');
});

test('reorder 不原地改，越界与原地都返回等价副本', () => {
  const list = ['a', 'b', 'c'];
  assert.deepEqual(run.reorder(list, 0, 2), ['b', 'c', 'a']);
  assert.deepEqual(run.reorder(list, 2, 0), ['c', 'a', 'b']);
  assert.deepEqual(list, ['a', 'b', 'c'], '源数组不该被动');
  assert.deepEqual(run.reorder(list, 1, 1), ['a', 'b', 'c']);
  assert.deepEqual(run.reorder(list, 9, 0), ['a', 'b', 'c']);
  assert.deepEqual(run.reorder(null, 0, 1), []);
});

test('protocolOf 归一化 openai_chat，未知协议答 null', () => {
  assert.equal(run.protocolOf({ apiFormat: 'anthropic' }), 'anthropic');
  assert.equal(run.protocolOf({ protocol: 'openai_responses' }), 'openai_responses');
  assert.equal(run.protocolOf({ protocol: 'openai_chat' }), 'openai_responses');
  assert.equal(run.protocolOf({ protocol: 'gemini' }), null);
  assert.equal(run.protocolOf(null), null);
});

test('原生线路值的前后缀互转', () => {
  assert.equal(run.nativeLineValue('opencodego'), 'opencode-native:opencodego');
  assert.equal(run.nativeLineId('opencode-native:opencodego'), 'opencodego');
  assert.equal(run.nativeLineId('zhipu'), '');
  assert.equal(run.isNativeLine('opencode-native:x'), true);
  assert.equal(run.isNativeLine('zhipu'), false);
  assert.deepEqual(run.lineShape('opencode-native:opencode', null), { id: 'opencode-native:opencode', native: true, protocol: null, hasToken: false, baseUrl: '' });
  assert.deepEqual(run.lineShape('zhipu', anthropicLine), { id: 'zhipu', native: false, protocol: 'anthropic', hasToken: true, baseUrl: 'https://open.bigmodel.cn/api/anthropic' });
});

// ── 兼容矩阵 ─────────────────────────────────────────────────────────────────
test('cliLineVerdict：协议对得上才 ok', () => {
  assert.deepEqual(run.cliLineVerdict('claude', anthropicLine), { ok: true });
  assert.deepEqual(run.cliLineVerdict('claude-exp', anthropicLine), { ok: true });
  assert.deepEqual(run.cliLineVerdict('codex', openaiLine), { ok: true });
  assert.deepEqual(run.cliLineVerdict('kimi', openaiLine), { ok: true });
  // opencode/zcode 两种协议都吃。
  assert.deepEqual(run.cliLineVerdict('opencode', anthropicLine), { ok: true });
  assert.deepEqual(run.cliLineVerdict('opencode', openaiLine), { ok: true });
  assert.deepEqual(run.cliLineVerdict('zcode', openaiLine), { ok: true });

  assert.equal(run.cliLineVerdict('claude', openaiLine).code, 'protocol_mismatch');
  assert.equal(run.cliLineVerdict('codex', anthropicLine).code, 'protocol_mismatch');
  assert.equal(run.cliLineVerdict('kimi', anthropicLine).code, 'protocol_mismatch');
  assert.equal(run.cliLineVerdict('nope', anthropicLine).code, 'unsupported_cli');
  assert.equal(run.cliLineVerdict('claude', { id: 'x' }).code, 'unknown_protocol');
});

test('虚拟组合只能选择同一 CLI 家族，普通跨协议兼容线路不受影响', () => {
  const pool = { ...anthropicLine, appType: 'claude', virtual: { members: [{ id: 'a' }] } };
  assert.equal(run.rowIssue({ cli: 'opencode' }, run.lineShape(pool.id, pool)).code, 'virtual_cli_mismatch');
  assert.deepEqual(run.cliLineVerdict('claude', pool), { ok: true });
  assert.deepEqual(run.cliLineVerdict('claude-exp', pool), { ok: true });
  for (const cli of ['opencode', 'zcode', 'codex']) assert.equal(run.cliLineVerdict(cli, pool).code, 'virtual_cli_mismatch');
  assert.deepEqual(run.cliLineVerdict('opencode', anthropicLine), { ok: true });
});

test('cliLineVerdict：直连上游的车道必须自带 key 与 baseUrl', () => {
  assert.equal(run.cliLineVerdict('zcode', noCredLine).code, 'needs_credentials');
  assert.equal(run.cliLineVerdict('kimi', noCredLine).code, 'needs_credentials');
  // 只给了一半也不算。
  assert.equal(run.cliLineVerdict('zcode', { protocol: 'openai_responses', hasToken: true, baseUrl: '' }).code, 'needs_credentials');
  assert.equal(run.cliLineVerdict('zcode', { protocol: 'openai_responses', hasToken: false, baseUrl: 'https://x' }).code, 'needs_credentials');
  assert.deepEqual(run.cliLineVerdict('zcode', openaiLine), { ok: true });
});

test('cliLineVerdict：OpenCode 自己的线路只归 OpenCode', () => {
  assert.deepEqual(run.cliLineVerdict('opencode', nativeLine), { ok: true });
  for (const cli of ['claude', 'codex', 'zcode', 'kimi']) {
    assert.equal(run.cliLineVerdict(cli, nativeLine).code, 'native_line_needs_opencode', `${cli} 不该能跑原生线路`);
  }
});

test('cliChoicesForLine：不给能跑的车道，只标出哪条能跑', () => {
  const label = () => '智谱 GLM';
  const choices = run.cliChoicesForLine(anthropicLine, label, ['claude', 'codex', 'opencode']);
  assert.deepEqual(choices.map(item => [item.cli, item.ok]), [['claude', true], ['codex', false], ['opencode', true]]);
  assert.match(choices[1].reason, /协议/);
  // 不传 clis 时退回全部已知车道。
  assert.equal(run.cliChoicesForLine(anthropicLine, label).length, run.AUTO_CLIS.length);
});

test('rowIssue：池子里失效的老组合要留下并把原因说出来', () => {
  assert.equal(run.rowIssue({ cli: 'claude', providerId: 'zhipu' }, anthropicLine, () => 'Claude'), null);
  assert.equal(run.rowIssue({ cli: 'codex', providerId: 'gone' }, null, () => 'Codex').code, 'missing_line');
  const mismatch = run.rowIssue({ cli: 'codex', providerId: 'zhipu' }, anthropicLine, () => 'Codex');
  assert.equal(mismatch.code, 'protocol_mismatch');
  const cred = run.rowIssue({ cli: 'zcode', providerId: 'deepseek' }, noCredLine, () => 'ZCode');
  assert.equal(cred.code, 'needs_credentials');
  assert.match(cred.reason, /ZCode 需要 API key/);
});

test('missingProviderLines：只报目录里确实没了的托管线路，原生线路与没取到目录的车道不算', () => {
  const catalogs = new Map([
    ['claude-exp', {
      providers: [
        { id: 'alive', compatibleClis: ['claude-exp'] },
        // 供应商还在，但不给 claude-exp 用：跟被删了一样套不上。
        { id: '0c33339a4b5c', compatibleClis: ['claude'] },
      ],
    }],
  ]);
  const rows = [
    { providerId: 'alive', cli: 'claude-exp', name: '活着' },
    { providerId: 'ff06af1b9d2e', cli: 'claude-exp' },
    { providerId: '0c33339a4b5c', cli: 'claude-exp' },
    { providerId: 'ff06af1b9d2e', cli: 'claude-exp' },
    { providerId: 'opencode-native:opencode-go', cli: 'opencode' },
    { providerId: 'grok-native:default', cli: 'grok' },
    { providerId: 'not-loaded', cli: 'zcode' },
  ];
  const missing = run.missingProviderLines(rows, catalogs);
  assert.deepEqual(missing.map(item => item.providerId), ['ff06af1b9d2e', '0c33339a4b5c']);
  assert.deepEqual(missing.map(item => item.label),
    ['ff06af1b（claude-exp）', '0c33339a（claude-exp）']);

  // 池子行上存过名字就优先说名字；纯预设候选没有名字，退回 id 前 8 位 + 车道。
  assert.deepEqual(
    run.missingProviderLines([{ providerId: 'gone123456', cli: 'claude', name: '已删的线路' }],
      new Map([['claude', { providers: [] }]])).map(item => item.label),
    ['已删的线路（claude）'],
  );
  // 目录缺失（没加载/加载失败）与坏输入都不报，不能把整池误标成失效。
  assert.deepEqual(run.missingProviderLines([{ providerId: 'x', cli: 'zcode' }], new Map()), []);
  assert.deepEqual(run.missingProviderLines(null, catalogs), []);
});

// ── 固定一条 → PATCH ─────────────────────────────────────────────────────────
test('buildFixedPatch：普通线路写 provider，providerSelection 归 null', () => {
  const result = run.buildFixedPatch({ cli: 'codex', providerId: 'codex-official', model: 'gpt-5.5', effort: 'high' });
  assert.equal(result.ok, true);
  assert.deepEqual(result.value, { provider: 'codex-official', providerSelection: null, model: 'gpt-5.5', effort: 'high' });
});

test('buildFixedPatch：原生 OpenCode 线路写 provider 空 + <id>/<model>', () => {
  const result = run.buildFixedPatch({ cli: 'opencode', providerId: 'opencode-native:opencodego', model: 'z-ai/glm-4.6', effort: 'medium' });
  assert.equal(result.ok, true);
  // provider 归 null（原生配置 = 「没有 multicc 线路」，和 air-task-settings.js 的老写法一致）。
  assert.deepEqual(result.value, { provider: null, providerSelection: null, model: 'opencodego/z-ai/glm-4.6', effort: 'medium' });
  // 已经带了 <id>/ 前缀就不再拼一次。
  assert.equal(run.buildFixedPatch({ cli: 'opencode', providerId: 'opencode-native:opencodego', model: 'opencodego/z-ai/glm-4.6' }).value.model, 'opencodego/z-ai/glm-4.6');
  // 缺模型可以回落到线路默认。
  assert.equal(run.buildFixedPatch({ cli: 'opencode', providerId: 'opencode-native:opencodego', nativeDefaultModel: 'qwen3-coder' }).value.model, 'opencodego/qwen3-coder');
});

test('buildFixedPatch：原生线路配错车道 / 缺模型都拦下来', () => {
  assert.equal(run.buildFixedPatch({ cli: 'codex', providerId: 'opencode-native:opencodego', model: 'x' }).code, 'provider_cli_mismatch');
  assert.equal(run.buildFixedPatch({ cli: 'opencode', providerId: 'opencode-native:opencodego' }).code, 'invalid_provider_candidate');
});

test('buildFixedPatch：没选线路时 provider 归 null，effort 只在有 CLI 时写', () => {
  assert.deepEqual(run.buildFixedPatch({ cli: '', providerId: '' }).value, { provider: null, providerSelection: null, model: null, effort: null });
});

// ── 自动挑选 → providerSelection ─────────────────────────────────────────────
const rows = (extra = []) => ([
  { providerId: 'codex-official', cli: 'codex', model: 'gpt-5.5', enabled: true, ...extra[0] },
  { providerId: 'zhipu', cli: 'claude', model: 'glm-4.6', enabled: true, ...extra[1] },
]);

test('buildAutoSelection：少于两条可用线路直接拦', () => {
  const result = run.buildAutoSelection({ pick: run.PICK_ORDER, rows: [{ providerId: 'a', cli: 'codex' }] });
  assert.equal(result.ok, false);
  assert.equal(result.code, 'insufficient_candidates');
});

test('buildAutoSelection：按顺序 = failover，无 routing，无 autoModel', () => {
  const result = run.buildAutoSelection({ pick: run.PICK_ORDER, rows: rows(), maxAttempts: 3 });
  assert.equal(result.ok, true);
  const value = result.value;
  assert.equal(value.mode, 'auto');
  assert.equal(value.cliSwitch, 'failover');
  assert.equal(value.routing, undefined);
  assert.equal(value.maxAttempts, 2, '两条线路只能试两次');
  assert.equal(value.sticky, true);
  // 每一行都带 cli（服务端按 cli 找目录）。
  assert.deepEqual(value.candidates.map(c => [c.cli, c.providerId, c.model, c.priority, c.enabled]), [
    ['codex', 'codex-official', 'gpt-5.5', 1, true],
    ['claude', 'zhipu', 'glm-4.6', 2, true],
  ]);
  assert.equal(value.candidates[0].autoModel, undefined);
  // 按顺序下即使行上标了 autoModel 也不生效。
  const noAuto = run.buildAutoSelection({ pick: run.PICK_ORDER, rows: rows([{ autoModel: true }, {}]) });
  assert.equal(noAuto.value.candidates[0].autoModel, undefined);
});

test('buildAutoSelection：maxAttempts 永远是可用线路数，输入值不再限制', () => {
  const five = [
    { providerId: 'a', cli: 'codex' }, { providerId: 'b', cli: 'claude' }, { providerId: 'c', cli: 'opencode' },
    { providerId: 'd', cli: 'kimi' }, { providerId: 'e', cli: 'zcode' },
  ];
  assert.equal(run.buildAutoSelection({ pick: run.PICK_ORDER, rows: rows(), maxAttempts: 99 }).value.maxAttempts, 2);
  assert.equal(run.buildAutoSelection({ pick: run.PICK_ORDER, rows: rows(), maxAttempts: 1 }).value.maxAttempts, 2);
  assert.equal(run.buildAutoSelection({ pick: run.PICK_ORDER, rows: rows(), maxAttempts: undefined }).value.maxAttempts, 2);
  assert.equal(run.buildAutoSelection({ pick: run.PICK_ORDER, rows: five.slice(0, 3), maxAttempts: 2 }).value.maxAttempts, 3);
  assert.equal(run.buildAutoSelection({ pick: run.PICK_ORDER, rows: five, maxAttempts: 4 }).value.maxAttempts, 5, '不再封顶 4');
});

test('buildAutoSelection：禁用的行不参与，空 providerId 也跳过', () => {
  const result = run.buildAutoSelection({
    pick: run.PICK_ORDER,
    rows: [
      { providerId: 'codex-official', cli: 'codex', enabled: true },
      { providerId: 'zhipu', cli: 'claude', enabled: false },
      { providerId: '', cli: 'opencode', enabled: true },
      { providerId: 'kimi-x', cli: 'kimi', enabled: true },
    ],
  });
  assert.deepEqual(result.value.candidates.map(c => c.providerId), ['codex-official', 'kimi-x']);
});

test('buildAutoSelection：非智能池超上限本地拦住，智能池不设上限', () => {
  // 非智能池服务端上限 12，超了只回 400，这里先拦住；「全局智能」（排除模式
  // 的智能切换）会把全部原始线路收进池子，2026-12-08 起服务端不再设上限。
  const many = count => Array.from({ length: count }, (_, i) => ({ providerId: `line-${i + 1}`, cli: 'claude', enabled: true }));
  const smartWide = run.buildAutoSelection({ pick: run.PICK_SMART, rows: many(57) });
  assert.equal(smartWide.ok, true);
  assert.equal(smartWide.value.candidates.length, 57);
  // 超过 100 条（服务端 priority 上限）不拒绝：按池内顺序保留前 100 并给提示。
  const smartOver = run.buildAutoSelection({ pick: run.PICK_SMART, rows: many(120) });
  assert.equal(smartOver.ok, true);
  assert.equal(smartOver.value.candidates.length, 100);
  assert.equal(smartOver.value.candidates[0].providerId, 'line-1');
  assert.equal(smartOver.value.candidates[99].providerId, 'line-100');
  assert.equal(smartOver.value.maxAttempts, 100);
  assert.match(smartOver.note, /100/);
  assert.equal(smartWide.note, null);
  const orderOver = run.buildAutoSelection({ pick: run.PICK_ORDER, rows: many(run.MAX_POOL_CANDIDATES + 1) });
  assert.equal(orderOver.ok, false);
  assert.equal(orderOver.code, 'too_many_candidates');
  assert.equal(run.buildAutoSelection({ pick: run.PICK_ORDER, rows: many(run.MAX_POOL_CANDIDATES) }).ok, true);
});

test('buildAutoSelection：按难度 + 交给 Jev = routing/tiering price，不带档位', () => {
  const result = run.buildAutoSelection({
    pick: run.PICK_DIFFICULTY, tiering: run.PRICE_TIERING, rows: rows(),
    routing: { gateway: 'vercel', apiKeyName: 'VERCEL_API_KEY' },
  });
  assert.equal(result.ok, true);
  const value = result.value;
  assert.equal(value.cliSwitch, 'routing');
  assert.equal(value.routing.provider, 'jev');
  assert.equal(value.routing.gateway, 'vercel');
  assert.equal(value.routing.apiKeyName, 'VERCEL_API_KEY');
  assert.equal(value.routing.tiering, 'price');
  assert.equal(value.routing.tiers, undefined);
  assert.equal(value.candidates.every(c => c.tier === undefined), true);
});

test('buildAutoSelection：按难度 + 我自己标 = 每行带 tier，tiers 弱→强', () => {
  const result = run.buildAutoSelection({
    pick: run.PICK_DIFFICULTY, tiering: run.DEFAULT_TIERING,
    rows: [
      { providerId: 'a', cli: 'codex', model: 'm1', tier: 'simple' },
      { providerId: 'b', cli: 'claude', model: 'm2', tier: 'complex' },
      { providerId: 'c', cli: 'opencode', model: 'm3', tier: 'medium' },
    ],
    routing: { gateway: 'openrouter' },
  });
  assert.equal(result.ok, true);
  assert.deepEqual(result.value.candidates.map(c => c.tier), ['t1', 't3', 't2']);
  assert.deepEqual(result.value.routing.tiers, ['t1', 't2', 't3']);
  assert.equal(result.value.routing.tiering, undefined);
});

test('buildAutoSelection：我自己标要求至少两条落在不同档位', () => {
  const same = run.buildAutoSelection({
    pick: run.PICK_DIFFICULTY, tiering: 'manual',
    rows: [{ providerId: 'a', cli: 'codex', tier: 'medium' }, { providerId: 'b', cli: 'claude', tier: 'medium' }],
  });
  assert.equal(same.code, 'provider_routing_requires_tiers');
  const missing = run.buildAutoSelection({
    pick: run.PICK_DIFFICULTY, tiering: 'manual',
    rows: [{ providerId: 'a', cli: 'codex', tier: 'simple' }, { providerId: 'b', cli: 'claude' }],
  });
  assert.equal(missing.code, 'provider_routing_requires_tiers');
});

test('buildAutoSelection：自动（Jev 挑）只在按难度下折成 autoModel', () => {
  const result = run.buildAutoSelection({
    pick: run.PICK_DIFFICULTY, tiering: 'manual',
    rows: [
      { providerId: 'a', cli: 'codex', autoModel: true, tier: 'simple' },
      { providerId: 'b', cli: 'claude', model: 'glm-4.6', tier: 'complex' },
    ],
  });
  assert.equal(result.ok, true);
  assert.equal(result.value.candidates[0].autoModel, true);
  assert.equal(result.value.candidates[0].model, undefined);
  assert.equal(result.value.candidates[1].autoModel, undefined);
  assert.equal(result.value.candidates[1].model, 'glm-4.6');
});

test('buildAutoSelection：官方与自管混池默认放行，跨信任域时带上 allowCrossTrust', () => {
  const providers = [{ id: 'official-1', isOfficial: true }, { id: 'user-1', isOfficial: false }];
  const draft = {
    pick: run.PICK_ORDER, providers,
    rows: [{ providerId: 'official-1', cli: 'codex' }, { providerId: 'user-1', cli: 'claude' }],
  };
  // 不再有「混用需要确认」这一步：混池直接存，客户端替用户带上 allowCrossTrust，
  // 服务端只有在它为 true 时才放行跨信任池。
  const mixed = run.buildAutoSelection(draft);
  assert.equal(mixed.ok, true, mixed.error);
  assert.equal(mixed.value.allowCrossTrust, true);
  // 同一信任域不需要 allowCrossTrust。
  const single = run.buildAutoSelection({ pick: run.PICK_ORDER, providers, rows: [{ providerId: 'official-1', cli: 'codex' }, { providerId: 'official-1', cli: 'opencode' }] });
  assert.equal(single.ok, true);
  assert.equal(single.value.allowCrossTrust, false);
});

// ── 胶囊 ─────────────────────────────────────────────────────────────────────
test('pillModel（固定一条）：CLI · 线路 · 模型，跑线路名不重复念', () => {
  withCatalog(() => {
    const model = run.pillModel({
      current: { cli: 'codex', model: 'gpt-5.5' },
      next: { cli: 'codex', model: 'gpt-5.5', routeName: 'Lab Responses' },
      currentRoute: 'Lab Responses',
      currentModel: 'gpt-5.5',
    });
    assert.equal(model.tone, 'fixed');
    assert.equal(model.mark, 'X');
    assert.equal(model.text, 'Codex · Lab Responses · gpt-5.5');
    assert.equal(run.pillText(model), 'Codex · Lab Responses · gpt-5.5');

    // 自持账号车道：线路名 == 产品名，只说一次。
    const buddy = run.pillModel({
      current: { cli: 'codebuddy', model: '默认模型' },
      next: { cli: 'codebuddy', model: '默认模型' },
      currentRoute: 'WorkBuddy',
    });
    assert.equal(buddy.text, 'WorkBuddy · 默认模型');
    assert.equal(buddy.mark, 'W');

    // Antigravity 多账户：胶囊带上账号名；没账号名但绑定了 id 时兜底短 id；单本机无账号信息时不重复念产品名。
    const agyNamed = run.pillModel({
      current: { cli: 'agy', model: '默认模型 · Gemini Neon (High)', agyAccountName: '主力号', cliAccounts: { agy: 'b06e5a5d56ee047a' } },
      next: { cli: 'agy', model: '默认模型 · Gemini Neon (High)', agyAccountName: '主力号', cliAccounts: { agy: 'b06e5a5d56ee047a' } },
      currentRoute: 'Antigravity',
    });
    assert.equal(agyNamed.text, 'Antigravity · 主力号 · 默认模型 · Gemini Neon (High)');
    assert.equal(agyNamed.mark, 'A');

    const agyPinnedFallback = run.pillModel({
      current: { cli: 'agy', model: '默认模型', cliAccounts: { agy: 'b06e5a5d56ee047a' } },
      next: { cli: 'agy', model: '默认模型', cliAccounts: { agy: 'b06e5a5d56ee047a' } },
      currentRoute: 'Antigravity',
    });
    assert.equal(agyPinnedFallback.text, 'Antigravity · 账号 b06e5a · 默认模型');

    const agyBare = run.pillModel({
      current: { cli: 'agy', model: '默认模型' },
      next: { cli: 'agy', model: '默认模型' },
      currentRoute: 'Antigravity',
    });
    assert.equal(agyBare.text, 'Antigravity · 默认模型');

    // 缓存里有 agy 账号名时，即使没有服务端 agyAccountName 也能直接解析。
    global.window.runConfigAgyAccountLabel = id => (id === 'b06e5a5d56ee047a' ? 'MacPro 反重力' : '默认号');
    const agyFromCache = run.pillModel({
      current: { cli: 'agy', model: '默认模型', cliAccounts: { agy: 'b06e5a5d56ee047a' } },
      next: { cli: 'agy', model: '默认模型', cliAccounts: { agy: 'b06e5a5d56ee047a' } },
      currentRoute: 'Antigravity',
    });
    assert.equal(agyFromCache.text, 'Antigravity · MacPro 反重力 · 默认模型');
    const agyDefaultFromCache = run.pillModel({
      current: { cli: 'agy', model: '默认模型' },
      next: { cli: 'agy', model: '默认模型' },
      currentRoute: 'Antigravity',
    });
    assert.equal(agyDefaultFromCache.text, 'Antigravity · 默认号 · 默认模型');

    // 远程机器场景跳过本机 agy 账号缓存，避免把本机默认号误标成远程机器账号。
    const agyRemoteNoLocalLeak = run.pillModel({
      current: { cli: 'agy', model: '默认模型' },
      next: { cli: 'agy', model: '默认模型' },
      currentRoute: 'Antigravity',
      skipLocalAgyCache: true,
    });
    assert.equal(agyRemoteNoLocalLeak.text, 'Antigravity · 默认模型');

    // 本轮是 agy、下一轮切到自动挑选时，本轮后缀保留 agy 账号名，且不把 currentRoute 的 Auto 文案误认成账号名。
    const agyToAuto = run.pillModel({
      current: { cli: 'agy', agyAccountName: '主力号', cliAccounts: { agy: 'b06e5a5d56ee047a' } },
      next: {
        cli: 'claude',
        providerSelection: { mode: 'auto', candidates: [{ cli: 'claude', providerId: 'a' }, { cli: 'claude', providerId: 'b' }] },
      },
      pending: true,
      currentRoute: 'Auto anthropic',
      currentModel: 'Gemini Neon (High)',
    });
    assert.equal(agyToAuto.turn, 'Antigravity · 主力号 · Gemini Neon (High)');
  });
});

test('openCodeRouteName：OpenCode 自持线路从模型前缀翻回线路名', () => {
  withCatalog(() => {
    assert.equal(run.openCodeRouteName('opencode', null, 'opencodego/deepseek-v4-flash'), 'OpenCode Go');
    assert.equal(run.openCodeRouteName('opencode', '', 'opencode/glm-4.6'), 'OpenCode Zen');
    // 名字表不认识的线路写原 id，绝不借另一家的名字。
    assert.equal(run.openCodeRouteName('opencode', null, 'acme/x'), 'acme');
    // 有 multicc 线路、别的 CLI、模型没有 `<id>/` 前缀的都不算原生线路。
    assert.equal(run.openCodeRouteName('opencode', 'zhipu', 'opencodego/x'), '');
    assert.equal(run.openCodeRouteName('claude', null, 'opencodego/x'), '');
    assert.equal(run.openCodeRouteName('opencode', null, 'deepseek-v4-flash'), '');
    // 页面上没挂 ai-config（名字表）时什么都不猜，回落交给调用方。
    delete global.window.MultiCCChatAiConfig;
    assert.equal(run.openCodeRouteName('opencode', null, 'opencodego/x'), '');
  });
});

test('pillModel：OpenCode 自持线路写线路名，不念上一条车道的线路名', () => {
  withCatalog(() => {
    // 换车道那一刻：live 还是 Claude 官方，pending 已经落在 OpenCode 的自持线路上。
    const model = run.pillModel({
      current: { cli: 'claude-exp', provider: 'claude-official-464959f21ba40447', model: 'claude-opus-5-5' },
      next: { cli: 'opencode', provider: null, providerName: null, model: 'opencodego/deepseek-v4-flash' },
      currentRoute: 'Claude 官方 · rxoeiymaphaug@wearehackerone.com',
      currentModel: 'opencodego/deepseek-v4-flash',
      pending: true,
      pendingLabel: '下轮生效',
    });
    assert.equal(model.text, 'OpenCode · OpenCode Go · opencodego/deepseek-v4-flash · 下轮生效');
    assert.equal(model.mark, 'O');
  });
});

test('pillModel（固定一条）：待生效时补一句，色调不变仍写 fixed', () => {
  withCatalog(() => {
    const model = run.pillModel({
      current: { cli: 'codebuddy', model: '默认模型' },
      next: { cli: 'codebuddy', model: '默认模型' },
      currentRoute: 'WorkBuddy',
      pending: true,
      pendingLabel: '下轮生效',
    });
    assert.equal(model.pending, true);
    assert.equal(model.tone, 'fixed');
    assert.equal(model.text, 'WorkBuddy · 默认模型 · 下轮生效');
  });
});

test('pillModel（自动挑选）：⚡ · 怎么挑 · N 条，本轮另起一段', () => {
  withCatalog(() => {
    const selection = { version: 1, mode: 'auto', cliSwitch: 'failover', candidates: [{ providerId: 'a', cli: 'codex', enabled: true }, { providerId: 'b', cli: 'claude', enabled: true }, { providerId: 'c', cli: 'claude', enabled: false }] };
    const order = run.pillModel({
      current: { cli: 'codex', model: 'gpt-5.5' },
      next: { cli: 'codex', model: 'gpt-5.5', providerSelection: selection },
      currentRoute: 'Lab Responses',
      currentModel: 'gpt-5.5',
    });
    assert.equal(order.tone, 'auto');
    assert.equal(order.mark, '⚡');
    assert.equal(order.text, '⚡ 自动 · 按顺序 · 2 条', '禁用的行不进 N 条');
    assert.equal(order.turn, 'Lab Responses · gpt-5.5');
    assert.equal(run.pillText(order), '⚡ 自动 · 按顺序 · 2 条 ｜本轮 Lab Responses · gpt-5.5');

    const difficulty = run.pillModel({
      current: { cli: 'codex' },
      next: { cli: 'codex', providerSelection: { ...selection, cliSwitch: 'routing' } },
      currentRoute: 'Lab Responses',
    });
    assert.equal(difficulty.text, '⚡ 自动 · 按难度 · 2 条');
  });
});

test('pillModel（自动挑选）：已经是自动池时不重复报本轮', () => {
  withCatalog(() => {
    const selection = { version: 1, mode: 'auto', cliSwitch: 'failover', candidates: [{ providerId: 'a', cli: 'codex', enabled: true }, { providerId: 'b', cli: 'claude', enabled: true }] };
    const model = run.pillModel({
      current: { cli: 'codex', providerSelection: selection },
      next: { cli: 'codex', providerSelection: selection },
      currentRoute: 'Lab Responses',
      currentModel: 'gpt-5.5',
    });
    assert.equal(model.turn, '');
    assert.equal(run.pillText(model), '⚡ 自动 · 按顺序 · 2 条');
  });
});

test('pillModel：待生效的自动池也带那句后缀', () => {
  withCatalog(() => {
    const selection = { version: 1, mode: 'auto', cliSwitch: 'routing', candidates: [{ providerId: 'a', cli: 'codex', enabled: true }, { providerId: 'b', cli: 'claude', enabled: true }] };
    const model = run.pillModel({
      current: { cli: 'codex' }, next: { cli: 'codex', providerSelection: selection },
      currentRoute: 'x', pending: true, pendingLabel: '下一轮生效',
    });
    assert.equal(model.text, '⚡ 自动 · 按难度 · 2 条 · 下一轮生效');
  });
});

test('pillModel（自动挑选）：线路池与本机某个预设一致时，胶囊带上预设名', () => {
  const candidates = [
    { providerId: 'zhipu', cli: 'claude', model: 'glm-5', priority: 1, enabled: true },
    { providerId: 'deepseek', cli: 'claude', model: null, priority: 2, enabled: true },
  ];
  const selection = { mode: 'auto', protocol: 'anthropic', candidates };
  const store = {
    [run.PRESET_KEY]: JSON.stringify([
      { id: 'r', name: '最近', recent: true, candidates },
      { id: 'p1', name: '省钱组合', candidates: candidates.slice().reverse().map((c, i) => ({ ...c, priority: i + 1 })) },
      { id: 'p2', name: '日常', candidates: candidates.map(({ enabled, ...rest }) => rest) },
    ]),
  };
  global.window = { localStorage: { getItem: key => store[key] || null } };
  try {
    const hit = run.pillModel({ current: { providerSelection: selection }, next: { providerSelection: selection } });
    assert.match(run.pillText(hit), /^⚡ 自动 · 日常 · 按顺序 · 2 条/);
    const changed = { ...selection, candidates: candidates.slice(0, 1) };
    const miss = run.pillModel({ current: { providerSelection: changed }, next: { providerSelection: changed } });
    assert.equal(run.pillText(miss), '⚡ 自动 · 按顺序 · 1 条');
  } finally { delete global.window; }
});

test('pillModel（自动挑选）：旧预设没有 cli 也能匹配，presetId 指向的预设被改过仍显示名字', () => {
  const pool = [
    { providerId: 'zhipu', cli: 'claude', model: 'glm-5', priority: 1, enabled: true },
    { providerId: 'deepseek', cli: 'claude', model: null, priority: 2, enabled: true },
  ];
  const selection = { mode: 'auto', protocol: 'anthropic', candidates: pool };
  // 老版 Auto Provider 编辑器存预设时不写 cli（rememberPreset 只留 providerId/model/priority）。
  const legacy = { id: 'old', name: '旧预设', candidates: [
    { providerId: 'zhipu', model: 'glm-5', priority: 1 },
    { providerId: 'deepseek', model: null, priority: 2 },
  ] };
  // 保存之后用户又给预设加了一条：id 还在，但池子已经和预设不等了。
  const grown = { id: 'p1', name: '省钱组合', candidates: [
    ...legacy.candidates, { providerId: 'backup', model: 'm', priority: 3 },
  ] };
  const store = { [run.PRESET_KEY]: JSON.stringify([legacy, grown]) };
  global.window = { localStorage: { getItem: key => store[key] || null } };
  try {
    assert.equal(
      run.pillText(run.pillModel({ next: { providerSelection: selection } })),
      '⚡ 自动 · 旧预设 · 按顺序 · 2 条',
    );
    assert.equal(
      run.pillText(run.pillModel({ next: { providerSelection: { ...selection, presetId: 'p1' } } })),
      '⚡ 自动 · 省钱组合 · 按顺序 · 2 条',
    );
    // 预设改名后，引用它的池子拿的是当前名字，不会留着保存时的旧文案。
    store[run.PRESET_KEY] = JSON.stringify([{ ...grown, name: '省钱组合 v2' }]);
    assert.equal(
      run.pillText(run.pillModel({ next: { providerSelection: { ...selection, presetId: 'p1' } } })),
      '⚡ 自动 · 省钱组合 v2 · 按顺序 · 2 条',
    );
    // 预设被删掉（或记录来自另一台设备）：退回池子比对。池子是这份预设的子集
    // （用户当年从它删过一条），唯一命中就仍算它。
    store[run.PRESET_KEY] = JSON.stringify([grown]);
    assert.equal(
      run.pillText(run.pillModel({ next: { providerSelection: { ...selection, presetId: 'gone' } } })),
      '⚡ 自动 · 省钱组合 · 按顺序 · 2 条',
    );
    // 完全不相干的预设：保持没有名字。
    store[run.PRESET_KEY] = JSON.stringify([{ id: 'other', name: '别的', candidates: [
      { providerId: 'x', model: 'm', priority: 1 }, { providerId: 'y', model: 'm', priority: 2 },
    ] }]);
    assert.equal(
      run.pillText(run.pillModel({ next: { providerSelection: { ...selection, presetId: 'gone' } } })),
      '⚡ 自动 · 按顺序 · 2 条',
    );
  } finally { delete global.window; }
});

test('pillModel（自动挑选）：老记录在预设基础上删过线路，唯一包含它的预设仍能认出来', () => {
  const rows = [
    { providerId: 'a', cli: 'claude', model: 'm1', priority: 1, enabled: true },
    { providerId: 'b', cli: 'claude', model: 'm2', priority: 2, enabled: true },
    { providerId: 'c', cli: 'claude', model: 'm3', priority: 3, enabled: true },
  ];
  const preset = { id: 'p1', name: 'CN-Models', candidates: rows };
  const store = { [run.PRESET_KEY]: JSON.stringify([preset]) };
  global.window = { localStorage: { getItem: key => store[key] || null } };
  try {
    const pool = { mode: 'auto', candidates: rows.filter(row => row.providerId !== 'b') };
    assert.equal(
      run.pillText(run.pillModel({ next: { providerSelection: pool } })),
      '⚡ 自动 · CN-Models · 按顺序 · 2 条',
    );
    // 两份预设都包含这个池子：有歧义，不猜名字。
    const rival = { id: 'p2', name: '另一份', candidates: [rows[0], rows[1], { providerId: 'x', cli: 'claude', model: 'mx', priority: 3 }] };
    const ambiguous = { mode: 'auto', candidates: rows.slice(0, 2) };
    store[run.PRESET_KEY] = JSON.stringify([preset, rival]);
    assert.equal(
      run.pillText(run.pillModel({ next: { providerSelection: ambiguous } })),
      '⚡ 自动 · 按顺序 · 2 条',
    );
  } finally { delete global.window; }
});

test('presetProvenance：套用过的优先，否则按池子指纹，都找不到就不写', () => {
  const pool = [
    { providerId: 'zhipu', cli: 'claude', model: 'glm-5', priority: 1, enabled: true },
    { providerId: 'deepseek', cli: 'claude', model: null, priority: 2, enabled: true },
  ];
  const selection = { mode: 'auto', candidates: pool };
  const same = { id: 'p1', name: '同款', candidates: pool };
  const other = { id: 'p2', name: '别的', candidates: pool.slice(0, 1) };
  assert.equal(run.presetProvenance(selection, [same, other], 'p2'), 'p2', '明确套用过的预设优先');
  assert.equal(run.presetProvenance(selection, [other, same], ''), 'p1');
  assert.equal(run.presetProvenance(selection, [other], ''), '', '没有同款就不写');
  assert.equal(run.presetProvenance(selection, [{ ...same, recent: true }], ''), '', '最近记录不是预设');
  // 同一批线路换了车道：不是同一份预设。
  const rerouted = { id: 'p3', name: '换车道', candidates: pool.map(item => ({ ...item, cli: 'codex' })) };
  assert.equal(run.presetProvenance(selection, [rerouted], ''), '');
});

// ── 子 agent：家族 / 默认值 / 同步摘要 / 首次引导 ───────────────────────────
test('subagentFamily：claude 与 claude-exp 同族，codex 与 codex-exp 同族', () => {
  assert.equal(run.subagentFamily('claude'), 'claude');
  assert.equal(run.subagentFamily('claude-exp'), 'claude');
  assert.equal(run.subagentFamily('codex'), 'codex');
  assert.equal(run.subagentFamily('codex-exp'), 'codex');
  for (const cli of ['opencode', 'zcode', 'kimi', '', null, undefined, 'nope']) {
    assert.equal(run.subagentFamily(cli), '', `${cli} 不该有子 agent 家族`);
  }
  assert.equal(run.subagentFamilyLabel('claude'), 'Claude Code');
  assert.equal(run.subagentFamilyLabel('codex'), 'Codex');
  assert.equal(run.subagentFamilyLabel(''), '');
});

test('subagentDefaultFor：整份目录或 defaults 对象都能查，畸形条目当没有', () => {
  const defaults = {
    claude: 'main-claude',
    subagent: {
      claude: { providerId: 'relay', model: 'claude-sonnet-4-6' },
      codex: { providerId: '', model: 'gpt-5' },
    },
  };
  assert.deepEqual(run.subagentDefaultFor({ defaults }, 'claude-exp'), { providerId: 'relay', model: 'claude-sonnet-4-6' });
  assert.deepEqual(run.subagentDefaultFor(defaults, 'claude'), { providerId: 'relay', model: 'claude-sonnet-4-6' });
  assert.equal(run.subagentDefaultFor(defaults, 'codex-exp'), null, '只有模型没有线路 = 没设置');
  assert.equal(run.subagentDefaultFor(defaults, 'opencode'), null);
  assert.equal(run.subagentDefaultFor(null, 'claude'), null);
  assert.equal(run.subagentDefaultFor({ defaults: {} }, 'claude'), null);
  // 主线路默认（裸 id）不能被误当成子 agent 默认。
  assert.equal(run.subagentDefaultFor({ defaults: { claude: 'relay' } }, 'claude'), null);
  assert.equal(run.normalizeSubagentRoute({ providerId: '  relay ', model: ' sonnet ' }).providerId, 'relay');
  assert.equal(run.normalizeSubagentRoute({ providerId: 'p'.repeat(400), model: 'm'.repeat(400) }).model.length, 100);
  assert.equal(run.normalizeSubagentRoute({ providerId: 'p' }), null);
  assert.equal(run.sameSubagentRoute(null, null), true);
  assert.equal(run.sameSubagentRoute({ providerId: 'a', model: 'm' }, { providerId: 'a', model: 'm' }), true);
  assert.equal(run.sameSubagentRoute({ providerId: 'a', model: 'm' }, { providerId: 'a', model: 'x' }), false);
});

test('syncSummary：预览 → 状态行文案（含跳过与 503）', () => {
  assert.equal(run.syncSummary(null).text, '');
  assert.equal(run.syncSummary({ state: 'loading' }).text, '正在检查要更新的任务…');
  assert.deepEqual(run.syncSummary({ state: 'ready', family: 'claude', counts: { applied: 3, deferred: 1, unchanged: 9, skipped: 0 } }),
    { tone: 'ready', text: '将更新 4 个任务' });
  assert.equal(run.syncSummary({ state: 'ready', family: 'claude', counts: { applied: 0, deferred: 1 } }).text, '将更新 1 个任务');
  assert.equal(run.syncSummary({ state: 'ready', family: 'codex', counts: { applied: 2, skipped: 3 } }).text, '将更新 2 个任务，3 个跳过');
  assert.equal(run.syncSummary({ state: 'ready', family: 'codex', counts: { applied: 0, deferred: 0, unchanged: 5, skipped: 0 } }).text,
    '没有需要更新的 Codex 任务');
  assert.equal(run.syncSummary({ state: 'ready', family: 'codex', counts: {} }).text, '没有需要更新的 Codex 任务');
  // 单独设置过子 agent 的任务同步不碰，预览里要说出来。
  assert.equal(run.syncSummary({ state: 'ready', family: 'claude', counts: { applied: 2, kept: 3, skipped: 1 } }).text,
    '将更新 2 个任务，3 个单独设置过的保持不变，1 个跳过');
  assert.equal(run.syncSummary({ state: 'ready', family: 'claude', counts: { applied: 0, kept: 4 } }).text,
    '没有需要更新的 Claude Code 任务，4 个单独设置过的保持不变');
  assert.equal(run.syncSummary({ state: 'error', error: '500 boom' }).tone, 'error');
  assert.match(run.syncSummary({ state: 'error', error: '500 boom' }).text, /500 boom/);
  // 503 要说清原因（原生模块是旧的），并说明只需重启一次，不是每次改设置都要重启。
  assert.match(run.syncSummary({ state: 'unavailable' }).text, /原生模块是旧版本.*重启一次.*不需要再重启/);
  assert.equal(run.syncSummary({ state: 'unavailable' }).tone, 'error');
});

test('clearSummary：清除全局默认前说清恢复几个、几个不受影响', () => {
  assert.equal(run.clearSummary({ family: 'claude', counts: { applied: 2, deferred: 1, unchanged: 4, kept: 5 } }),
    '清除后 3 个跟随全局的 Claude Code 任务恢复随主，新建任务也不再默认使用；单独设置过的 5 个不受影响。');
  assert.equal(run.clearSummary({ family: 'codex', counts: {} }),
    '清除后 0 个跟随全局的 Codex 任务恢复随主，新建任务也不再默认使用；单独设置过的 0 个不受影响。');
  assert.match(run.clearSummary(null), /^清除后 0 个/);
});

test('guideSeen / markGuideSeen：注入的存储，读不到或抛错都不炸', () => {
  const store = new Map();
  const storage = { getItem: key => (store.has(key) ? store.get(key) : null), setItem: (key, value) => store.set(key, value) };
  assert.equal(run.guideSeen(storage), false);
  assert.equal(run.markGuideSeen(storage), true);
  assert.equal(store.get(run.SUBAGENT_GUIDE_KEY), '1');
  assert.equal(run.guideSeen(storage), true);
  // 存储不可用（私密窗口 / 配额满）：永远当没看过，写失败返回 false，绝不抛。
  assert.equal(run.guideSeen(null), false);
  assert.equal(run.guideSeen({ getItem() { throw new Error('blocked'); } }), false);
  assert.equal(run.markGuideSeen(null), false);
  assert.equal(run.markGuideSeen({ setItem() { throw new Error('quota'); } }), false);
});

test('Command Code 的厂商原生线路只归 commandcode 车道', () => {
  const native = run.lineShape('commandcode-native:commandcode');
  assert.equal(native.native, true);
  assert.equal(native.protocol, null);
  assert.deepEqual(run.cliLineVerdict('commandcode', native), { ok: true });
  assert.equal(run.cliLineVerdict('claude', native).code, 'native_line_needs_cli');
  // 托管线路它跑不了：这是它自己的目录，不是协议问题。
  assert.equal(run.cliLineVerdict('commandcode', { id: 'backup', protocol: 'anthropic' }).code,
    'vendor_native_only');
  assert.equal(run.isNativeLine('commandcode-native:commandcode'), true);
  assert.equal(run.nativeLineId('commandcode-native:commandcode'), 'commandcode');
});

test('WorkBuddy / Qoder 的厂商原生线路只归自己的车道', () => {
  for (const cli of ['qoder', 'codebuddy', 'agy', 'pi', 'commandcode', 'dsh', 'grok']) {
    const native = run.lineShape(`${cli}-native:${cli}`);
    assert.equal(native.native, true, cli);
    assert.deepEqual(run.cliLineVerdict(cli, native), { ok: true }, cli);
    assert.equal(run.cliLineVerdict('claude', native).code, 'native_line_needs_cli', cli);
  }
  // dsh/grok 有托管池，普通线路仍按协议判定。
  assert.equal(run.cliLineVerdict('dsh', { id: 'backup', protocol: 'anthropic', hasToken: true, baseUrl: 'https://x' }).ok, true);
  assert.equal(run.cliLineVerdict('qoder', { id: 'backup', protocol: 'anthropic' }).code,
    'vendor_native_only');
});

const { createCatalogLoader } = require('../public/run-config-controls');
const deferredCatalog = () => { let resolve, reject; const promise = new Promise((yes, no) => { resolve = yes; reject = no; }); return { promise, resolve, reject }; };
function catalogHarness() {
  const requests = [], published = [];
  const loader = createCatalogLoader({
    request(cli) { const pending = deferredCatalog(); requests.push({ cli, ...pending }); return pending.promise; },
    normalize: value => value, onLoaded: value => published.push(value),
  });
  return { loader, requests, published };
}

test('目录加载合并并发请求，空结果缓存，失败仅在显式重试后重读', async () => {
  const { loader, requests, published } = catalogHarness();
  const first = loader.load('claude-exp');
  assert.equal(loader.load('claude-exp'), first);
  await Promise.resolve(); assert.equal(requests.length, 1);
  requests[0].resolve({ providers: [] });
  await first; await loader.load('claude-exp');
  assert.equal(requests.length, 1); assert.equal(published.length, 1);
  const failed = loader.load('codex-exp');
  const rejection = assert.rejects(failed, /offline/);
  await Promise.resolve(); requests[1].reject(new Error('offline')); await rejection;
  await assert.rejects(loader.load('codex-exp'), /offline/);
  assert.equal(requests.length, 2);
  loader.errors.delete('codex-exp');
  const retry = loader.load('codex-exp'); await Promise.resolve();
  requests[2].resolve({ providers: ['new'] }); await retry;
  assert.equal(published.length, 2);
});

for (const failOld of [false, true]) test(`目录失效后旧${failOld ? '失败' : '成功'}响应不能覆盖新请求或提前解除请求合并`, async () => {
  const { loader, requests, published } = catalogHarness();
  const old = loader.load('claude-exp'); await Promise.resolve();
  loader.invalidate();
  const fresh = loader.load('claude-exp'); await Promise.resolve();
  if (failOld) requests[0].reject(new Error('old failure'));
  else requests[0].resolve({ providers: ['stale'] });
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(loader.load('claude-exp'), fresh);
  assert.equal(loader.catalogs.size, 0); assert.equal(loader.errors.size, 0);
  requests[1].resolve({ providers: ['fresh'] });
  assert.deepEqual(await old, await fresh);
  assert.deepEqual(published, [{ providers: ['fresh'] }]);
  assert.equal(requests.length, 2);
});

test('关闭目录加载器后迟到响应不发布也不启动新请求', async () => {
  const { loader, requests, published } = catalogHarness();
  const pending = loader.load('claude-exp'); await Promise.resolve();
  const rejected = assert.rejects(pending, /catalog_closed/);
  loader.close(); requests[0].resolve({ providers: ['late'] }); await rejected;
  await assert.rejects(loader.load('claude-exp'), /catalog_closed/);
  assert.deepEqual(published, []); assert.equal(requests.length, 1);
});

test('新目录先发布后，旧成功响应仍只能返回新快照', async () => {
  const { loader, requests, published } = catalogHarness();
  const old = loader.load('claude-exp'); await Promise.resolve();
  loader.invalidate();
  const fresh = loader.load('claude-exp'); await Promise.resolve();
  requests[1].resolve({ providers: ['fresh'] }); await fresh;
  requests[0].resolve({ providers: ['stale'] });
  assert.deepEqual(await old, { providers: ['fresh'] });
  assert.deepEqual(published, [{ providers: ['fresh'] }]);
});

test('关闭与失效发生在派发之前时，不再启动旧请求', async () => {
  const first = catalogHarness();
  const closed = first.loader.load('claude-exp'); first.loader.close();
  await assert.rejects(closed, /catalog_closed/); assert.equal(first.requests.length, 0);
  const { loader, requests, published } = catalogHarness();
  const old = loader.load('claude-exp'); loader.invalidate();
  const fresh = loader.load('claude-exp');
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(requests.length, 1);
  requests[0].resolve({ providers: ['fresh'] });
  assert.deepEqual(await old, await fresh);
  assert.equal(published.length, 1);
});

test('胶囊在未打开配置面板时读取共享预设，并保留本机离线预设', async () => {
  const remoteRows = [{ providerId: 'remote-a' }, { providerId: 'remote-b' }];
  const localRows = [{ providerId: 'local-a' }, { providerId: 'local-b' }];
  const local = [{ id: 'local', name: '离线预设', candidates: localRows }];
  global.window = { localStorage: { getItem: () => JSON.stringify(local) } };
  const label = candidates => run.pillText(run.pillModel({ next: { providerSelection: { mode: 'auto', candidates } } }));
  try {
    assert.equal(label(remoteRows), '⚡ 自动 · 按顺序 · 2 条');
    assert.equal(await run.refreshPresetCatalog(async path => {
      assert.equal(path, '/api/run-config/presets');
      return { presets: [{ id: 'remote', name: '共享预设', candidates: remoteRows }] };
    }), true);
    assert.equal(label(remoteRows), '⚡ 自动 · 共享预设 · 按顺序 · 2 条');
    assert.equal(label(localRows), '⚡ 自动 · 离线预设 · 按顺序 · 2 条');
  } finally { delete global.window; }
});

test('buildAutoSelection：智能切换带上去空白的自定义选线规则，空串与本地评估不写入', () => {
  const rows = [
    { providerId: 'a', cli: 'claude', autoModel: true, effort: 'auto' },
    { providerId: 'b', cli: 'codex', model: 'gpt-5.4', effort: 'auto' },
  ];
  const base = { pick: run.PICK_SMART, tiering: run.INTELLIGENCE_TIERING, rows };
  const withRules = run.buildAutoSelection({ ...base, customRules: '  优先用完中转站额度  ' });
  assert.equal(withRules.value.routing.customRules, '优先用完中转站额度');
  assert.equal('customRules' in run.buildAutoSelection({ ...base, customRules: '   ' }).value.routing, false);
  assert.equal('customRules' in run.buildAutoSelection({ ...base, customRules: 'x', evaluator: 'local' }).value.routing, false);
  assert.equal(run.buildAutoSelection({ ...base, customRules: 'a'.repeat(1500) }).value.routing.customRules.length, 1000);
});

test('buildAutoSelection：智能切换走 intelligence 智能水平表，无需 Jev Key 且支持自动强度', () => {
  const result = run.buildAutoSelection({
    pick: run.PICK_SMART,
    tiering: run.INTELLIGENCE_TIERING,
    smartPreference: 'quota_saver',
    allowAutoEffort: true,
    rows: [
      { providerId: 'a', cli: 'claude', autoModel: true, effort: 'auto' },
      { providerId: 'b', cli: 'codex', model: 'gpt-5.4', effort: 'auto' },
    ],
  });
  assert.equal(result.ok, true);
  assert.equal(result.value.cliSwitch, 'routing');
  assert.equal(result.value.routing.provider, 'smart');
  assert.equal(result.value.routing.tiering, 'intelligence');
  assert.equal(result.value.routing.evaluator, 'aux');
  assert.equal(result.value.routing.preference, 'quota_saver');
  assert.equal(result.value.routing.allowAutoEffort, true);
  assert.equal(result.value.routing.reevalIntervalMs, run.DEFAULT_REEVAL_INTERVAL_MS);
  assert.equal(result.value.routing.gateway, undefined);

  const localOnly = run.buildAutoSelection({
    pick: run.PICK_SMART,
    tiering: run.INTELLIGENCE_TIERING,
    evaluator: 'local',
    rows: [
      { providerId: 'a', cli: 'claude', autoModel: true, effort: 'auto' },
      { providerId: 'b', cli: 'codex', model: 'gpt-5.4', effort: 'auto' },
    ],
  });
  assert.equal(localOnly.ok, true);
  assert.equal(localOnly.value.routing.evaluator, 'local');
  assert.equal(result.value.candidates[0].autoModel, true);
  assert.equal(result.value.candidates[0].effort, 'auto');
  assert.equal(result.value.candidates[0].tier, undefined);

  const pill = run.pillModel({ next: { providerSelection: result.value } });
  assert.equal(pill.text, '⚡ 自动 · 智能切换 · 2 条');
});

test('智能切换保存 JEV 网关和密钥条目名，改用其他方式时移除 JEV 连接字段', () => {
  const draft = {
    pick: run.PICK_SMART,
    rows: rows(),
    routing: {
      gateway: 'custom',
      endpoint: 'https://example.com/evaluate',
      model: 'jev-latest',
      apiKeyName: 'JEV_CUSTOM_TEAM',
    },
  };
  const jev = run.buildAutoSelection({ ...draft, evaluator: 'jev' });
  assert.equal(jev.ok, true);
  assert.equal(jev.value.routing.evaluator, 'jev');
  for (const [key, value] of Object.entries(draft.routing)) {
    assert.equal(jev.value.routing[key], value);
  }
  for (const evaluator of ['aux', 'local']) {
    const result = run.buildAutoSelection({ ...draft, evaluator });
    assert.equal(result.value.routing.evaluator, evaluator);
    for (const key of Object.keys(draft.routing)) assert.equal(result.value.routing[key], undefined);
  }
  assert.equal(run.buildAutoSelection({
    ...draft, evaluator: 'jev', routing: { gateway: 'custom' },
  }).code, 'invalid_provider_routing');
});

test('智能切换不手动锁定模型与 effort，支持排除模式；顺序模式保留手动模型与 effort', () => {
  const smart = run.buildAutoSelection({
    pick: run.PICK_SMART,
    poolMode: run.POOL_MODE_EXCLUDE,
    excludedProviders: ['claude:ignored-1', 'codex-exp:ignored-2'],
    rows: [
      { providerId: 'a', cli: 'claude', model: 'claude-opus-4-6', effort: 'high' },
      { providerId: 'b', cli: 'codex-exp', model: 'gpt-5.4', effort: 'xhigh' },
    ],
  });
  assert.equal(smart.ok, true);
  assert.equal(smart.value.routing.poolMode, 'exclude');
  assert.deepEqual(smart.value.routing.excludedProviders, ['claude:ignored-1', 'codex-exp:ignored-2']);
  assert.equal(smart.value.routing.allowAutoEffort, true);
  for (const c of smart.value.candidates) {
    assert.equal(c.autoModel, true);
    assert.equal(c.model, undefined);
    assert.equal(c.effort, 'auto');
  }

  const tooFewExcluded = run.buildAutoSelection({
    pick: run.PICK_SMART,
    poolMode: run.POOL_MODE_EXCLUDE,
    rows: [{ providerId: 'a', cli: 'claude' }],
  });
  assert.equal(tooFewExcluded.ok, false);
  assert.match(tooFewExcluded.error, /排除后可用线路不足 2 条/);

  // 顺序模式依然需要用户手动选择模型与 effort
  const ordered = run.buildAutoSelection({
    pick: run.PICK_ORDER,
    rows: [
      { providerId: 'a', cli: 'claude', model: 'claude-opus-4-6', effort: 'high' },
      { providerId: 'b', cli: 'codex-exp', model: 'gpt-5.4', effort: 'xhigh' },
    ],
  });
  assert.equal(ordered.ok, true);
  assert.equal(ordered.value.candidates[0].model, 'claude-opus-4-6');
  assert.equal(ordered.value.candidates[0].effort, 'high');
  assert.equal(ordered.value.candidates[0].autoModel, undefined);
  assert.equal(ordered.value.candidates[1].model, 'gpt-5.4');
  assert.equal(ordered.value.candidates[1].effort, 'xhigh');
});

test('智能切换仅采集主 CLI 配原始 provider，不引入 zcode/kimi 等复用别家的冗余条目', () => {
  const controls = require('../public/run-config-controls');
  const claudeLine = { id: 'c1', name: 'Claude 官方', appType: 'claude', model: 'claude-opus-4-6' };
  const codexLine = { id: 'x1', name: 'Codex Responses', appType: 'codex', model: 'gpt-5.4' };
  const lines = controls.collectPrimarySmartLines({
    availableClis: [
      { cli: 'claude', ok: true },
      { cli: 'codex-exp', ok: true },
      { cli: 'zcode', ok: true },
      { cli: 'kimi', ok: true },
      { cli: 'dsh', ok: true },
      { cli: 'agy', ok: true },
    ],
    nativePickerItems: () => [],
    vendorNativeSet: new Set(['dsh', 'agy']),
    vendorNativeProvidersFor: cli => [{ value: `${cli}-native:${cli}`, label: `${cli} 原生` }],
    providersOf: cli => {
      if (cli === 'claude') return [claudeLine];
      if (cli === 'codex-exp') return [codexLine];
      if (cli === 'zcode') return [claudeLine, codexLine];
      if (cli === 'kimi') return [codexLine];
      if (cli === 'dsh') return [claudeLine];
      return [];
    },
    cliChoiceLabel: cli => cli,
  });
  assert.deepEqual(
    lines.map(item => `${item.cli}:${item.providerId}`),
    ['claude:c1', 'codex-exp:x1', 'dsh:dsh-native:dsh', 'agy:agy-native:agy'],
  );
  assert.equal(controls.isOriginalProviderForCli(codexLine, 'zcode'), false);
  assert.equal(controls.isOriginalProviderForCli(codexLine, 'codex-exp'), true);
});

test('运行配置为智能池提供 OpenCode 原生线路收集器', () => {
  const fs = require('node:fs');
  const path = require('node:path');
  const ROOT = path.join(__dirname, '..');
  const source = fs.readFileSync(path.join(ROOT, 'public', 'run-config.js'), 'utf8');
  assert.match(source, /function nativePickerItems\(\) \{[\s\S]*?openCodeNativeProviders\(\)/);
  assert.match(source, /nativePickerItems,\s*\n\s*vendorNativeSet/);
});

test('套用全局智能等自动预设会切到自动挑选模式，智能切换区域可见', () => {
  const fs = require('node:fs');
  const path = require('node:path');
  const source = fs.readFileSync(path.join(__dirname, '..', 'public', 'run-config.js'), 'utf8');
  const body = source.match(/async function applyPreset\(id\) \{[\s\S]*?\n    \}\n\n    \/\/ ── 页脚/s)?.[0] || '';
  assert.match(body, /mode = MODE_AUTO;/);
  assert.match(body, /mode = MODE_AUTO;[\s\S]*?renderModes\(\);[\s\S]*?renderAuto\(\);/);
});

test('官方预设「全局智能」预置智能切换与排除模式，胶囊识别且不误匹配普通池子', () => {
  const builtins = run.officialPresets();
  assert.equal(builtins.length, 1);
  const official = builtins[0];
  assert.equal(official.id, run.OFFICIAL_GLOBAL_SMART_PRESET_ID);
  assert.equal(official.official, true);
  assert.equal(official.pick, run.PICK_SMART);
  assert.equal(official.tiering, run.INTELLIGENCE_TIERING);
  assert.equal(official.poolMode, run.POOL_MODE_EXCLUDE);
  assert.deepEqual([...official.excludedProviders], []);
  assert.equal(run.isOfficialPreset(official), true);

  const built = run.buildAutoSelection({
    pick: run.PICK_SMART,
    poolMode: run.POOL_MODE_EXCLUDE,
    excludedProviders: ['claude:skip-1'],
    rows: [
      { providerId: 'a', cli: 'claude' },
      { providerId: 'b', cli: 'codex' },
    ],
  });
  assert.equal(built.ok, true);
  const provenance = run.presetProvenance(built.value, builtins, official.id);
  assert.equal(provenance, official.id);

  // 未带 presetId 时不会误匹配到官方预设
  const plainPill = run.pillModel({ next: { providerSelection: built.value } });
  assert.equal(plainPill.text, '⚡ 自动 · 智能切换 · 2 条');

  // 带上官方 presetId 时胶囊显示「全局智能」
  const officialPill = run.pillModel({
    next: { providerSelection: { ...built.value, presetId: official.id } },
  });
  assert.equal(officialPill.text, '⚡ 自动 · 全局智能 · 智能切换 · 2 条');
});

test('官方预设「全局智能」可承载机器级覆盖层：自定义规则与排除线路跟着它走', () => {
  // 覆盖层折进来后，套用它拿到的就是用户存过的设置，而不是内置模板。
  const override = {
    customRules: '优先用完中转站额度',
    excludedProviders: ['claude:relay-1'],
    smartPreference: 'quota_saver',
    savedAt: 7,
  };
  const [merged] = run.officialPresets(undefined, override);
  assert.equal(merged.customRules, '优先用完中转站额度');
  assert.deepEqual([...merged.excludedProviders], ['claude:relay-1']);
  assert.equal(merged.smartPreference, 'quota_saver');
  // 身份与形态始终来自内置基准，覆盖层改不动。
  assert.equal(merged.id, run.OFFICIAL_GLOBAL_SMART_PRESET_ID);
  assert.equal(merged.pick, run.PICK_SMART);
  assert.equal(merged.poolMode, run.POOL_MODE_EXCLUDE);

  // 反向：从条目里只摘出用户改过的那半边。
  assert.deepEqual(run.officialOverrideOf(merged), override);
  const [pristine] = run.officialPresets();
  assert.equal(run.officialOverrideOf(pristine), null);
  // 「没设过」和「设成空」等价：清空规则不留下等于默认值的覆盖层。
  assert.equal(run.officialOverrideOf({ ...pristine, customRules: '   ', excludedProviders: [], savedAt: 9 }), null);
  // 想改身份的条目摘不出任何东西。
  assert.equal(run.officialOverrideOf({ ...pristine, name: '冒名', pick: run.PICK_ORDER }), null);

  // 合并进表时官方条目仍排第一，且带着覆盖层。
  const listed = run.mergeWithOfficialPresets
    ? run.mergeWithOfficialPresets([{ id: 'u1', name: 'U1', candidates: [] }], undefined, override)
    : null;
  if (listed) {
    assert.equal(listed[0].id, run.OFFICIAL_GLOBAL_SMART_PRESET_ID);
    assert.equal(listed[0].customRules, '优先用完中转站额度');
    assert.equal(listed[1].id, 'u1');
  }
});

test('官方预设「全局智能」支持 JEV 网关配置并在切回非 JEV 时自动清理', () => {
  const controls = require('../public/run-config-controls');
  const [pristine] = run.officialPresets();
  const jevFields = controls.jevFieldsFromRouting('jev', {
    gateway: 'custom',
    endpoint: 'https://jev.example.com/v1/eval',
    model: 'jev-pro',
    apiKeyName: 'JEV_CUSTOM_API_KEY',
  });
  assert.deepEqual(jevFields, {
    jevGateway: 'custom',
    jevEndpoint: 'https://jev.example.com/v1/eval',
    jevModel: 'jev-pro',
    jevApiKeyName: 'JEV_CUSTOM_API_KEY',
  });
  const jevOverride = run.officialOverrideOf({
    ...pristine,
    evaluator: 'jev',
    ...jevFields,
    savedAt: 11,
  });
  assert.deepEqual(jevOverride, {
    evaluator: 'jev',
    jevGateway: 'custom',
    jevEndpoint: 'https://jev.example.com/v1/eval',
    jevModel: 'jev-pro',
    jevApiKeyName: 'JEV_CUSTOM_API_KEY',
    savedAt: 11,
  });
  const [merged] = run.officialPresets(undefined, jevOverride);
  assert.deepEqual(controls.routingFromPresetJev(merged), {
    gateway: 'custom',
    endpoint: 'https://jev.example.com/v1/eval',
    model: 'jev-pro',
    apiKeyName: 'JEV_CUSTOM_API_KEY',
  });
  // 切回 aux 时不再残留 JEV 网关覆盖字段。
  assert.equal(run.officialOverrideOf({ ...merged, evaluator: 'aux', savedAt: 12 }), null);
  assert.deepEqual(controls.jevFieldsFromRouting('aux', { gateway: 'openrouter' }), {});
});

test('设置页（air-provider.js）不再包含独立的全局自动 Provider 设置卡片', () => {
  const fs = require('node:fs');
  const path = require('node:path');
  const src = fs.readFileSync(path.join(__dirname, '../public/air-provider.js'), 'utf8');
  assert.equal(src.includes('air-global-auto-card'), false);
  assert.equal(src.includes('/api/global-auto-provider'), false);
});

test('智能切换内置常用选线规则预置提示词，支持一键追加与取消且不破坏手写规则', () => {
  const controls = require('../public/run-config-controls');
  assert.ok(Array.isArray(controls.SMART_RULE_PRESETS) && controls.SMART_RULE_PRESETS.length >= 5);
  const sub = controls.SMART_RULE_PRESETS.find(item => item.id === 'prefer_subscription');
  const code = controls.SMART_RULE_PRESETS.find(item => item.id === 'coding_flagship');
  assert.ok(sub && code);
  const s1 = controls.toggleSmartRulePreset('', sub.promptFallback);
  assert.equal(s1, sub.promptFallback);
  const s2 = controls.toggleSmartRulePreset(s1, code.promptFallback);
  assert.equal(s2, `${sub.promptFallback}\n${code.promptFallback}`);
  const s3 = controls.toggleSmartRulePreset(`自定义规则\n${s2}`, sub.promptFallback);
  assert.equal(s3, `自定义规则\n${code.promptFallback}`);
});

test('open() 在未显式配置线路时支持 options.defaultPresetId 自动套用全局智能预设', () => {
  const fs = require('node:fs');
  const path = require('node:path');
  const src = fs.readFileSync(path.join(__dirname, '../public/run-config.js'), 'utf8');
  assert.equal(run.OFFICIAL_GLOBAL_SMART_PRESET_ID, 'official:global-smart');
  assert.ok(src.includes('options && options.defaultPresetId && !config.providerSelection && !clean(config.provider) && !clean(config.model)'));
  assert.ok(src.includes('await applyPreset(options.defaultPresetId)'));
});

test('自定义选线规则沿用上次提交，已配置的规则和主动清空优先', () => {
  const storage = new Map();
  const originalWindow = global.window;
  global.window = { localStorage: {
    getItem: key => storage.get(key) ?? null,
    setItem: (key, value) => storage.set(key, value),
  } };
  try {
    const preference = run.smartRulesPreference();
    const useLast = { useLast: true };
    const preferLast = { useLast: true, preferLast: true };
    assert.equal(preference.initial('上次任务的规则', preferLast), '上次任务的规则');
    preference.remember({ routing: { provider: 'smart', evaluator: 'aux', customRules: '优先用包月订阅' } });
    const reopened = run.smartRulesPreference();
    assert.equal(reopened.initial(undefined, useLast), '优先用包月订阅');
    assert.equal(reopened.initial('上次任务的规则', preferLast), '优先用包月订阅');
    assert.equal(reopened.initial('任务自己的规则', useLast), '任务自己的规则');
    assert.equal(reopened.initial('', useLast), '');
    assert.equal(reopened.initial(undefined), '');
    assert.equal(run.smartRulesPreference('other-machine').initial(undefined, useLast), '');

    reopened.remember({ routing: { provider: 'smart', evaluator: 'local' } });
    reopened.remember({ mode: 'auto', cliSwitch: 'failover' });
    assert.equal(reopened.initial(undefined, useLast), '优先用包月订阅');
    reopened.remember({ routing: { provider: 'smart', evaluator: 'aux' } });
    assert.equal(run.smartRulesPreference().initial('上次任务的规则', preferLast), '');
  } finally {
    if (originalWindow === undefined) delete global.window;
    else global.window = originalWindow;
  }
});

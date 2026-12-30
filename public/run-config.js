'use strict';

// 运行配置胶囊统一选择 CLI、线路、模型与推理强度，替代旧三步表单。
// 固定模式选一条线路；自动模式的池每行包含 CLI、线路与模型。
// 自动按顺序失败切换（failover），或由 Jev 按消息难度选择（routing）。
// 协议、线格式和文案为纯函数（test-run-config）；DOM 只在 open/render 中。
// 目录、模型与预设分别复用 MultiCCProviderCatalog、MultiCCChatAiConfig、MultiCCAutoProviderEditor。
(function initRunConfig(root, factory) {
  const api = factory();
  if (typeof module === 'object' && module.exports) module.exports = api;
  if (root) root.MultiCCRunConfig = api;
})(typeof window !== 'undefined' ? window : null, function createRunConfigApi() {
  const scope = () => (typeof window !== 'undefined' ? window : null);

  // ── 常量 ──────────────────────────────────────────────────────
  const MODE_FIXED = 'fixed';
  const MODE_AUTO = 'auto';
  const PICK_ORDER = 'order';
  const PICK_SMART = 'smart';
  const PICK_DIFFICULTY = 'difficulty';
  const POOL_MODE_EXCLUDE = 'exclude';
  const POOL_MODE_INCLUDE = 'include';
  const SMART_PREFERENCES = Object.freeze(['quality', 'balanced', 'quota_saver']);
  const SMART_EVALUATORS = Object.freeze(['aux', 'jev', 'local']);
  const DEFAULT_EVALUATOR = 'aux';
  const DEFAULT_REEVAL_INTERVAL_MS = 24 * 60 * 60 * 1000;
  // 档位只有三档：简单 / 中等 / 复杂。服务端只认 tiers 键（t1/t2/…），这三档在
  // 保存时按「弱→强」压成 t1..tn，最多三条。
  const TIERS = Object.freeze(['simple', 'medium', 'complex']);
  const TIER_KEYS = Object.freeze({ simple: 't1', medium: 't2', complex: 't3' });
  // 行里「自动（智能选）」那一项在下拉里的值：它不是一个真实模型，保存时折成
  // candidate.autoModel。
  const AUTO_MODEL_VALUE = '__auto_model__';
  // auto-provider-editor.js 存预设用的 localStorage 键（那个模块没导出这个常量）。
  const PRESET_KEY = 'multicc.autoProvider.presets.v1';
  const LAST_SMART_RULES_KEY = 'multicc.runConfig.lastSmartRules.v1';
  const DEFAULT_TIERING = 'manual';
  const PRICE_TIERING = 'price';
  const INTELLIGENCE_TIERING = 'intelligence';
  const MAX_ATTEMPTS = 4;
  const MIN_ATTEMPTS = 2;
  // 与服务端 auto_provider_config.rs 一致：非智能池 12；智能池不限，超 100 截断。
  const MAX_POOL_CANDIDATES = 12;
  const MAX_SERVER_PRIORITY = 100;
  const NATIVE_PREFIX = 'opencode-native:';
  // 厂商原生线路：CLI 自己管账号和模型目录，MultiCC provider 表里没有条目。
  // OpenCode 会有多条（Zen / Go / auth login），Command Code 只有一条。
  const VENDOR_NATIVE_SUFFIX = '-native:';
  const VENDOR_NATIVE_CLIS = Object.freeze(['qoder', 'codebuddy', 'pi', 'commandcode', 'dsh', 'grok', 'agy']);
  const VENDOR_NATIVE_SET = new Set(VENDOR_NATIVE_CLIS);
  // Lanes that have no managed provider pool at all: their only line is the
  // vendor catalog. dsh/grok are managed-capable and therefore absent here.
  const VENDOR_ONLY_CLIS = new Set(['qoder', 'codebuddy', 'pi', 'commandcode', 'agy']);
  // 一条线路能不能被某条车道跑，只由两件事决定：协议对不对得上，以及那条车道要不要
  // 凭据。这张表是车道属性（权威表在服务端 src/cli/cli-capability.js）在这里的投影。
  // 'both' = 两种协议都能跑（opencode 自己配、zcode 直连上游）。
  const CLI_PROTOCOLS = Object.freeze({
    claude: 'anthropic',
    'claude-exp': 'anthropic',
    codex: 'openai_responses',
    'codex-exp': 'openai_responses',
    opencode: 'both',
    zcode: 'both',
    kimi: 'openai_responses',
    // 自持目录的车道：'both' 只表示它能进池，实际只能跑自己的原生线路
    // （见 cliLineVerdict 的 VENDOR_ONLY_CLIS 分支）。
    qoder: 'both',
    codebuddy: 'both',
    agy: 'both',
    pi: 'both',
    commandcode: 'both',
    dsh: 'anthropic',
    // Grok & MultiCC builtin multi-protocol CLI lane.
    grok: 'both', builtin: 'both',
  });
  const AUTO_CLIS = Object.freeze(Object.keys(CLI_PROTOCOLS));
  // 直连上游的车道：线路必须自带 baseUrl 与 token，否则这条组合跑不起来。
  const CREDENTIAL_CLIS = Object.freeze(['zcode', 'kimi', 'dsh', 'grok']);

  // ── 小工具 ────────────────────────────────────────────────────────────────
  function fail(error, code) {
    return Object.freeze({ ok: false, value: null, error, code });
  }

  function ok(value, note = null) {
    return Object.freeze({ ok: true, value, error: null, code: null, note });
  }

  function clean(value) {
    return value == null ? '' : String(value).trim();
  }

  // 拖动排序：把 from 位置的元素挪到 to 位置，返回新数组（不原地改）。
  function reorder(list, from, to) {
    const out = [...(Array.isArray(list) ? list : [])];
    if (from < 0 || to < 0 || from >= out.length || to >= out.length || from === to) return out;
    const [item] = out.splice(from, 1);
    out.splice(to, 0, item);
    return out;
  }

  function protocolOf(value) {
    const raw = value && (value.protocol || value.apiFormat);
    const protocol = raw === 'openai_chat' ? 'openai_responses' : raw;
    return protocol === 'anthropic' || protocol === 'openai_responses' ? protocol : null;
  }

  function isOpenCodeNativeLine(providerId) {
    return clean(providerId).startsWith(NATIVE_PREFIX);
  }

  function vendorNativeCliOf(providerId) {
    const text = clean(providerId);
    const at = text.indexOf(VENDOR_NATIVE_SUFFIX);
    if (at <= 0) return '';
    const cli = text.slice(0, at);
    return VENDOR_NATIVE_SET.has(cli) ? cli : '';
  }

  function isVendorNativeLine(providerId) {
    return vendorNativeCliOf(providerId) !== '';
  }

  function isNativeLine(providerId) {
    return isOpenCodeNativeLine(providerId) || isVendorNativeLine(providerId);
  }

  // 这条原生线路属于哪条车道；空串 = 不是原生线路。
  function nativeLineCli(providerId) {
    if (isOpenCodeNativeLine(providerId)) return 'opencode';
    return vendorNativeCliOf(providerId);
  }

  function nativeLineId(providerId) {
    const text = clean(providerId);
    if (text.startsWith(NATIVE_PREFIX)) return text.slice(NATIVE_PREFIX.length);
    if (isVendorNativeLine(text)) return text.slice(text.indexOf(VENDOR_NATIVE_SUFFIX) + VENDOR_NATIVE_SUFFIX.length);
    return '';
  }

  function nativeLineValue(id) {
    return NATIVE_PREFIX + clean(id);
  }

  // OpenCode 自己的线路（Zen / Go / `opencode auth login` 过的）不是 multicc 的
  // provider：会话里存成 provider 空 + `<线路id>/<模型>`（见 buildFixedPatch），
  // provider 表里查不到任何名字。药丸要摆「OpenCode Go」而不是「默认线路」，只能
  // 从这个前缀翻回来 —— boot() 认 nativeFromModel 是同一件事，名字表仍只有
  // chat-ai-config.js 那一份。
  function openCodeRouteName(cli, provider, model) {
    if (clean(cli) !== 'opencode' || clean(provider)) return '';
    const text = clean(model);
    const slash = text.indexOf('/');
    if (slash <= 0) return '';
    const id = text.slice(0, slash);
    const api = scope() && scope().MultiCCChatAiConfig;
    return api && typeof api.openCodeNativeProviderLabel === 'function'
      ? clean(api.openCodeNativeProviderLabel(id)) : '';
  }

  // 将原生线路或 Provider 归一化，供兼容性判定使用。
  function lineShape(value, provider) {
    if (isNativeLine(value)) {
      return { id: clean(value), native: true, protocol: null, hasToken: false, baseUrl: '' };
    }
    const source = provider || {};
    return {
      id: clean(value),
      ...(source.virtual ? { virtual: source.virtual, appType: source.appType } : {}),
      ...(source.builtinSource ? { builtinSource: true } : {}),
      native: false,
      protocol: protocolOf(source),
      hasToken: source.hasToken === true,
      baseUrl: clean(source.baseUrl),
    };
  }

  // ── 子 agent（子任务）线路：家族、默认值、同步摘要 ────────────────────────
  // 服务端按「家族」存子 agent 默认（src 那份是 claude / codex）：claude 与
  // claude-exp 是同一族，codex 与 codex-exp 是同一族。这里只做这条映射，别处
  // （同步按钮文案、默认值查找、测试）都用它，不要再各写一张表。
  const SUBAGENT_GUIDE_KEY = 'multicc.runConfig.subagentGuide.v1';

  function subagentFamily(cli) {
    const value = clean(cli);
    if (value === 'claude' || value === 'claude-exp') return 'claude';
    if (value === 'codex' || value === 'codex-exp') return 'codex';
    return '';
  }

  // 家族在按钮文案里的名字是产品名（不翻译）；不认识就退回空串，调用方自己兜底。
  function subagentFamilyLabel(family) {
    return family === 'claude' ? 'Claude Code' : family === 'codex' ? 'Codex' : '';
  }

  // 家族对应的目录 CLI：/api/providers?cli=… 与默认线路的 provider 名字都按它查。
  function subagentFamilyCli(family) {
    return family === 'claude' ? 'claude' : family === 'codex' ? 'codex' : '';
  }

  // 一条 {providerId, model} 要么两半都在，要么根本不算设置 —— 与
  // chat-ai-config.js resolveSubagent()、服务端 subagent.js 同一条规矩。
  function normalizeSubagentRoute(value) {
    if (!value || typeof value !== 'object') return null;
    const providerId = clean(value.providerId).slice(0, 180);
    const model = clean(value.model).slice(0, 100);
    return providerId && model ? Object.freeze({ providerId, model }) : null;
  }

  function sameSubagentRoute(a, b) {
    const left = normalizeSubagentRoute(a);
    const right = normalizeSubagentRoute(b);
    if (!left || !right) return !left && !right;
    return left.providerId === right.providerId && left.model === right.model;
  }

  // defaults 既可以是 /api/providers 回来的整份目录（catalog.defaults），也可以
  // 只是那份 defaults 对象；两处都能查，调用方不用先剥一层。
  function subagentDefaultFor(defaults, cli) {
    const family = subagentFamily(cli);
    if (!family) return null;
    const source = defaults && typeof defaults === 'object' ? defaults : {};
    const table = source.defaults && typeof source.defaults === 'object' ? source.defaults : source;
    const routes = table.subagent && typeof table.subagent === 'object' ? table.subagent : {};
    return normalizeSubagentRoute(routes[family]);
  }

  const controlApi = (typeof module === 'object' && module.exports
    ? require('./run-config-controls') : scope().MultiCCRunConfigControls);
  const {
    BORROWED_ONLY_CLIS, OFFICIAL_GLOBAL_SMART_PRESET_ID, isOfficialPreset,
    isOriginalProviderForCli, mergeWithOfficialPresets, officialOverrideOf, officialPresets, samePool, poolIsSubset,
  } = controlApi;
  const guideFlags = controlApi.createGuideFlags(SUBAGENT_GUIDE_KEY);
  const guideSeen = storage => guideFlags.seen(storage);
  const markGuideSeen = storage => guideFlags.mark(storage);
  const { matchPreset, presetProvenance } = controlApi.createPresetMatcher({ clean });
  const pillText = model => controlApi.pillText(model);
  const { syncSummary, clearSummary } = controlApi.createSubagentSummaries({ tt, clean, subagentFamilyLabel });

  // ── 兼容矩阵（纯）────────────────────────────────────────────────────────
  // 返回值永远是 { ok } 或 { ok:false, code, reason, short }。reason 是可以直接
  // 摆在界面上的一句长话（行里的黄色告警用），short 是同一条理由的短标签 ——
  // 行上那颗 CLI 小下拉只有一行的位置，长句会被截断成看不懂的半截话。
  const SHORT_REASON = Object.freeze({
    unsupported_cli: '不支持',
    unknown_protocol: '没有协议信息',
    native_line_needs_opencode: '仅 OpenCode',
    protocol_mismatch: '协议不符',
    needs_credentials: '需要 API key',
  });

  function cliLineVerdict(cli, line, label) {
    const who = clean(cli);
    const target = line || {};
    const name = typeof label === 'function' ? label : value => value;
    if (target.builtinSource && who !== 'builtin') return { ok: false,
      code: 'builtin_source_only', reason: '这条本机线路仅支持内置 AI 执行器', short: '仅内置执行器' };
    if (target.virtual && who.replace(/-exp$/, '') !== target.appType) return { ok: false,
      code: 'virtual_cli_mismatch', reason: `此虚拟组合仅支持 ${target.appType} CLI`, short: '仅限同 CLI' };
    if (!CLI_PROTOCOLS[who]) {
      return { ok: false, code: 'unsupported_cli', reason: `不支持的 CLI：${who || '（空）'}`,
        short: SHORT_REASON.unsupported_cli };
    }
    if (target.native) {
      const owner = nativeLineCli(target.id);
      if (who === owner) return { ok: true };
      if (owner === 'opencode') {
        return { ok: false, code: 'native_line_needs_opencode', reason: 'OpenCode 自己的线路只能用 OpenCode 跑',
          short: SHORT_REASON.native_line_needs_opencode };
      }
      const ownerName = name(owner) || owner;
      return { ok: false, code: 'native_line_needs_cli', reason: `${ownerName} 自己的线路只能用 ${ownerName} 跑`,
        short: `仅 ${ownerName}` };
    }
    // 没有 MultiCC provider 池的车道只能跑自己的目录 —— 这不是协议问题，而是
    // 它没有对应的 provider 绑定。dsh/grok 有托管池，走下面的正常协议检查。
    if (VENDOR_ONLY_CLIS.has(who)) {
      return { ok: false, code: 'vendor_native_only',
        reason: `${name(who) || who} 只能跑它自己的线路`, short: '用自己的线路' };
    }
    const protocol = protocolOf(target);
    if (!protocol) {
      return { ok: false, code: 'unknown_protocol', reason: '这条线路没有协议信息，用不了',
        short: SHORT_REASON.unknown_protocol };
    }
    const allows = CLI_PROTOCOLS[who];
    if (allows !== 'both' && allows !== protocol) {
      return { ok: false, code: 'protocol_mismatch',
        reason: `${name(who)} 跑不了 ${protocol === 'anthropic' ? 'Anthropic' : 'OpenAI Responses'} 协议的线路`,
        short: SHORT_REASON.protocol_mismatch };
    }
    if (CREDENTIAL_CLIS.includes(who) && !(target.hasToken === true && target.baseUrl)) {
      return { ok: false, code: 'needs_credentials', reason: `${name(who)} 需要 API key，这条用不了`,
        short: SHORT_REASON.needs_credentials };
    }
    return { ok: true };
  }

  // 不兼容的旧配置留在原位说明原因，保存时拦截。
  function rowIssue(row, line, label) {
    if (!row) return null;
    if (!line) return { code: 'missing_line', reason: '这条线路已经不在线路表里了' };
    const verdict = cliLineVerdict(row.cli, line, label);
    if (verdict.ok) return null;
    return { code: verdict.code, reason: `${verdict.reason} —— 换个 CLI 或移除这一行` };
  }

  // 池子 / 预设里引用了「已经被删掉的供应商」的那些行。三处共用：保存预设、
  // 预设列表的失效标记、套用被拦时的提示。
  //
  // 两类行不算：
  //   · 原生线路（OpenCode 原生 / 厂商原生）没有 MultiCC 供应商记录，本来就不在
  //     目录里，删除线上一行「供应商」是没意义的；
  //   · 车道目录还没取到（或取失败）时不判 —— 拿不到目录不等于线路被删，宁可
  //     漏报也别把整池标红。目录取回来之后调用方重画一次即可。
  // 返回值每项 { providerId, cli, label }，label 能直接摆进提示里：行上存过
  // 名字就用名字，否则用 id 前 8 位 + 车道（如 `ff06af1b（claude-exp）`）。
  function missingProviderLines(rows, catalogs) {
    const out = [];
    const seen = new Set();
    for (const row of Array.isArray(rows) ? rows : []) {
      if (!row) continue;
      const providerId = clean(row.providerId);
      const cli = clean(row.cli);
      if (!providerId || !cli || isNativeLine(providerId)) continue;
      const catalog = catalogs && typeof catalogs.get === 'function' ? catalogs.get(cli) : null;
      if (!catalog) continue;
      const providers = Array.isArray(catalog)
        ? catalog : (Array.isArray(catalog.providers) ? catalog.providers : []);
      const found = providers.some(item => item && String(item.id) === providerId
        && (!Array.isArray(item.compatibleClis) || item.compatibleClis.includes(cli)));
      if (found) continue;
      const key = `${cli}\n${providerId}`;
      if (seen.has(key)) continue;
      seen.add(key);
      const name = clean(row.name);
      out.push(Object.freeze({
        providerId, cli,
        label: name ? `${name}（${cli}）` : `${providerId.slice(0, 8)}（${cli}）`,
      }));
    }
    return out;
  }

  // 能把某条线路跑起来的所有 CLI，附「能不能跑」和一句短理由 —— 行上那颗 CLI
  // 下拉置灰不兼容的选项，当前不可用的 CLI 仍保留并说明原因。
  function cliChoicesForLine(line, label, clis) {
    const list = Array.isArray(clis) && clis.length ? clis : AUTO_CLIS;
    return list.map(cli => {
      const verdict = cliLineVerdict(cli, line, label);
      return { cli, ok: verdict.ok, reason: verdict.reason || '', short: verdict.short || verdict.reason || '' };
    });
  }

  // ── 自动挑选：草稿 → 服务端线格式 ──────────────────────────────────────────
  function crossesTrust(candidates, providers) {
    const editor = scope() && scope().MultiCCAutoProviderEditor;
    if (editor && typeof editor.selectionCrossesTrust === 'function') {
      return editor.selectionCrossesTrust(candidates, providers);
    }
    const byId = new Map((Array.isArray(providers) ? providers : []).map(item => [String(item.id), item]));
    const domains = new Set();
    for (const candidate of Array.isArray(candidates) ? candidates : []) {
      const provider = byId.get(String(candidate && candidate.providerId));
      if (provider) domains.add(provider.isOfficial ? 'official' : 'user-managed');
    }
    return domains.size > 1;
  }

  function gatewayTable() {
    const editor = scope()?.MultiCCAutoProviderEditor || (typeof module === 'object' && require('./auto-provider-editor'));
    return editor?.ROUTING_GATEWAY_INFO || {};
  }

  function defaultKeyName(gateway) {
    const info = gatewayTable()[gateway];
    return (info && info.keyName) || 'jev-api-key';
  }

  function routingOf(draft) {
    const source = (draft && draft.routing) || {};
    const editor = scope() && scope().MultiCCAutoProviderEditor;
    const gateway = (editor && typeof editor.routingGatewayOf === 'function'
      ? editor.routingGatewayOf(source.gateway)
      : clean(source.gateway)) || 'vercel';
    return {
      gateway,
      endpoint: clean(source.endpoint),
      model: clean(source.model),
      apiKeyName: clean(source.apiKeyName) || defaultKeyName(gateway),
    };
  }

  // 草稿 → providerSelection。返回 Result 形状，dialog 拿 ok 决定能不能保存。
  function buildAutoSelection(draft = {}) {
    const rows = [];
    for (const row of Array.isArray(draft.rows) ? draft.rows : []) {
      if (!row || row.enabled === false) continue;
      if (!clean(row.providerId)) continue;
      rows.push(row);
    }
    if (rows.length < 2) {
      return fail(
        draft.poolMode === POOL_MODE_EXCLUDE
          ? '排除后可用线路不足 2 条，请至少保留 2 条线路。'
          : '自动挑选至少要两条线路（现在只有 1 条能用的）。',
        'insufficient_candidates',
      );
    }
    const smart = draft.pick === PICK_SMART
      || (draft.pick === PICK_DIFFICULTY && draft.tiering === INTELLIGENCE_TIERING);
    const difficulty = smart || draft.pick === PICK_DIFFICULTY;
    const manual = !smart && difficulty && draft.tiering !== 'price';
    const candidates = [];
    for (const row of rows) {
      const cli = clean(row.cli);
      if (!cli) return fail('每一行都要有一个 CLI。', 'invalid_provider_candidate');
      const candidate = { providerId: clean(row.providerId), cli };
      const model = clean(row.model);
      // 智能切换由 AI 根据模型智能表与 effort 表统一决定模型与推理强度，不手动锁定。
      if (smart) {
        candidate.autoModel = true;
        candidate.effort = 'auto';
      } else {
        if (difficulty && row.autoModel === true) candidate.autoModel = true;
        else if (model) candidate.model = model;
        if (clean(row.effort)) candidate.effort = clean(row.effort);
        if (row.claudeWorkflow && canonicalChoiceCli(cli) === 'claude') candidate.claudeWorkflow = true;
      }
      if (manual) {
        const tier = TIERS.find(value => value === row.tier) || null;
        if (!tier) return fail('「我自己标」时，每行都要标一个档位。', 'provider_routing_requires_tiers');
        candidate._tier = tier;
      }
      candidate.priority = candidates.length + 1;
      candidate.enabled = true;
      candidates.push(candidate);
    }
    let tiers = [];
    if (manual) {
      const used = TIERS.filter(tier => candidates.some(candidate => candidate._tier === tier));
      if (used.length < 2) {
        return fail('至少要给两条线路分到不同的档位。', 'provider_routing_requires_tiers');
      }
      tiers = used.map(tier => TIER_KEYS[tier]);
      for (const candidate of candidates) {
        candidate.tier = TIER_KEYS[candidate._tier];
        delete candidate._tier;
      }
    }
    for (const candidate of candidates) delete candidate._tier;
    // 上限与服务端一致：非智能超 12 先拦住；智能超 100 按池内顺序截断并提示。
    if (!smart && candidates.length > MAX_POOL_CANDIDATES) {
      return fail(`自动挑选最多支持 ${MAX_POOL_CANDIDATES} 条线路（现在有 ${candidates.length} 条），请删掉几行再保存。`, 'too_many_candidates');
    }
    let note = null;
    if (smart && candidates.length > MAX_SERVER_PRIORITY) {
      candidates.length = MAX_SERVER_PRIORITY;
      note = `线路超过 ${MAX_SERVER_PRIORITY} 条，已按当前排序保留前 ${MAX_SERVER_PRIORITY} 条，其余未纳入。`;
    }
    const providers = Array.isArray(draft.providers) ? draft.providers : [];
    const selection = {
      version: 1,
      mode: 'auto',
      candidates,
      // The pool is the attempt budget; `draft.maxAttempts` is ignored.
      maxAttempts: Math.max(MIN_ATTEMPTS, candidates.length),
      sticky: draft.sticky !== false,
      preferMaxQuota: draft.preferMaxQuota !== false,
      // 混用官方账号与他人自管线路已默认放行；保留 allowCrossTrust 字段以兼容 v1 schema。
      allowCrossTrust: crossesTrust(candidates, providers),
      cliSwitch: difficulty ? 'routing' : 'failover',
    };
    if (smart) {
      const pref = SMART_PREFERENCES.includes(draft.smartPreference) ? draft.smartPreference : 'balanced';
      const evaluator = SMART_EVALUATORS.includes(draft.evaluator) ? draft.evaluator : DEFAULT_EVALUATOR;
      const reevalMs = Number.isFinite(Number(draft.reevalIntervalMs)) && Number(draft.reevalIntervalMs) >= 0
        ? Math.trunc(Number(draft.reevalIntervalMs))
        : DEFAULT_REEVAL_INTERVAL_MS;
      const customRules = typeof draft.customRules === 'string' ? draft.customRules.trim().slice(0, 1000) : '';
      const target = evaluator === 'jev' ? routingOf(draft) : null;
      if (target?.gateway === 'custom') {
        const error = (scope()?.MultiCCAutoProviderEditor
          || (typeof module === 'object' && require('./auto-provider-editor'))).customEndpointError(target.endpoint);
        if (error) return fail(error, 'invalid_provider_routing');
      }
      const poolMode = draft.poolMode === POOL_MODE_EXCLUDE || draft.poolMode === POOL_MODE_INCLUDE
        ? draft.poolMode : '';
      const excludedProviders = poolMode === POOL_MODE_EXCLUDE && Array.isArray(draft.excludedProviders)
        ? [...new Set(draft.excludedProviders.map(clean).filter(Boolean))] : [];
      selection.routing = {
        version: 1,
        provider: 'smart',
        tiering: INTELLIGENCE_TIERING,
        evaluator,
        preference: pref,
        allowAutoEffort: true,
        reevalIntervalMs: reevalMs,
        ...(customRules && evaluator !== 'local' ? { customRules } : {}),
        ...(poolMode ? { poolMode } : {}),
        ...(excludedProviders.length ? { excludedProviders } : {}),
        ...(target ? {
          gateway: target.gateway, apiKeyName: target.apiKeyName,
          ...(target.gateway === 'custom' ? { endpoint: target.endpoint } : {}),
          ...(target.model ? { model: target.model } : {}),
        } : {}),
      };
    } else if (difficulty) {
      const routing = routingOf(draft);
      selection.routing = {
        version: 1,
        provider: 'jev',
        gateway: routing.gateway,
        apiKeyName: routing.apiKeyName,
        ...(routing.endpoint ? { endpoint: routing.endpoint } : {}),
        ...(routing.model ? { model: routing.model } : {}),
        ...(manual ? { tiers } : { tiering: 'price' }),
      };
    }
    return ok(selection, note);
  }

  // 固定一条：provider + model 两个字段（providerSelection 归 null）。
  // 原生 OpenCode 线路保存成 provider 空 + `<id>/<model>` 模型，和服务端一致。
  function buildFixedPatch(draft = {}) {
    const value = clean(draft.providerId);
    const cli = clean(draft.cli);
    let model = clean(draft.model);
    let provider = null;
    if (isNativeLine(value)) {
      if (nativeLineCli(value) !== cli) return fail('厂商原生线路只能用它自己的 CLI 跑。', 'provider_cli_mismatch');
      if (isOpenCodeNativeLine(value)) {
        const id = nativeLineId(value);
        const chosen = model || clean(draft.nativeDefaultModel);
        if (!chosen) return fail('挑一条 OpenCode 的线路和它的模型。', 'invalid_provider_candidate');
        model = chosen.startsWith(`${id}/`) ? chosen : `${id}/${chosen}`;
      } else {
        // 厂商原生线路：provider 留空，model 就是厂商目录里的原始 id。
        // 空模型 = 用这条 CLI 自己的默认模型。
        model = model || clean(draft.nativeDefaultModel);
      }
    } else {
      provider = value || null;
    }
    return ok({
      provider,
      providerSelection: null,
      model: model || null,
      effort: cli ? clean(draft.effort) || null : null,
    });
  }

  // ── 胶囊 ─────────────────────────────────────────────────────────────────
  // 输入是会话配置的两份：current = 正在跑的那份，next = 把 pendingConfiguration
  // 折进来之后的那份。pending 只影响颜色与那句「下一轮生效」。
  function pillModel(input = {}) {
    const next = input.next || input.current || {};
    const current = input.current || {};
    const selection = next.providerSelection;
    const auto = !!(selection && selection.mode === 'auto');
    const catalog = scope() && scope().MultiCCProviderCatalog;
    const cliLabel = cli => (catalog && catalog.cliDisplayName ? catalog.cliDisplayName(cli) : clean(cli));
    const mark = cli => (catalog && catalog.cliShortMark ? catalog.cliShortMark(cli) : clean(cli).slice(0, 2).toUpperCase());
    const pending = input.pending === true;
    // 「下一轮生效」这句由调用方给（air.js 有 i18n 键 airTaskAiPending），缺了就用中文默认。
    const pendingLabel = clean(input.pendingLabel) || '下一轮生效';
    const native = (catalog && catalog.nativeRouteLabel ? catalog.nativeRouteLabel(next.cli) : '')
      || openCodeRouteName(next.cli, next.provider, next.model);
    const agyAccountRoute = (cfg, explicitRoute) => {
      if (clean(cfg && cfg.cli) !== 'agy') return '';
      const named = clean(cfg && cfg.agyAccountName);
      if (named) return named;
      const agyNative = (catalog && catalog.nativeRouteLabel ? catalog.nativeRouteLabel('agy') : '') || cliLabel('agy');
      const hint = clean(explicitRoute);
      if (hint && hint !== agyNative && hint !== cliLabel('agy')) return hint;
      const id = clean(cfg && cfg.cliAccounts && cfg.cliAccounts.agy);
      const cached = input.skipLocalAgyCache ? '' : clean(scope()?.runConfigAgyAccountLabel?.(id));
      if (cached) return cached;
      return id ? `账号 ${id.slice(0, 6)}` : '';
    };
    if (auto) {
      const isSmart = !!(selection.routing && (selection.routing.provider === 'smart' || selection.routing.tiering === INTELLIGENCE_TIERING));
      const pickLabel = isSmart ? PICK_SMART : (selection.cliSwitch === 'routing' ? PICK_DIFFICULTY : PICK_ORDER);
      const count = (selection.candidates || []).filter(candidate => candidate && candidate.enabled !== false).length;
      const currentAuto = current.providerSelection && current.providerSelection.mode === 'auto';
      const route = currentAuto ? '' : clean(input.currentRoute);
      const model = currentAuto ? '' : clean(input.currentModel);
      const currentAgy = currentAuto ? '' : agyAccountRoute(current, '');
      const turnRoute = currentAgy
        ? laneRoute(cliLabel, current.cli, currentAgy)
        : (route || (catalog && catalog.nativeRouteLabel ? catalog.nativeRouteLabel(current.cli) : ''));
      return {
        tone: 'auto',
        pending,
        mark: '⚡',
        text: [controlApi.routeLabel(({ [PICK_SMART]: '智能切换', [PICK_DIFFICULTY]: '按难度' })[pickLabel] || '按顺序', count, matchPresetName(selection)), pending ? pendingLabel : ''].filter(Boolean).join(' · '),
        turn: route || model || currentAgy ? [turnRoute, model].filter(Boolean).join(' · ') : '',
      };
    }
    const route = clean(next.cli) === 'agy'
      ? (agyAccountRoute(next, clean(input.currentRoute) || clean(next.routeName)) || native)
      : (native || clean(input.currentRoute) || clean(next.routeName));
    const model = next.cli === 'agy' && catalog?.agyModelLabel
      ? catalog.agyModelLabel(next.model, next.effectiveEffort ?? next.effort, catalog.agyAccountEfforts(next.cliAccounts?.agy)) : next.model;
    return {
      tone: 'fixed',
      pending,
      mark: mark(next.cli),
      text: [laneRoute(cliLabel, next.cli, route), clean(model), pending ? pendingLabel : ''].filter(Boolean).join(' · '),
      turn: '',
    };
  }

  const poolRows = list => controlApi.poolRows(list, clean);

  function matchPresetName(selection) {
    try {
      const hit = matchPreset(selection, pillPresets());
      return hit ? clean(hit.name) : '';
    } catch (_) { return ''; }
  }

  function readPresetStore() {
    try {
      const storage = scope() && scope().localStorage;
      if (!storage) return [];
      const raw = JSON.parse(storage.getItem(PRESET_KEY) || '[]');
      return (Array.isArray(raw) ? raw : [])
        .filter(item => item && !isOfficialPreset(item) && Array.isArray(item.candidates)
          && (item.candidates.length >= 2 || item.poolMode === POOL_MODE_EXCLUDE));
    } catch (_) { return []; }
  }

  function smartRulesPreference(machineId) {
    const key = machineId ? `${LAST_SMART_RULES_KEY}:${machineId}` : LAST_SMART_RULES_KEY;
    return {
      initial(configuredRules, { useLast = false, preferLast = false } = {}) {
        const configured = typeof configuredRules === 'string' ? configuredRules : null;
        if (!useLast || (configured !== null && !preferLast)) return configured ?? '';
        try { return scope()?.localStorage?.getItem(key) ?? configured ?? ''; }
        catch (_) { return configured ?? ''; }
      },
      remember(selection) {
        const routing = selection.routing;
        if (routing?.provider !== 'smart' || routing.evaluator === 'local') return;
        try { scope()?.localStorage?.setItem(key, routing.customRules ?? ''); }
        catch (_) { /* 浏览器禁用存储时仍可保存运行配置。 */ }
      },
    };
  }

  const officialOverride = controlApi.createOfficialOverrideStore({
    storage: () => scope() && scope().localStorage, tt,
  });
  const presetsPayload = () => officialOverride.payload(readPresetStore());

  // The pill must also work before the configuration dialog has ever opened on
  // this browser. Keep the shared catalog in memory; do not replace the local
  // cache, which may contain presets that still need to be merged by the editor.
  let sharedPresets = null;
  let presetCatalogVersion = 0;
  let presetCatalogFetch = null;
  let presetCatalogFetchedAt = 0;
  async function refreshPresetCatalog(request) {
    if (presetCatalogFetch) return presetCatalogFetch;
    if (presetCatalogFetchedAt && Date.now() - presetCatalogFetchedAt < 20000) return false;
    const version = presetCatalogVersion;
    presetCatalogFetch = (async () => {
      try {
        const result = await request('/api/run-config/presets');
        if (version !== presetCatalogVersion || !Array.isArray(result && result.presets)) return false;
        sharedPresets = result.presets;
        presetCatalogFetchedAt = Date.now();
        return true;
      } catch (_) { return false; }
    })();
    try { return await presetCatalogFetch; } finally { presetCatalogFetch = null; }
  }

  function pillPresets() {
    const local = readPresetStore();
    // 服务端那份官方条目（已折入覆盖层）优先；没取到就用本机缓存的覆盖层。
    const remoteOfficial = (sharedPresets || []).find(item => item && isOfficialPreset(item));
    const override = (remoteOfficial && officialOverrideOf(remoteOfficial, tt)) || officialOverride.read();
    if (!sharedPresets) return mergeWithOfficialPresets(local, tt, override);
    const remote = sharedPresets.filter(item => item && !isOfficialPreset(item));
    const ids = new Set(remote.map(item => clean(item && item.id)).filter(Boolean));
    return mergeWithOfficialPresets([...remote, ...local.filter(item => !ids.has(clean(item.id)))], tt, override);
  }

  // 单行文案里的「车道 + 线路」两段：自持账号的车道路由名就是它的产品名，只说一遍。
  function laneRoute(cliLabel, cli, route) {
    const name = cliLabel(cli);
    return route && route !== name ? `${name} · ${route}` : name;
  }

  // ── DOM 小工具 ───────────────────────────────────────────────────────────
  // 文案走 t()（i18n.js），缺键就回落到中文默认值 —— 和 auto-provider-editor.js
  // 的 tt() 同一种写法，新增的键不需要先进目录才能用。
  function tt(key, fallback, params) {
    const api = scope();
    const out = api && typeof api.t === 'function' ? api.t(key, params) : '';
    if (out && out !== key) return out;
    // 词典里没有这个键时用中文兜底 —— 兜底串自己的 {name} 得在这儿替换掉，
    // 不然界面上会直接印出 `{name} 条线路`。
    if (!params) return fallback;
    return String(fallback).replace(/\{(\w+)\}/g, (match, name) => (
      Object.prototype.hasOwnProperty.call(params, name) ? params[name] : match));
  }

  const { el, show, option, segment, segButton } = (typeof module === 'object' && module.exports ? require('./provider-catalog') : scope().MultiCCProviderCatalog).dom;

  function mark(doc, cli, extra) {
    const catalog = scope() && scope().MultiCCProviderCatalog;
    const short = catalog && catalog.cliShortMark ? catalog.cliShortMark(cli) : clean(cli).slice(0, 2).toUpperCase();
    const badge = el(doc, 'span', `air-cli-mark rc-mark${extra ? ` ${extra}` : ''}`, short);
    badge.dataset.cli = clean(cli);
    return badge;
  }

  function missingBuiltinLine(cli, providerId, providers) {
    if (cli !== 'builtin' || !providerId || providerId === '_default_' || providers.some(item => item.id === providerId)) return null;
    return { value: providerId, disabled: true,
      label: tt('runConfigBuiltinUnavailable', '线路不可用，请重新选择 · {id}', { id: providerId }) };
  }

  function fixedDefaultLine(cli, providers, catalog) {
    // 内置执行器留空才跟随 AI 助手。两个账号池里的官方线路都只能显式选用。
    if (cli === 'builtin') return { value: '', label: tt('runConfigBuiltinDefault', '默认（跟随 AI 助手配置）') };
    if (catalog.cliProviderless?.(cli)) {
      return { value: '', label: tt('runConfigNativeOwnAccount', '{name} 自己的账号', { name: cliLabel(cli) }) };
    }
    const kind = cli.startsWith('codex') ? 'codex' : 'claude';
    const official = providers.find(item => catalog.officialProviderKind(item) === kind);
    return official ? { value: official.id } : { value: '', label: tt('runConfigNativeDefault', '默认登录 / 官方账号') };
  }

  function cliLabel(cli) {
    const catalog = scope() && scope().MultiCCProviderCatalog;
    return catalog && catalog.cliDisplayName ? catalog.cliDisplayName(cli) : clean(cli);
  }

  // Only the product name belongs in runtime configuration. Legacy IDs remain
  // readable, but execution engines are an internal compatibility detail.
  function cliChoiceLabel(cli) {
    return cliLabel(cli);
  }

  // 旧会话与安装信息仍可能带兼容别名；选择器只展示接替它的车道。
  function canonicalChoiceCli(cli) {
    if (cli === 'claude-exp') return 'claude';
    if (cli === 'codex-exp') return 'codex';
    return cli;
  }

  function chatChoiceCli(cli) {
    return canonicalChoiceCli(cli);
  }

  let requestOverride = null; // 远程目标时 open() 换成走机器代理的请求函数
  function request(url, body, method = 'POST') { if (requestOverride) return requestOverride(url, body, method);
    const options = { method, headers: { Accept: 'application/json' } };
    if (body !== undefined) {
      options.headers['Content-Type'] = 'application/json';
      options.body = JSON.stringify(body);
    }
    return fetch(url, options).then(response => response.text().then(raw => {
      let result = {};
      try { result = raw ? JSON.parse(raw) : {}; } catch (_) { result = {}; }
      if (!response.ok || result.ok === false) {
        // 大多数调用方只读 message；子 agent 同步要认出 503（服务端还没重启到
        // 带这个接口的原生模块），所以把状态码与错误码一并挂在 Error 上，其余
        // 行为一个字没变。
        const failure = new Error(result.message || result.error || result.code || `请求失败（${response.status}）`);
        failure.status = response.status;
        failure.code = result.code || null;
        throw failure;
      }
      return result;
    }));
  }

  // ── 对话框 ───────────────────────────────────────────────────────────────
  function open(entry, clis, onSaved, options) {
    const doc = typeof document !== 'undefined' ? document : null;
    const catalogApi = scope() && scope().MultiCCProviderCatalog;
    const aiApi = scope() && scope().MultiCCChatAiConfig;
    const editorApi = scope() && scope().MultiCCAutoProviderEditor;
    const controls = (scope() && scope().MultiCCRunConfigControls) || controlApi;
    if (!doc || !catalogApi || !aiApi || !controls) throw new Error(tt('runConfigComponentsMissing', '运行配置组件没有加载。'));
    requestOverride = (options && typeof options.request === 'function') ? options.request : null;
    const draft = !entry.sessionId;
    const terminalDraft = draft && entry.purpose === 'terminal';
    const stored = entry.configuration || {};
    const pending = stored.pendingConfiguration;
    const config = pending
      ? { ...stored, ...(pending.profile || {}), cli: pending.cli || stored.cli }
      : stored;
    const laneKind = terminalDraft ? 'terminal' : 'chat';
    const offersIn = cli => (catalogApi.cliOffersIn ? catalogApi.cliOffersIn(cli, laneKind) : true);
    const providerless = cli => (catalogApi.cliProviderless ? catalogApi.cliProviderless(cli) : false);
    const cliList = [...new Set([config.cli, ...(Array.isArray(clis) ? clis : [])].filter(Boolean))]
      .filter(cli => cli === config.cli || offersIn(cli));

    // ── 状态 ────────────────────────────────────────────────────────────────
    let mode = MODE_FIXED;
    let currentCli = config.cli || cliList[0] || 'claude';
    let providers = [];
    let providerValue = '';
    let modelValue = clean(config.model);
    let effortValue = null;
    const preferences = controls.reasoningPreferences(doc, config, tt);
    let pick = PICK_ORDER;
    let tiering = INTELLIGENCE_TIERING;
    let smartPreference = 'balanced';
    let evaluator = DEFAULT_EVALUATOR;
    let allowAutoEffort = true;
    let preferMaxQuota = true;
    let reevalIntervalMs = DEFAULT_REEVAL_INTERVAL_MS;
    const rulesPreference = smartRulesPreference(options?.machineId);
    let smartPoolMode = POOL_MODE_EXCLUDE;
    let smartExcluded = new Set();
    let warmingOtherClis = false;
    let rows = [];
    let maxAttempts = MIN_ATTEMPTS;
    let sticky = true;
    let activePresetId = '';
    let jev = null;
    let configuredRouting = config.providerSelection?.routing;
    let customRules = rulesPreference.initial(configuredRouting?.customRules, {
      useLast: draft, preferLast: options?.preferLastSmartRules,
    });
    let loading = false;
    let epoch = 0;
    let loginPolicy;
    const loginBlocked = (cli, id) => catalogApi.localLoginBlocked(loginPolicy, cli, id, accounts.draftPicks()?.agy);
    const vendorNativeProvidersFor = cli => cli === 'agy' && loginBlocked(cli) ? [] : aiApi.vendorNativeProvidersFor?.(cli) || [];
    const catalogLoader = controls.createCatalogLoader({
      request: cli => request(`/api/providers?cli=${encodeURIComponent(cli)}`, undefined, 'GET'),
      normalize: catalogApi.normalizeCatalog, onLoaded: absorbCatalogDefaults,
    });
    const { catalogs, errors: catalogErrors, load: loadCatalog } = catalogLoader;
    let closed = false;
    let pendingNative = '';
    let subagentSection = null;
    let linePicker = null;

    function providersOf(cli) {
      const catalog = catalogs.get(cli);
      return catalog ? catalogApi.providersForCli(catalog, cli) : [];
    }

    function providerById(cli, id) {
      return providersOf(cli).find(item => String(item.id) === String(id)) || null;
    }

    function providerName(provider) {
      if (!provider) return '';
      return `${provider.name || provider.id}${provider.model ? ` · ${provider.model}` : ''}${limitSuffix(provider)}`;
    }

    // 线路有余量缓存（/api/providers 带回的 provider.limit）就把余量挂在选项后面，
    // 让用户挑线路时看得见还剩多少；没有缓存时返回空串，选项和以前一字不差。
    // 文案全由服务端的 bar + QuotaBarView 决定，这里不写任何余量措辞。
    function limitTranslate(key, params) {
      const api = scope();
      return api && typeof api.t === 'function' ? api.t(key, params) : key;
    }

    function limitSuffix(provider) {
      return aiApi && typeof aiApi.providerLimitLabel === 'function'
        ? aiApi.providerLimitLabel(provider, limitTranslate, Date.now())
        : '';
    }

    // 给真 DOM（Auto 池行、添加线路列表）用：带颜色的余量徽标，没数据返回 null。
    function limitBadge(provider) {
      const view = scope() && scope().QuotaBarView;
      if (!provider || !provider.limit || !view) return null;
      const resolved = view.resolveProviderLimit(provider.limit, {
        now: Date.now(),
        translate: (key, params, fallback) => {
          const translated = limitTranslate(key, params);
          return translated && translated !== key ? translated : fallback;
        },
        rolled: limitTranslate('quotaRolledWindow'),
      });
      if (!resolved || !resolved.text) return null;
      const badge = el(doc, 'span', 'rc-limit', resolved.text);
      badge.style.color = resolved.color;
      if (resolved.title) badge.title = resolved.title;
      return badge;
    }

    function modelState(cli, list) {
      const catalog = catalogs.get(cli);
      const sameLine = canonicalChoiceCli(cli) === canonicalChoiceCli(config.cli);
      return {
        cli,
        providers: list || providersOf(cli),
        agyCatalog: cli === 'agy' ? accounts.agyCatalog : null,
        claudeModelOptions: scope().CLAUDE_MODEL_OPTIONS,
        defaults: (catalog && catalog.defaults) || {},
        // Only the session's own lane can reuse its computed default; after a
        // CLI/provider switch the value describes the line we just left.
        effectiveModel: sameLine ? clean(config.effectiveModel) : '',
        effectiveProvider: sameLine ? clean(config.provider) : '',
        translate: key => ({ default: tt('runConfigModelDefault', '线路默认'), custom: tt('runConfigModelCustom', '自定义…') })[key] || key,
      };
    }

    function lineName(row) {
      const saved = row.name;
      if (isNativeLine(row.providerId)) return saved || nativeLabelOf(row.providerId);
      const provider = providerById(row.cli, row.providerId);
      return provider ? (provider.name || provider.id) : (saved || row.providerId);
    }

    function nativeLabelOf(id) {
      const value = isNativeLine(id) ? clean(id) : nativeLineValue(id);
      const cli = nativeLineCli(value);
      if (cli === 'opencode') {
        const list = aiApi.openCodeNativeProviders();
        const found = list.find(item => item.value === value);
        return found ? found.label.replace(/^OpenCode 原生 · /, '') : id;
      }
      if (cli) {
        const found = vendorNativeProvidersFor(cli).find(item => item.value === value);
        return found ? found.label : (cliName(cli) || cli);
      }
      return id;
    }

    function nativeLineAvailable(providerId) {
      const value = clean(providerId);
      const cli = nativeLineCli(value);
      if (cli === 'opencode') {
        return aiApi.openCodeNativeLineAvailable(value);
      }
      return !!cli && vendorNativeProvidersFor(cli).some(item => item.value === value);
    }

    // OpenCode 原生线路 id 会在配置改写时变（手写的 `opencodego` ↔ 内置
    // `opencode-go`）而模型不变；对齐规则由 chat-ai-config 统一提供。
    const resolveNativeLine = value => aiApi.resolveOpenCodeNativeLine(value);
    const rewriteNativeModel = (model, fromId, toId) => aiApi.rewriteOpenCodeNativeModel(model, fromId, toId);

    function rowLine(row) {
      if (isNativeLine(row.providerId)) return lineShape(row.providerId);
      const provider = providerById(row.cli, row.providerId);
      return provider ? lineShape(row.providerId, provider) : null;
    }

    function allProviders() {
      const out = [];
      // 每份目录都收一遍 `.providers`（`providersForCli(list, '')` 恒空 —— 空 CLI 不在
      // 任何 compatibleClis 里），跨信任判定要的就是这堆 provider 的 isOfficial。
      for (const list of catalogs.values()) {
        out.push(...((list && Array.isArray(list.providers)) ? list.providers : []));
      }
      const seen = new Set();
      return out.filter(item => {
        if (!item || seen.has(String(item.id))) return false;
        seen.add(String(item.id));
        return true;
      });
    }

    // ── 会话初始状态 ─────────────────────────────────────────────────────────
    function initialRows() {
      const selection = config.providerSelection;
      if (!selection || selection.mode !== 'auto') return [];
      return (selection.candidates || []).filter(Boolean).map(candidate => ({
        providerId: String(candidate.providerId || ''),
        cli: candidate.cli ? String(candidate.cli) : (nativeLineCli(candidate.providerId) || currentCli),
        model: candidate.model ? String(candidate.model) : '', ...controlApi.reasoningValues(candidate),
        customModel: '',
        autoModel: candidate.autoModel === true,
        tier: candidate.tier === 't1' ? 'simple' : candidate.tier === 't2' ? 'medium' : candidate.tier === 't3' ? 'complex' : 'medium',
        name: '',
        enabled: candidate.enabled !== false,
      }));
    }

    function initialPick() {
      const selection = config.providerSelection;
      if (!selection || selection.mode !== 'auto') return PICK_ORDER;
      if (selection.routing && (selection.routing.provider === 'smart' || selection.routing.tiering === INTELLIGENCE_TIERING)) {
        return PICK_SMART;
      }
      // 历史上配置了按难度/按价格但未手动标档位的会话，直接升级展示为智能切换
      if (selection.cliSwitch === 'routing') {
        const hasManualTiers = Array.isArray(selection.routing?.tiers) && selection.routing.tiers.length >= 2;
        return hasManualTiers ? PICK_DIFFICULTY : PICK_SMART;
      }
      return PICK_ORDER;
    }

    function initialTiering() {
      const selection = config.providerSelection;
      if (selection && selection.mode === 'auto' && selection.routing) {
        if (selection.routing.provider === 'smart' || selection.routing.tiering === INTELLIGENCE_TIERING) {
          return INTELLIGENCE_TIERING;
        }
        return selection.routing.tiering === 'price' ? INTELLIGENCE_TIERING : DEFAULT_TIERING;
      }
      return INTELLIGENCE_TIERING;
    }

    // ── 骨架 ────────────────────────────────────────────────────────────────
    const dialog = el(doc, 'dialog', 'air-config-dialog rc-dialog');
    const form = el(doc, 'form', 'air-config-form');
    const head = el(doc, 'header', 'air-config-head');
    const heading = el(doc, 'div');
    heading.append(
      el(doc, 'span', 'eyebrow', terminalDraft ? 'TERMINAL ROUTING' : 'TASK ROUTING'),
      el(doc, 'h2', null, tt('runConfigTitle', '运行配置')),
    );
    const close = el(doc, 'button', 'air-config-close', '×');
    close.type = 'button';
    close.setAttribute('aria-label', tt('runConfigClose', '关闭'));
    close.onclick = () => dialog.close();
    head.append(heading, close);
    form.append(head, el(doc, 'p', 'air-config-intro',
      draft
        ? tt('runConfigIntroDraft', '新任务用哪条线路跑：先挑 CLI，再挑线路和模型。')
        : tt('runConfigIntroTask', '这个任务用哪条线路跑：改完保存，下一轮生效。')));

    // 模式段
    const modeHost = el(doc, 'section', 'air-config-section rc-mode-host');
    const modeSeg = segment(doc, 'rc-modes', tt('runConfigModeLabel', '运行方式'));
    const fixedButton = segButton(doc, modeSeg, 'rc-mode-fixed', tt('runConfigModeFixed', '固定一条'));
    const autoButton = segButton(doc, modeSeg, 'rc-mode-auto', tt('runConfigModeAuto', '自动挑选'));
    modeHost.append(modeSeg);
    form.append(modeHost);

    // 固定一条
    const fixedSection = el(doc, 'section', 'air-config-section rc-fixed');
    const fixedHead = el(doc, 'div', 'air-config-section-head');
    fixedHead.append(el(doc, 'h3', null, 'CLI'), el(doc, 'p', null,
      draft ? tt('runConfigCliNoteDraft', '创建后生效') : tt('runConfigCliNote', '下一轮生效')));
    const cliGrid = el(doc, 'div', 'air-cli-grid');
    cliGrid.setAttribute('role', 'radiogroup');
    cliGrid.setAttribute('aria-label', 'CLI');
    const lineRow = el(doc, 'div', 'rc-two');
    const lineField = el(doc, 'label', 'rc-field rc-line-field');
    lineField.append(el(doc, 'span', null, tt('runConfigLineLabel', '线路')));
    const lineSelect = el(doc, 'select', 'rc-line');
    lineSelect.setAttribute('aria-label', tt('runConfigLineLabel', '线路'));
    const lineNote = el(doc, 'p', 'rc-note');
    lineField.append(lineSelect, lineNote);
    function manageButton() {
      const control = el(doc, 'button', 'rc-manage-providers', '找不到线路？添加 / 管理 Provider');
      control.type = 'button';
      control.onclick = async () => {
        await catalogApi.openManager();
        if (closed) return;
        catalogLoader.invalidate(); linePicker.invalidate();
        try {
          await loadCatalog(currentCli);
          if (closed || !dialog.open) return;
          providers = providersOf(currentCli);
          renderFixed(); renderSub(); renderPool(); renderFooter();
          if (linePicker.isOpen()) await linePicker.render();
        } catch (_) { error.textContent = '刷新线路失败，请重新打开配置后重试'; }
      };
      return control;
    }
    lineField.append(manageButton());
    const modelField = el(doc, 'label', 'rc-field rc-model-field');
    // 标题行带「刷新模型」：opencode 的模型 id 跟着上游走，面板再打开时列表可能
    // 还是上次缓存里的旧 id（含已被下架的）。这个按钮跳过服务端与浏览器两层缓存。
    const modelHead = el(doc, 'div', 'rc-field-head');
    const modelRefresh = el(doc, 'button', 'rc-model-refresh', tt('runConfigModelRefresh', '刷新模型'));
    modelRefresh.type = 'button';
    modelRefresh.title = tt('runConfigModelRefreshHint', '重新读取本机 CLI 的模型列表');
    show(modelRefresh, false);
    modelHead.append(el(doc, 'span', null, tt('runConfigModelLabel', '模型')), modelRefresh);
    modelField.append(modelHead);
    const modelSelect = el(doc, 'select', 'rc-model');
    modelSelect.setAttribute('aria-label', tt('runConfigModelLabel', '模型'));
    const modelCustom = el(doc, 'input', 'rc-model-custom');
    modelCustom.maxLength = 100;
    modelCustom.placeholder = tt('runConfigModelPlaceholder', '自定义模型…');
    // 目录很长（Command Code 94 个）时才出现的过滤框：只过滤下拉里的选项，
    // 不碰当前选中的值。
    const modelSearch = el(doc, 'input', 'rc-model-search');
    modelSearch.type = 'search';
    modelSearch.hidden = true;
    modelSearch.placeholder = tt('runConfigModelSearch', '搜索模型…');
    modelSearch.setAttribute('aria-label', tt('runConfigModelSearch', '搜索模型…'));
    const modelStatus = el(doc, 'span', 'rc-model-status');
    modelStatus.setAttribute('role', 'status');
    modelStatus.hidden = true;
    modelField.append(modelSearch, modelSelect, modelCustom, modelStatus);
    lineRow.append(lineField, modelField);
    const effortField = el(doc, 'div', 'rc-field rc-effort-field');
    effortField.append(el(doc, 'span', null, tt('runConfigEffortLabel', '推理强度')));
    const effortSeg = segment(doc, 'rc-efforts', tt('runConfigEffortLabel', '推理强度'));
    effortField.append(effortSeg);
    const fixedStatus = el(doc, 'p', 'air-config-status');
    fixedStatus.setAttribute('role', 'status');
    // 会话账户选择器（Command Code / OpenCode API Key + Antigravity HOME 隔离账号）归 run-config-controls.js 管理。
    const accounts = controls.createAccountSection({
      doc, el, option, show, tt, scope, request, isRemote: !!requestOverride, entry, config, fixedStatus,
      getCli: () => currentCli,
      getProvider: () => providerValue,
      isNativeLine, nativeLineId, providerless, cliLabel,
      onChanged: () => renderFooter(), onModelCatalog: () => { renderModel(); renderFooter(); },
      isAlive: () => dialog.isConnected,
    });
    const accountField = accounts.field;
    subagentSection = controls.createSubagentSection({
      doc, el, option, show, tt, scope, request, aiApi, catalogApi,
      draft, terminalDraft, config,
      getCurrentCli: () => currentCli,
      isAutoMode: () => mode === MODE_AUTO,
      getEffectiveAutoRows: () => effectiveAutoRows(),
      getPrimaryProviderId: () => primaryProviderId(),
      providersOf, allProviders, catalogs, catalogErrors, loadCatalog,
      modelState, limitSuffix, cliLabel, manageButton, isClosed: () => closed,
      clean, subagentFamily, subagentFamilyLabel, subagentFamilyCli,
      normalizeSubagentRoute, sameSubagentRoute, syncSummary, clearSummary,
      guideSeen, markGuideSeen,
    });
    const subSection = subagentSection.section;
    fixedSection.append(fixedHead, cliGrid, lineRow, accountField, effortField, preferences.workflow.label, fixedStatus);
    form.append(fixedSection);

    // 自动挑选
    const autoSection = el(doc, 'section', 'air-config-section rc-auto');
    const presetBar = el(doc, 'div', 'rc-preset-bar');
    const presetField = el(doc, 'label', 'rc-field rc-preset-field');
    presetField.append(el(doc, 'span', null, tt('runConfigPreset', '预设')));
    const presetSelect = el(doc, 'select', 'rc-preset');
    presetSelect.setAttribute('aria-label', tt('autoEditorPresetPlaceholder', '套用预设…'));
    presetField.append(presetSelect);
    const presetOpen = el(doc, 'button', 'rc-preset-open', tt('autoEditorPresetOpen', '存为预设'));
    presetOpen.type = 'button';
    const presetDelete = el(doc, 'button', 'rc-preset-delete', tt('autoEditorPresetDelete', '删除预设'));
    presetDelete.type = 'button';
    const presetForm = el(doc, 'div', 'rc-preset-form');
    const presetName = el(doc, 'input', 'rc-preset-name');
    presetName.type = 'text';
    presetName.maxLength = 40;
    presetName.placeholder = tt('runConfigPresetName', '预设名称');
    presetName.setAttribute('aria-label', tt('runConfigPresetName', '预设名称'));
    const presetSave = el(doc, 'button', 'rc-preset-save primary', tt('autoEditorPresetOpen', '存为预设'));
    presetSave.type = 'button';
    const presetCancel = el(doc, 'button', 'rc-preset-cancel', tt('runConfigCancel', '取消'));
    presetCancel.type = 'button';
    const presetStatus = el(doc, 'p', 'rc-preset-status');
    presetStatus.setAttribute('role', 'status');
    presetForm.append(presetName, presetSave, presetCancel);
    // 每个预设一枚带 ✕ 的小标签：删除不必先「套用」。套用会替换草稿，还可能因线路
    // 失效而被拒 —— 那样的预设就永远删不掉了。
    const presetChips = el(doc, 'div', 'rc-preset-chips');
    presetBar.append(presetField, presetOpen, presetDelete, presetForm, presetChips, presetStatus);
    show(presetForm, false);
    show(presetDelete, false);
    const pickHead = el(doc, 'div', 'air-config-section-head');
    pickHead.append(el(doc, 'h3', null, tt('runConfigPickHead', '怎么挑')), el(doc, 'p', null, tt('runConfigPickNote', '线路之间可以跨 CLI')));
    const pickList = el(doc, 'div', 'rc-radios');
    const orderRow = radio(doc, 'rc-pick-order', tt('runConfigPickOrder', '按顺序'), tt('runConfigPickOrderDetail', '一直用第 1 条；额度用完或报错才往下换'));
    const difficultyRow = radio(doc, 'rc-pick-smart', tt('runConfigPickSmart', '智能切换'), tt('runConfigPickSmartDetail', '由 AI 根据任务难度、模型能力、effort 表与当前额度，自动选择线路、模型与推理强度'));
    pickList.append(orderRow.node, difficultyRow.node);
    const jevHost = el(doc, 'div', 'rc-jev-host');
    const smartSection = controls.createSmartSection({
      doc, el, option, segment, segButton, show, tt, request, isAlive: () => !closed,
      onPreference: value => { smartPreference = value; renderAuto(); renderFooter(); },
      onEvaluator: value => { evaluator = value; renderAuto(); renderFooter(); },
      onReeval: value => { reevalIntervalMs = value; renderFooter(); },
      onCustomRules: value => { customRules = value; renderFooter(); },
      onPoolMode: value => {
        if (smartPoolMode === value) return;
        smartPoolMode = value;
        if (value === POOL_MODE_INCLUDE && !rows.length) rows = activeExcludeRows();
        renderAuto(); renderFooter();
      },
    });
    const tierRow = el(doc, 'div', 'rc-tier-row');
    tierRow.append(el(doc, 'span', null, tt('runConfigTierLabel', '档位')));
    const tierSeg = segment(doc, 'rc-tiers', tt('runConfigTierLabel', '档位'));
    const tierPrice = segButton(doc, tierSeg, 'rc-tier-price', tt('runConfigTierSmart', '智能水平表'), tt('runConfigTierSmartHint', '按智能表、任务难度与额度自动选'));
    const tierManual = segButton(doc, tierSeg, 'rc-tier-manual', tt('runConfigTierManual', '我自己标'), tt('runConfigTierManualHint', '每行标一个简单 / 中等 / 复杂'));
    tierRow.append(tierSeg);
    autoSection.append(presetBar, pickHead, pickList, smartSection.smartBox, jevHost, tierRow);

    const poolHead = el(doc, 'div', 'air-config-section-head');
    const poolTitle = el(doc, 'h3', null, tt('runConfigPoolHead', '线路池'));
    const poolNote = el(doc, 'p', null, tt('runConfigPoolNote', '拖动排序'));
    poolHead.append(poolTitle, poolNote);
    poolHead.append(manageButton());
    const smartExcludeHost = el(doc, 'div', 'rc-exclude-host');
    const smartExcludeControl = controls.createSmartExcludeList({
      host: smartExcludeHost, el, mark, tt,
      onToggle: key => {
        if (smartExcluded.has(key)) smartExcluded.delete(key);
        else smartExcluded.add(key);
        renderSmartExclude(); renderSub(); renderFooter();
      },
      onRestoreAll: () => {
        smartExcluded.clear();
        renderSmartExclude(); renderSub(); renderFooter();
      },
    });
    const poolList = el(doc, 'div', 'rc-pool');
    linePicker = controls.createLinePicker({
      doc, dialog, el, show, tt, mark, aiApi, catalogApi,
      vendorNativeSet: VENDOR_NATIVE_SET, vendorOnlyClis: VENDOR_ONLY_CLIS, vendorNativeProvidersFor,
      availableClis: () => availableClis(), loadCatalog, catalogErrors,
      getRows: () => rows, isSmartMode: () => isSmartMode(),
      isNativeLine, cliChoiceLabel, limitBadge, onAddRow: item => addRow(item), isClosed: () => closed,
    });
    const { addButton, pickerHost } = linePicker;
    const more = el(doc, 'details', 'rc-more');
    const moreSummary = el(doc, 'summary', null, tt('runConfigMore', '更多：最多试几条 / 保持当前线路'));
    const moreBody = el(doc, 'div', 'rc-more-body');
    const maxField = el(doc, 'label', 'rc-field');
    maxField.append(el(doc, 'span', null, tt('runConfigMaxAttempts', '最多试几条')));
    const maxSelect = el(doc, 'select', 'rc-max-attempts');
    maxField.append(maxSelect);
    const stickyLabel = el(doc, 'label', 'rc-check');
    const stickyBox = el(doc, 'input');
    stickyBox.type = 'checkbox';
    stickyLabel.append(stickyBox, el(doc, 'span', null, tt('runConfigSticky', '保持当前线路')));
    moreBody.append(maxField, stickyLabel);
    more.append(moreSummary, moreBody);
    autoSection.append(poolHead, smartSection.poolModeBar, smartExcludeHost, poolList, addButton, pickerHost, more);
    form.append(autoSection);
    // 子 agent 线路/模型是「固定一条」和「自动挑选」共用的一节 —— 两种模式下
    // 都只有这一处，摆在当前模式内容的下面（固定模式下 autoSection 是隐藏的，这
    // 块自然跟在固定段后面）。显示/隐藏由 renderSub 按主线路的 CLI 决定。
    if (!terminalDraft) {
      const subtasksBlock = doc.createElement('div');
      subtasksBlock.className = 'rc-subtasks-block';
      subtasksBlock.append(preferences.subtasks.label, preferences.subtasksHint);
      form.append(subtasksBlock);
    }
    form.append(subSection);

    const error = el(doc, 'p', 'air-config-error');
    error.setAttribute('role', 'alert');
    const foot = el(doc, 'footer', 'air-config-footer');
    const footCopy = el(doc, 'p', '');
    const actions = el(doc, 'div');
    const cancel = el(doc, 'button', null, tt('runConfigCancel', '取消'));
    cancel.type = 'button';
    cancel.onclick = () => dialog.close();
    const submit = el(doc, 'button', 'primary', draft ? tt('runConfigUse', '用这套配置') : tt('runConfigSave', '保存'));
    submit.type = 'submit';
    actions.append(cancel, submit);
    foot.append(footCopy, actions);
    form.append(error, foot);
    dialog.append(form);
    doc.body.append(dialog);
    dialog.showModal();
    // showModal 会把焦点丢给第一个可聚焦的后代 —— 也就是右上角的 ✕ —— 于是对话框
    // 一开就在那个叉上顶一圈蓝色焦点环。焦点收到对话框本身，叉要按 Tab 才到。
    dialog.tabIndex = -1;
    try { dialog.focus({ preventScroll: true }); } catch (_) { dialog.focus(); }
    dialog.onclose = () => {
      closed = true; ++epoch; requestOverride = null; catalogLoader.close();
      modelCatalogSync.stop();
      dialog.remove();
    };

    function radio(docRef, className, title, detail) {
      const node = el(docRef, 'div', `rc-radio ${className}`);
      node.dataset.value = className.replace('rc-pick-', '');
      const dot = el(docRef, 'span', 'rc-radio-dot');
      const copy = el(docRef, 'div');
      copy.append(el(docRef, 'b', null, title));
      if (detail) copy.append(el(docRef, 'span', 'rc-radio-detail', detail));
      node.append(dot, copy);
      return { node, set: on => node.classList.toggle('on', !!on) };
    }

    // ── 渲染：固定一条 ───────────────────────────────────────────────────────
    // 先折叠兼容别名并按用途筛选，再判断安装状态；退役 id 不再单列卡片。
    function availableClis() {
      const known = new Set(Array.isArray(clis) ? clis.map(String).map(canonicalChoiceCli) : []);
      const list = [...new Set([...AUTO_CLIS, config.cli, ...known].filter(Boolean).map(canonicalChoiceCli))].filter(offersIn);
      return list.map(cli => {
        if (cli === canonicalChoiceCli(config.cli) || known.has(cli) || (!terminalDraft && cli === chatChoiceCli(config.cli))) {
          return { cli, ok: true, reason: '' };
        }
        return { cli, ok: false, reason: tt('runConfigCliMissing', '未安装') };
      });
    }

    // The second line describes available routes, without exposing the engine.
    function cliCardCopy(cli) {
      if (providerless(cli)) return tt('runConfigCliOwnAccount', '使用 {name} 自己的账号', { name: cliLabel(cli) });
      const catalog = catalogs.get(cli);
      if (!catalog && !catalogErrors.has(cli)) return '…';
      if (catalogErrors.has(cli)) return tt('runConfigLoadFailedShort', '加载失败');
      const count = providersOf(cli).length + (cli === 'opencode' ? aiApi.openCodeNativeProviders().length : 0);
      return count ? tt('runConfigCliLineCount', '{n} 条', { n: count }) : tt('runConfigCliNoLines', '没有可用线路');
    }

    function renderCliCards() {
      cliGrid.replaceChildren(...availableClis().map(item => {
        const button = el(doc, 'button', 'air-cli-option rc-cli-card');
        button.type = 'button';
        button.dataset.cli = item.cli;
        button.setAttribute('role', 'radio');
        const selected = item.cli === (terminalDraft ? canonicalChoiceCli(currentCli) : chatChoiceCli(currentCli));
        button.setAttribute('aria-checked', String(selected));
        button.classList.toggle('selected', selected);
        button.classList.toggle('is-off', !item.ok);
        const copy = el(doc, 'span');
        const small = el(doc, 'small', null, item.ok ? cliCardCopy(item.cli) : item.reason);
        if (!item.ok) small.classList.add('rc-reason');
        copy.append(el(doc, 'strong', null, cliLabel(item.cli)), small);
        button.append(mark(doc, item.cli), copy);
        button.onclick = () => { if (item.ok && item.cli !== canonicalChoiceCli(currentCli) && !loading) selectCli(item.cli); };
        return button;
      }));
    }

    function lineItems(selected = providerValue) {
      const items = [];
      const list = providersOf(currentCli);
      const missing = missingBuiltinLine(currentCli, selected, list);
      if (missing) items.push(missing);
      const fallback = fixedDefaultLine(currentCli, list, catalogApi);
      if (!fallback.value && !loginBlocked(currentCli, '')) items.push(fallback);
      if (currentCli === 'opencode') {
        for (const nativeItem of aiApi.openCodeNativeProviders()) {
          items.push({ value: nativeItem.value, label: nativeItem.label.replace(/^OpenCode 原生 · /, '') + '（本机 OpenCode 登录）' });
        }
      }
      if (VENDOR_NATIVE_SET.has(currentCli)) {
        for (const { value, label } of vendorNativeProvidersFor(currentCli)) items.push({ value, label });
      }
      for (const provider of list) items.push({ value: provider.id, label: providerName(provider) });
      return items;
    }

    function renderModes() {
      fixedButton.classList.toggle("on", mode === MODE_FIXED);
      autoButton.classList.toggle("on", mode === MODE_AUTO);
      fixedButton.setAttribute("aria-checked", String(mode === MODE_FIXED));
      autoButton.setAttribute("aria-checked", String(mode === MODE_AUTO));
      show(fixedSection, mode === MODE_FIXED);
      show(autoSection, mode === MODE_AUTO);
    }
    function renderFixed() {
      renderCliCards();
      const own = providerless(currentCli);
      renderLineSelect();
      show(lineField, !own);
      // 自持账号的车道只是没有 MultiCC 线路池；模型仍从它自己的目录里挑
      // （buildModelChoices 的 qoder/codebuddy/dsh/gemini/grok/commandcode 分支），
      // 与 App 端 run_config_sheet 一致 —— 那边对自持车道也只藏线路、不藏模型。
      show(modelField, true);
      renderModel();
      renderSub();
      renderAccount();
    }

    function renderLineSelect() {
      if (providerless(currentCli)) {
        lineSelect.replaceChildren();
        lineNote.textContent = '';
        show(lineSelect, false);
        show(lineNote, false);
        providerValue = '';
        return;
      }
      const items = lineItems();
      if (!items.length) {
        lineSelect.replaceChildren();
        show(lineSelect, false);
        show(lineNote, true);
        lineNote.replaceChildren(
          catalogErrors.has(currentCli)
            ? tt('runConfigLoadFailed', '线路列表加载失败')
            : tt('runConfigNoLines', '没有可用线路'),
        );
        if (catalogErrors.has(currentCli)) {
          const retry = el(doc, 'button', 'rc-retry', tt('runConfigRetry', '重试'));
          retry.type = 'button';
          retry.onclick = () => { catalogErrors.delete(currentCli); boot(); };
          lineNote.append(' · ', retry);
        }
        providerValue = '';
        return;
      }
      if (pendingNative) {
        const resolved = resolveNativeLine(pendingNative);
        modelValue = rewriteNativeModel(modelValue, nativeLineId(pendingNative), nativeLineId(resolved));
        providerValue = resolved;
        pendingNative = '';
      }
      if (isNativeLine(providerValue)) {
        const resolved = resolveNativeLine(providerValue);
        modelValue = rewriteNativeModel(modelValue, nativeLineId(providerValue), nativeLineId(resolved));
        providerValue = resolved;
      }
      if (!items.some(item => item.value === providerValue)) providerValue = items[0].value;
      controls.syncOptions(lineSelect, items);
      lineSelect.value = providerValue;
      show(lineSelect, true);
      show(lineNote, false);
      lineNote.textContent = '';
    }

    const modelControl = controls.createModelPicker({
      select: modelSelect, custom: modelCustom, search: modelSearch, ai: aiApi,
      customLabel: () => tt('runConfigModelCustom', '自定义…'),
    });
    function fillModel(value, cli, preferred) {
      modelControl.update(value, cli, preferred, modelState(cli));
      renderEffort();
    }

    const modelCatalogSync = controls.createModelCatalogSync({
      scope, aiApi, catalogs, modelSelect, modelStatus,
      getState: () => ({ closed, open: dialog.open, epoch, currentCli, providerValue }),
      providerById, providerless, currentModelValue, fillModel,
      setModelValue: v => { modelValue = v; },
      renderFooter,
    });

    function renderModel() {
      show(modelRefresh, aiApi.REFRESHABLE_MODEL_CLIS.has(currentCli));
      fillModel(providerValue, currentCli, modelValue);
      modelValue = currentModelValue();
      modelCatalogSync.watchSelected();
      modelCatalogSync.warmRelay();
    }

    // The sub-task model keeps an explicit "leave it to the main line" as its
    function renderEffort() {
      const model = currentModelValue() || providerById(currentCli, providerValue)?.model;
      if (accounts.awaitingAgy(currentCli)) { show(effortField, false); return; }
      const options = accounts.effortOptions(aiApi, currentCli, model);
      show(effortField, !!options.length);
      preferences.workflow.label.hidden = canonicalChoiceCli(currentCli) !== 'claude' || providerById(currentCli, providerValue)?.cliRelay === true || !options.some(c => c.value === 'xhigh');
      effortValue = controls.renderEffortPicker(effortSeg, segButton, options, effortValue, aiApi.defaultEffort(currentCli),
        value => { effortValue = value; renderEffort(); renderFooter(); });
    }

    // ── 账户（Command Code / OpenCode / Antigravity）──────────────────────────
    function renderAccount() { accounts.render(); }
    function pickedAccount() { return accounts.picked(); }
    function accountTitle(account) { return accounts.title(account); }
    function accountPatch() { return accounts.patch(); }

    function isSmartMode() {
      return pick === PICK_SMART || (pick === PICK_DIFFICULTY && tiering === INTELLIGENCE_TIERING);
    }

    // Keep the smart-pool collector in sync with the line picker. OpenCode's
    // built-in accounts are not stored in the provider catalog, so they must
    // be exposed as native pool entries here as well.
    function nativePickerItems() {
      if (!aiApi || typeof aiApi.openCodeNativeProviders !== 'function') return [];
      return aiApi.openCodeNativeProviders().map(item => ({
        providerId: item.value,
        cli: 'opencode',
        model: '',
        label: String(item.label || item.value).replace(/^OpenCode 原生 · /, ''),
      }));
    }

    function primarySmartLines() {
      return controls.collectPrimarySmartLines({
        availableClis: availableClis(),
        nativePickerItems,
        vendorNativeSet: VENDOR_NATIVE_SET,
        vendorNativeProvidersFor,
        providersOf,
        cliChoiceLabel,
      });
    }

    function isSmartExcluded(item) {
      return smartExcluded.has(item.key) || smartExcluded.has(item.providerId);
    }

    function activeExcludeRows() {
      return primarySmartLines().filter(item => !isSmartExcluded(item)).map(item => ({
        providerId: item.providerId, cli: item.cli, model: '', customModel: '',
        autoModel: true, effort: 'auto', tier: 'medium', name: item.label, enabled: true,
      }));
    }

    function effectiveAutoRows() {
      return isSmartMode() && smartPoolMode === POOL_MODE_EXCLUDE ? activeExcludeRows() : rows;
    }

    function primaryProviderId() {
      if (mode === MODE_AUTO) {
        const list = effectiveAutoRows();
        return list.length ? list[0].providerId : '';
      }
      return providerValue;
    }

    // 子任务挂在「主线路」上：固定一条时是选中的 CLI，自动挑选时是池子里排第一
    function absorbCatalogDefaults(catalog) {
      loginPolicy = catalog;
      rows = rows.filter(row => !loginBlocked(row.cli, row.providerId));
      if (subagentSection) subagentSection.absorbDefaults(catalog);
    }

    function renderSub(force) { subagentSection.render(force); }

    // ── 渲染：自动挑选 ───────────────────────────────────────────────────────
    function renderSmartExclude() {
      const items = primarySmartLines().map(item => ({
        ...item,
        excluded: isSmartExcluded(item),
        badge: item.provider ? limitBadge(item.provider) : null,
      }));
      smartExcludeControl.update({ items, loading: warmingOtherClis });
    }

    function renderAuto() {
      const isSmart = isSmartMode();
      const isLegacyManual = pick === PICK_DIFFICULTY && tiering === DEFAULT_TIERING;
      const useExclude = isSmart && smartPoolMode === POOL_MODE_EXCLUDE;
      orderRow.set(pick === PICK_ORDER);
      difficultyRow.set(isSmart || isLegacyManual);
      orderRow.node.setAttribute('aria-checked', String(pick === PICK_ORDER));
      difficultyRow.node.setAttribute('aria-checked', String(isSmart || isLegacyManual));
      smartSection.sync({ visible: isSmart, preference: smartPreference, evaluator, reevalIntervalMs, poolMode: smartPoolMode, customRules });
      const useJev = isLegacyManual || (isSmart && evaluator === 'jev');
      const jevContainer = isSmart ? (smartSection.advancedBody || smartSection.smartBox) : autoSection;
      if (jevHost.parentNode !== jevContainer) jevContainer.insertBefore(jevHost, isSmart ? smartSection.reevalRow : tierRow);
      show(jevHost, useJev);
      show(tierRow, isLegacyManual);
      show(smartExcludeHost, useExclude);
      show(poolList, !useExclude);
      show(addButton, !useExclude);
      show(pickerHost, !useExclude && linePicker.isOpen());
      tierPrice.setAttribute('aria-checked', String(tiering !== DEFAULT_TIERING));
      tierManual.setAttribute('aria-checked', String(tiering === DEFAULT_TIERING));
      if (useJev && !jev) {
        jev = controls.createJevPanel(doc, {
          dom: catalogApi.dom, tt, editor: editorApi,
          initial: configuredRouting,
          routingKey: aiApi.routingKeyApi?.(requestOverride),
        });
        jevHost.append(jev.element);
      }
      poolNote.textContent = isSmart
        ? (useExclude
          ? tt('runConfigPoolNoteSmartExclude', '排除模式：默认使用全部原始线路，点击排除不用线路')
          : tt('runConfigPoolNoteSmartInclude', '手动指定：仅用下列原始线路，模型与强度由 AI 决定'))
        : tt('runConfigPoolNote', '拖动排序');
      renderPool();
      if (!useExclude && linePicker.isOpen()) linePicker.renderList();
    }

    function rowModelChoices(row) {
      const state = modelState(row.cli);
      let choices = aiApi.buildModelChoices(row.providerId, state);
      if (!Array.isArray(choices) || !choices.length) choices = ['', '__custom__'];
      return [...new Set(choices)];
    }

    function poolProjection(row) {
      const line = rowLine(row), native = isNativeLine(row.providerId);
      const cliValues = [...new Set([row.cli, ...availableClis().filter(item => item.ok)
        .map(item => !terminalDraft && item.cli === chatChoiceCli(row.cli) ? row.cli : item.cli)])].filter(Boolean);
      const clis = cliChoicesForLine(line, cliLabel, cliValues).map(choice => ({
        value: choice.cli, disabled: !choice.ok && choice.cli !== row.cli,
        label: choice.ok || choice.cli === row.cli
          ? native ? cliLabel(choice.cli) : cliChoiceLabel(choice.cli)
          : `${cliChoiceLabel(choice.cli)} · ${choice.short}`,
      }));
      const models = rowModelChoices(row).map(value => ({ value, label: value === '__custom__'
        ? tt('runConfigModelCustom', '自定义…') : aiApi.modelChoiceLabel(value, row.providerId, modelState(row.cli)) }));
      const isSmart = pick === PICK_SMART || (pick === PICK_DIFFICULTY && tiering === INTELLIGENCE_TIERING);
      if (isSmart || pick === PICK_DIFFICULTY) {
        models.unshift({
          value: AUTO_MODEL_VALUE,
          label: isSmart ? tt('runConfigAutoModelSmart', '自动（智能选）') : tt('runConfigAutoModel', '自动（Jev 挑）'),
        });
      }
      const tiers = pick === PICK_DIFFICULTY && tiering === DEFAULT_TIERING
        ? TIERS.map(value => ({ value, label: tierLabelOf(value) })) : [];
      if (tiers.length && !TIERS.includes(row.tier)) row.tier = 'medium';
      const efforts = accounts.effortOptions(aiApi, row.cli, row.model || providerById(row.cli, row.providerId)?.model)
        .filter(choice => choice.value).map(choice => ({ value: choice.value, label: controls.effortChoiceLabel(choice) }));
      if (!accounts.awaitingAgy(row.cli) && row.effort !== 'auto' && !efforts.some(choice => choice.value === row.effort)) row.effort = '';
      if (efforts.length) {
        if (isSmart) {
          efforts.unshift({ value: 'auto', label: tt('runConfigRowEffortAuto', '推理强度（智能自动）') });
        }
        efforts.unshift({ value: '', label: tt('runConfigRowEffortDefault', '推理强度（跟随会话）') });
      }
      const showWorkflow = canonicalChoiceCli(row.cli) === 'claude' && !providerById(row.cli, row.providerId)?.cliRelay && efforts.some(c => c.value === 'xhigh');
      if (!showWorkflow) row.claudeWorkflow = false;
      return { key: row, id: row.providerId, cli: row.cli, cliTitle: cliChoiceLabel(row.cli), clis, efforts, effort: row.effort, workflowEnabled: !!row.claudeWorkflow,
        showWorkflow, smartMinimal: isSmart,
        name: lineName(row), badge: native ? null : limitBadge(providerById(row.cli, row.providerId)),
        issue: rowIssue(row, line, cliLabel)?.reason || '', models, tiers, tier: row.tier,
        wanted: row.autoModel ? AUTO_MODEL_VALUE : row.model || '',
      };
    }

    const poolControl = controls.createPoolList({ host: poolList, el, mark, tt,
      onCli(row, cli) { row.cli = cli; row.claudeWorkflow = false; row.effort = ''; row.model = ''; row.autoModel = false; renderPool(); renderFooter(); },
      onModel(row, value) {
        row.autoModel = value === AUTO_MODEL_VALUE;
        row.model = row.autoModel || value === '__custom__' ? '' : value; poolControl.update(rows.map(poolProjection)); renderFooter();
      },
      onCustom(row, value) { row.model = value.trim(); poolControl.update(rows.map(poolProjection)); renderFooter(); },
      onWorkflow(row, value) { row.claudeWorkflow = value; renderFooter(); },
      onEffort(row, value) { row.effort = value; renderFooter(); },
      onTier(row, value) { row.tier = value; renderFooter(); },
      onRemove(row) { rows = rows.filter(item => item !== row); renderPool(); renderPickerList(); renderFooter(); },
      onMove(from, to) { rows = reorder(rows, rows.indexOf(from), rows.indexOf(to)); renderPool(); renderFooter(); },
    });

    function tierLabelOf(value) {
      return { simple: tt('runConfigTierSimple', '简单'), medium: tt('runConfigTierMedium', '中等'), complex: tt('runConfigTierComplex', '复杂') }[value] || value;
    }

    function renderPool() {
      if (isSmartMode() && smartPoolMode === POOL_MODE_EXCLUDE) renderSmartExclude();
      else poolControl.update(rows.map(poolProjection));
      renderMore();
      // 池子第一行就是 Auto 的主线路，子任务高级块跟着它走（换主/排序要重铺）。
      renderSub();
    }

    function renderMore() {
      // Not a user knob any more: the pool size is the attempt budget, so show
      // it and keep the control disabled instead of offering 2/3/4.
      maxAttempts = Math.max(MIN_ATTEMPTS, effectiveAutoRows().length);
      maxSelect.replaceChildren(option(doc, String(maxAttempts), `${maxAttempts} 条`));
      maxSelect.value = String(maxAttempts);
      maxSelect.disabled = true;
      stickyBox.checked = sticky;
      renderPresets();
    }

    // 「这份预设里有几条线路的供应商已经不见了」。目录没取到的车道不判（见
    // missingProviderLines），所以这里只是读缓存、不发请求 —— 渲染不能反过来
    // 触发加载（同 refreshPicker 的规矩），加载由 warmPresetCatalogs 在打开面板
    // 和预设同步回来之后做。
    function presetMissingCount(item) {
      if (isOfficialPreset(item) || item?.poolMode === POOL_MODE_EXCLUDE) return 0;
      return missingProviderLines(item && item.candidates, catalogs).length;
    }

    function presetMissingSuffix(count) {
      return count > 0
        ? tt('runConfigPresetMissingBadge', '（{count} 条线路已删除）', { count })
        : '';
    }

    function renderPresets() {
      activePresetId = controls.renderPresetBar({
        doc, el, option, show, tt, presets: readPresets(), activePresetId,
        presetSelect, presetDelete, presetChips,
        missingCount: presetMissingCount, missingSuffix: presetMissingSuffix,
        onApply: id => applyPreset(id), onDelete: id => deletePreset(id),
      });
    }

    // 预设里涉及的车道目录：打开面板 / 预设同步回来之后各补一次，补到就重画
    // 预设列表（失效标记需要目录）。加载本身有 pending 去重；renderPresets 不
    // 会回来调这里，所以不会转成「渲染 → 加载 → 渲染」的环。
    function warmPresetCatalogs() {
      const lanes = new Set();
      for (const preset of readPresets()) {
        for (const candidate of preset && Array.isArray(preset.candidates) ? preset.candidates : []) {
          if (!candidate) continue;
          const providerId = clean(candidate.providerId);
          const cli = clean(candidate.cli) || nativeLineCli(providerId);
          if (!cli || !providerId || isNativeLine(providerId)) continue;
          if (catalogs.has(cli) || catalogErrors.has(cli)) continue;
          lanes.add(cli);
        }
      }
      if (!lanes.size || closed) return;
      Promise.all([...lanes].map(cli => loadCatalog(cli).catch(() => null))).then(() => {
        if (!closed) renderPresets();
      });
    }

    function deletePreset(id) {
      const target = readPresets().find(item => item.id === id);
      if (!id || isOfficialPreset(target)) return;
      if (!scope().confirm(tt('runConfigPresetDeleteConfirm', '只删除本机预设，不会修改当前线路池。确定删除吗？'))) return;
      if (!writePresets(readPresetStore().filter(item => item.id !== id))) {
        presetStatus.textContent = tt('runConfigPresetStoreFailed', '预设未能保存到本机，请重试。'); return;
      }
      pushPresets();
      if (activePresetId === id) activePresetId = '';
      renderPresets();
      presetStatus.textContent = tt('autoEditorPresetDeleted', '预设已删除。');
    }

    function readPresets() {
      return mergeWithOfficialPresets(readPresetStore(), tt, officialOverride.read());
    }

    // 保存时把「这套池子来自哪份预设」写进 providerSelection.presetId：之后预设
    // 被改名/加删线路，或胶囊读到的是另一个设备写下的池子，名字仍能靠 id 找回来。
    function provenanceFor(selection) {
      return presetProvenance(selection, readPresets(), activePresetId);
    }

    function writePresets(list) {
      try {
        const storage = scope() && scope().localStorage;
        if (!storage) return false;
        const userOnly = (Array.isArray(list) ? list : []).filter(item => item && !isOfficialPreset(item));
        storage.setItem(PRESET_KEY, JSON.stringify(userOnly));
        // 服务端带回的官方条目已折入覆盖层：缓存下来，药丸和下次开面板直接可读。
        // 但旧服务端不认这个键，会把官方条目重建成内置模板；新服务端收到我们带上
        // 的覆盖层一定原样回显，所以「发了却没回」只能是旧服务端 —— 这时保住本机
        // 刚保存的规则。代价是别的设备上的「清空」传不过来（宁可多留不可丢）。
        const official = (Array.isArray(list) ? list : []).find(item => item && isOfficialPreset(item));
        const fromServer = official ? officialOverrideOf(official, tt) : null;
        if (official && (fromServer || !officialOverride.read())) officialOverride.write(fromServer);
        // An in-flight read must not restore an older name after an edit.
        presetCatalogVersion++;
        sharedPresets = null;
        presetCatalogFetchedAt = 0;
        return true;
      } catch (_) { return false; }
    }

    // 预设是跨端共享的：localStorage 只是缓存，服务端 /api/run-config/presets
    // 才是权威。打开面板时把本机条目 merge 上去并取回完整表；服务端不可用时
    // 本机预设照常可用。seq 防止迟到的 merge 响应覆盖用户刚保存的条目。
    let presetSyncSeq = 0;
    function syncPresets() {
      const seq = ++presetSyncSeq;
      request('/api/run-config/presets/merge', { presets: presetsPayload() }).then((result) => {
        if (closed || seq !== presetSyncSeq) return;
        const remote = Array.isArray(result && result.presets) ? result.presets : null;
        if (!remote || !writePresets(remote)) return;
        renderPresets();
        // 服务端那份可能带着本机没见过的预设/车道：目录补齐后重画标记。
        warmPresetCatalogs();
      }, () => { /* 老服务端/离线：退回本机缓存 */ });
    }

    function pushPresets() {
      ++presetSyncSeq;
      request('/api/run-config/presets', { presets: presetsPayload() }, 'PUT').then(
        () => { /* 服务端已归一化；本地缓存保持原样 */ },
        () => { /* 同步失败只是这台设备暂时不同步，不打断保存 */ },
      );
    }

    function showPresetForm(open) {
      show(presetForm, open);
      show(presetOpen, !open);
      if (open) presetName.focus();
    }

    // 保存 / 套用前先把涉及车道的目录取回来：目录没到就没法判断某条线路是不是
    // 已被删除。取失败就静默跳过（missingProviderLines 把「没有目录」当未知）。
    async function warmPoolCatalogs(list) {
      const lanes = new Set();
      for (const row of Array.isArray(list) ? list : []) {
        if (!row) continue;
        const providerId = clean(row.providerId);
        if (!providerId || isNativeLine(providerId)) continue;
        const cli = clean(row.cli);
        if (cli) lanes.add(cli);
      }
      await Promise.all([...lanes].map(cli => loadCatalog(cli).catch(() => null)));
    }

    function missingLinesText(list) {
      return list.map(item => item.label).join('、');
    }

    // 「全局智能」是官方预设，按定义就是机器级的：把草稿里属于它的那几项折成
    // 覆盖层存下来并推给服务端，之后每次套用它都带着这些设置，而不是又回到内置
    // 模板。全部回到内置默认时写一条只有 savedAt 的条目 —— 服务端据此清空覆盖层
    // （「body 里没有官方条目」另有含义：别动已存的）。
    function persistOfficialOverride() {
      officialOverride.write(officialOverride.draftOverride({
        smartPreference, evaluator, allowAutoEffort, preferMaxQuota, reevalIntervalMs,
        sticky: sticky !== false,
        customRules: evaluator !== 'local' ? customRules.trim() : '',
        excludedProviders: smartPoolMode === POOL_MODE_EXCLUDE ? [...smartExcluded] : [],
        ...controls.jevFieldsFromRouting(evaluator, jev ? jev.read() : configuredRouting),
      }));
      renderPresets();
      pushPresets();
    }

    let savingPreset = false;
    async function savePreset() {
      if (savingPreset) return;
      const draftRows = effectiveAutoRows();
      const built = buildAutoSelection({
        rows: draftRows, pick, tiering, smartPreference, evaluator, allowAutoEffort, preferMaxQuota, reevalIntervalMs, customRules,
        poolMode: isSmartMode() ? smartPoolMode : undefined,
        excludedProviders: isSmartMode() && smartPoolMode === POOL_MODE_EXCLUDE ? [...smartExcluded] : undefined,
        routing: jev ? jev.read() : null,
        providers: allProviders(), maxAttempts, sticky,
      });
      if (!built.ok) { presetStatus.textContent = built.error; return; }
      // 悬空供应商的池子存下去就是又一份坏预设：先把线路目录补齐，拒绝保存并
      // 一次列出所有被删的线路（原生线路不算，目录拿不到不算）。
      savingPreset = true;
      try {
        const pooled = draftRows.filter(row => row && row.enabled !== false);
        await warmPoolCatalogs(pooled);
        if (closed) return;
        const gone = missingProviderLines(pooled, catalogs);
        if (gone.length) {
          presetStatus.textContent = tt('runConfigPresetLinesGone',
            '这些线路已被删除：{lines}。先从列表里移除再存为预设。', { lines: missingLinesText(gone) });
          return;
        }
      } finally { savingPreset = false; }
      const name = presetName.value.trim();
      if (!name) { presetStatus.textContent = tt('runConfigPresetNameRequired', '请先填写预设名称。'); presetName.focus(); return; }
      if (officialPresets(tt).some(item => clean(item.name).toLowerCase() === name.toLowerCase())) {
        presetStatus.textContent = tt('runConfigPresetOfficialNoOverwrite', '官方预设不可覆盖，请换一个名称保存。');
        presetName.focus();
        return;
      }
      const current = readPresetStore();
      const existing = current.find(item => clean(item.name).toLowerCase() === name.toLowerCase());
      if (existing && !scope().confirm(tt('runConfigPresetOverwrite', '同名预设已存在。覆盖后无法恢复旧组合，确定覆盖吗？'))) return;
      const protocol = draftRows.map(row => protocolOf(rowLine(row))).find(Boolean) || 'anthropic';
      // 子任务设置（线路 id + 模型，不含任何密钥）跟池子一起存进预设；留空 = 跟随主线路。
      const subagent = collectSubagent();
      const entry = {
        id: existing?.id || `p${Date.now().toString(36)}${Math.random().toString(36).slice(2, 6)}`,
        name, protocol, pick, tiering, smartPreference, evaluator, allowAutoEffort, preferMaxQuota, reevalIntervalMs,
        ...(isSmartMode() && evaluator !== 'local' && customRules.trim() ? { customRules: customRules.trim() } : {}),
        ...(isSmartMode() ? { poolMode: smartPoolMode } : {}),
        ...(isSmartMode() && smartPoolMode === POOL_MODE_EXCLUDE && smartExcluded.size ? { excludedProviders: [...smartExcluded] } : {}),
        ...controls.jevFieldsFromRouting(evaluator, jev ? jev.read() : configuredRouting),
        maxAttempts: built.value.maxAttempts,
        sticky: sticky !== false, savedAt: Date.now(),
        candidates: built.value.candidates.map(candidate => ({
          providerId: candidate.providerId, cli: candidate.cli, model: candidate.model || null,
          ...(candidate.effort ? { effort: candidate.effort } : {}), ...(candidate.claudeWorkflow ? { claudeWorkflow: true } : {}),
          priority: candidate.priority, ...(candidate.tier ? { tier: candidate.tier } : {}),
          ...(candidate.autoModel ? { autoModel: true } : {}),
        })),
        ...(subagent ? { subagent } : {}),
      };
      // 与 auto-provider-editor 共用原有本机预设目录；不写 key、Jev 端点。
      const named = [entry, ...current.filter(item => !item.recent && item.id !== entry.id
        && clean(item.name).toLowerCase() !== name.toLowerCase())].slice(0, 20);
      if (!writePresets([...named, ...current.filter(item => item.recent)])) {
        presetStatus.textContent = tt('runConfigPresetStoreFailed', '预设未能保存到本机，请重试。');
        return;
      }
      pushPresets();
      activePresetId = entry.id;
      presetName.value = '';
      showPresetForm(false);
      renderPresets();
      presetStatus.textContent = tt('runConfigPresetSavedDraft', '已存为预设；当前会话还需点击底部“保存”才会生效。') + (built.note ? ` ${built.note}` : '');
    }

    function addRow(item) {
      const smart = isSmartMode();
      rows = [...rows, {
        providerId: item.providerId, cli: item.cli, model: smart ? '' : (item.model || ''), customModel: '',
        autoModel: smart, effort: smart ? 'auto' : '', tier: 'medium', name: item.label, enabled: true,
      }];
      renderPool();
      linePicker.renderList();
      renderFooter();
    }

    function defaultRows() {
      const list = providersOf(currentCli);
      const picks = list.filter(provider => !provider.builtinSource && provider.isOfficial !== true).slice(0, 2);
      return picks.map(provider => ({
        providerId: String(provider.id), cli: currentCli, model: provider.model || '', customModel: '',
        autoModel: false, tier: 'medium', name: provider.name || provider.id, enabled: true,
      }));
    }

    async function applyPreset(id) {
      const preset = readPresets().find(item => item.id === id);
      if (!preset) return;
      const official = isOfficialPreset(preset);
      const isExcludePreset = official || preset.poolMode === POOL_MODE_EXCLUDE;
      if (activePresetId && activePresetId !== id
        && !scope().confirm(tt('runConfigPresetReplaceDraft', '套用预设会替换当前未保存的线路池草稿；当前会话不会立即改变。确定套用吗？'))) {
        presetSelect.value = activePresetId;
        return;
      }
      const gone = [];
      let kept = [];
      if (!isExcludePreset) {
        const nextRows = (preset.candidates || []).map(candidate => ({
          providerId: String(candidate.providerId || ''),
          cli: candidate.cli || (nativeLineCli(candidate.providerId) || currentCli),
          model: candidate.model || '', ...controlApi.reasoningValues(candidate), customModel: '', autoModel: candidate.autoModel === true,
          tier: candidate.tier === 't2' ? 'medium' : candidate.tier === 't3' ? 'complex' : 'simple',
          name: '', enabled: true,
        }));
        const available = new Set(availableClis().filter(item => item.ok).map(item => item.cli));
        const seenGone = new Set();
        const skipRows = new Set();
        const addGone = (row, label) => {
          skipRows.add(row);
          const key = `${row.cli}\n${row.providerId || ''}`;
          if (seenGone.has(key)) return;
          seenGone.add(key);
          gone.push({ providerId: row.providerId, cli: row.cli, label });
        };
        const shortId = itemId => String(itemId || '').slice(0, 8);
        const wantedClis = new Set();
        for (const row of nextRows) {
          if (!available.has(canonicalChoiceCli(row.cli))) addGone(row, `${row.cli}（CLI）`);
          else if (!isNativeLine(row.providerId)) wantedClis.add(row.cli);
        }
        const unreadable = new Set();
        await Promise.all([...wantedClis].map(cli => loadCatalog(cli).catch(() => { unreadable.add(cli); })));
        if (closed) return;
        const missing = new Map(missingProviderLines(nextRows, catalogs)
          .map(entry => [`${entry.cli}\n${entry.providerId}`, entry.label]));
        for (const row of nextRows) {
          if (skipRows.has(row)) continue;
          if (isNativeLine(row.providerId)) {
            if (!nativeLineAvailable(row.providerId)) addGone(row, `${nativeLabelOf(row.providerId)}（${row.cli}）`);
            continue;
          }
          if (unreadable.has(row.cli)) { addGone(row, `${shortId(row.providerId)}（${row.cli}）`); continue; }
          const deleted = missing.get(`${row.cli}\n${row.providerId}`);
          if (deleted) { addGone(row, deleted); continue; }
          if (rowIssue(row, rowLine(row), cliLabel)) addGone(row, `${shortId(row.providerId)}（${row.cli}）`);
        }
        kept = nextRows.filter(row => !skipRows.has(row));
        if (!kept.length) {
          presetStatus.textContent = tt('runConfigPresetLinesUnavailable',
            '预设里的这些线路已不可用：{lines}。未套用。', { lines: missingLinesText(gone) });
          presetSelect.value = activePresetId;
          return;
        }
        rows = kept;
      }
      if (isExcludePreset) {
        pick = PICK_SMART;
        tiering = INTELLIGENCE_TIERING;
        smartPoolMode = POOL_MODE_EXCLUDE;
        smartExcluded = new Set(Array.isArray(preset.excludedProviders) ? preset.excludedProviders : []);
      } else {
        if (preset.pick === PICK_ORDER || preset.pick === PICK_SMART || preset.pick === PICK_DIFFICULTY) {
          pick = (preset.pick === PICK_DIFFICULTY && preset.tiering !== DEFAULT_TIERING) ? PICK_SMART : preset.pick;
        }
        if (preset.tiering === INTELLIGENCE_TIERING || preset.tiering === DEFAULT_TIERING || preset.tiering === PRICE_TIERING) {
          tiering = preset.tiering === PRICE_TIERING ? INTELLIGENCE_TIERING : preset.tiering;
        }
        smartPoolMode = POOL_MODE_INCLUDE;
        smartExcluded = new Set();
      }
      // 预设描述的是“自动挑选”整套配置。新任务默认仍在固定一条模式，
      // 只改 pick/tiering 会让智能切换区域继续隐藏，保存时也会走固定线路分支。
      mode = MODE_AUTO;
      if (SMART_PREFERENCES.includes(preset.smartPreference)) smartPreference = preset.smartPreference;
      evaluator = SMART_EVALUATORS.includes(preset.evaluator) ? preset.evaluator : DEFAULT_EVALUATOR;
      const presetJev = controls.routingFromPresetJev(preset);
      if (presetJev) { configuredRouting = presetJev; if (jev) { jev.element.remove(); jev = null; } }
      customRules = rulesPreference.initial(preset.customRules, { useLast: draft && official });
      if (preset.allowAutoEffort != null) allowAutoEffort = preset.allowAutoEffort !== false;
      if (preset.preferMaxQuota != null) preferMaxQuota = preset.preferMaxQuota !== false;
      if (preset.reevalIntervalMs != null && Number.isFinite(Number(preset.reevalIntervalMs))) {
        reevalIntervalMs = Math.max(0, Math.trunc(Number(preset.reevalIntervalMs)));
      }
      if (preset.maxAttempts) maxAttempts = Number(preset.maxAttempts);
      if (preset.sticky != null) sticky = preset.sticky !== false;
      subagentSection.applyPresetSubagent(preset.subagent && preset.subagent.model ? preset.subagent : null);
      activePresetId = id;
      renderModes();
      renderAuto();
      renderSub(true);
      renderFooter();
      // 官方预设带着本机保存过的设置时，「默认全部原始线路参与」就不准了。
      const officialSaved = official && !!(customRules.trim() || smartExcluded.size);
      presetStatus.textContent = official
        ? (officialSaved
          ? tt('runConfigPresetOfficialAppliedSaved',
            '已套用官方预设「全局智能」，含你保存过的自定义规则/排除线路。改完点底部“保存”会更新它，之后每次套用都带着。')
          : tt('runConfigPresetOfficialApplied', '已套用官方预设「全局智能」；默认全部原始线路参与，可按需排除后点击底部“保存”。'))
        : gone.length
          ? tt('runConfigPresetAppliedSkipped', '已套用 {count} 条有效线路，跳过已失效的：{lines}。检查后点击底部“保存”。',
            { count: kept.length, lines: missingLinesText(gone) })
          : tt('runConfigPresetAppliedDraft', '已套用草稿；检查线路后点击底部“保存”。');
    }

    // ── 页脚 / 忙闲 / 子任务 ────────────────────────────────────────────────
    function currentModelValue() {
      return modelSelect.value === '__custom__' ? modelCustom.value.trim() : modelSelect.value;
    }

    function renderFooter() {
      if (mode === MODE_FIXED) {
        const label = providerless(currentCli)
          ? ''
          : (lineItems().find(item => item.value === providerValue) || {}).label || '';
        const model = currentCli === 'agy' ? catalogApi.agyModelLabel(currentModelValue(), effortValue, catalogApi.agyAccountEfforts(accounts.draftPicks()?.agy)) : currentModelValue();
        const account = pickedAccount();
        footCopy.textContent = [cliLabel(currentCli), label, model, account && accountTitle(account)].filter(Boolean).join(' · ');
      } else {
        const active = effectiveAutoRows();
        const excludedCount = isSmartMode() && smartPoolMode === POOL_MODE_EXCLUDE ? smartExcluded.size : 0;
        const base = tt('runConfigSummaryAuto', '{n} 条线路 · 跨 {m} 个 CLI', {
          n: active.length,
          m: new Set(active.map(row => chatChoiceCli(row.cli))).size,
        });
        footCopy.textContent = excludedCount > 0 ? `${base} · 已排除 ${excludedCount} 条` : base;
      }
      // 主线路换了（模式切换不重铺子任务块时也走这里）：同步预览按新组合重问。
      subagentSection.queueSyncPreview();
    }

    function setBusy(value) {
      loading = value;
      submit.disabled = value;
      for (const button of cliGrid.querySelectorAll('button')) button.disabled = value;
    }

    function collectSubagent() { return subagentSection.collect(); }
    function subagentFollowsGlobal(route) { return subagentSection.followsGlobal(route); }
    function finishSubagentSync() { return subagentSection.finishSync({ dialog, error, submit }); }

    // ── 保存 ────────────────────────────────────────────────────────────────
    async function save() {
      // 上一次提交已经把任务/草稿保存好了，只剩同步失败：这一次只重试同步。
      if (subagentSection.hasSavedPending()) { await finishSubagentSync(); return; }
      if (mode === MODE_FIXED) {
        const missing = missingBuiltinLine(currentCli, providerValue, providersOf(currentCli));
        if (missing) throw new Error(missing.label);
        if (loginBlocked(currentCli, providerValue)) {
          throw new Error(tt('airProviderLoginUnavailable', '本机登录已禁用，请选择其他账号或线路。'));
        }
        const patch = buildFixedPatch({ cli: currentCli, providerId: providerValue,
          model: currentModelValue(), effort: effortValue });
        if (!patch.ok) throw new Error(patch.error);
        const subagent = collectSubagent();
        const providerName = (providersOf(currentCli).find(item => String(item.id) === String(patch.value.provider)) || {}).name || null;
        if (draft) {
          await onSaved({ cli: currentCli, provider: patch.value.provider, providerSelection: null,
            model: patch.value.model, effort: patch.value.effort, ...preferences.fields(!preferences.workflow.label.hidden), providerName, subagent,
            ...(subagentFollowsGlobal(subagent) ? { subagentInherited: true } : {}),
            ...(currentCli === 'agy' ? { agyAccountName: accounts.agyChipLabel() || null } : {}),
            cliAccounts: accounts.draftPicks() });
          await finishSubagentSync();
          return;
        }
        const base = `/api/sessions/${encodeURIComponent(entry.sessionId)}`;
        if (canonicalChoiceCli(currentCli) !== canonicalChoiceCli(config.cli)) await request(`${base}/switch-cli`, { cli: currentCli });
        // Provider and model form one choice. Splitting them lets a turn start
        // between saves, or lets an old model overwrite the new route's default.
        await request(base, {
          ...(!providerless(currentCli) ? { provider: patch.value.provider, providerSelection: null } : {}),
          model: patch.value.model, effort: patch.value.effort, ...preferences.fields(!preferences.workflow.label.hidden), subagent,
          // switch-cli 可能刚把目标家族的默认标成 inherited；这里跟同一份线路，
          // 明确带上标记，避免 PATCH 把它降成单独设置。
          ...(subagentFollowsGlobal(subagent) ? { subagentInherited: true } : {}),
          ...(accountPatch() ? { cliAccounts: accountPatch() } : {}),
        }, 'PATCH');
        await onSaved();
        await finishSubagentSync();
        return;
      }
      const draftRows = effectiveAutoRows();
      const built = buildAutoSelection({
        rows: draftRows, pick, tiering, smartPreference, evaluator, allowAutoEffort, preferMaxQuota, reevalIntervalMs, customRules,
        poolMode: isSmartMode() ? smartPoolMode : undefined,
        excludedProviders: isSmartMode() && smartPoolMode === POOL_MODE_EXCLUDE ? [...smartExcluded] : undefined,
        routing: jev ? jev.read() : null,
        providers: allProviders(), maxAttempts, sticky,
      });
      if (!built.ok) throw new Error(built.error);
      const selection = built.value;
      // 出处只影响胶囊文案；它进 providerSelection 之前先由服务端归一化保留。
      const presetId = provenanceFor(selection);
      if (presetId) selection.presetId = presetId;
      if (activePresetId === OFFICIAL_GLOBAL_SMART_PRESET_ID && isSmartMode()) {
        persistOfficialOverride();
      }
      const primary = selection.candidates[0];
      const agy = selection.candidates.some(row => row.cli === 'agy') && accounts.draftPicks()?.agy;
      const binding = agy ? { cliAccounts: { agy } } : {};
      // 子任务的高级设置和固定一条共用：留空 = 跟随主线路（resolveSubagent 会给 null）。
      const subagent = collectSubagent();
      if (draft) {
        await onSaved({ ...binding, cli: primary.cli, provider: primary.providerId, providerSelection: selection,
          model: primary.model || null, effort: null, ...preferences.fields(false), subagent,
          ...(subagentFollowsGlobal(subagent) ? { subagentInherited: true } : {}) });
        rulesPreference.remember(selection);
        await finishSubagentSync();
        if (built.note) presetStatus.textContent = built.note;
        return;
      }
      const base = `/api/sessions/${encodeURIComponent(entry.sessionId)}`;
      // 保存前按首条线路切换 CLI；弹窗中的选择尚未保存。
      if (canonicalChoiceCli(primary.cli) !== canonicalChoiceCli(config.cli)) {
        await request(`${base}/switch-cli`, { cli: primary.cli });
      }
      await request(base, { ...binding, provider: primary.providerId, providerSelection: selection, model: primary.model || null, ...preferences.fields(false), subagent,
        ...(subagentFollowsGlobal(subagent) ? { subagentInherited: true } : {}) }, 'PATCH');
      rulesPreference.remember(selection);
      await onSaved();
      await finishSubagentSync();
      if (built.note) presetStatus.textContent = built.note;
    }

    // ── 交互 ────────────────────────────────────────────────────────────────
    function warmNativeModels(cli, marker) {
      const rebuild = () => { if (marker === epoch) { renderFixed(); renderFooter(); } };
      if (cli === 'opencode') {
        if (!aiApi.openCodeNativeProviders().length) aiApi.refreshOpenCodeModels(rebuild);
      } else if (['claude', 'claude-exp', 'qoder', 'codebuddy', 'commandcode', 'grok', 'agy'].includes(cli)) {
        aiApi.refreshModelsForCli(cli, rebuild);
      }
    }

    function selectCli(cli) {
      subagentSection.markCliSwitched();
      modelCatalogSync.stop();
      currentCli = cli;
      providerValue = '';
      modelValue = '';
      error.textContent = '';
      setBusy(true);
      const current = ++epoch;
      // 模型缓存与线路目录互不依赖（自持车道甚至没有线路目录），先拉起来。
      warmNativeModels(cli, current);
      loadCatalog(cli).then(() => {
        if (current !== epoch) return;
        providers = providersOf(cli);
        setBusy(false);
        renderFixed();
        // 草稿或已有会话在对话框里换了 CLI（可能换了家族）：没动过子 agent 就按新家族的默认预填。
        if (subagentSection.seedDraft()) renderSub(true);
        renderFooter();
      }, () => {
        if (current !== epoch) return;
        providers = [];
        setBusy(false);
        renderFixed();
        renderFooter();
      });
    }

    fixedButton.onclick = () => {
      if (mode === MODE_FIXED) return;
      mode = MODE_FIXED;
      renderModes();
      renderFooter();
    };
    autoButton.onclick = () => {
      if (mode === MODE_AUTO) return;
      mode = MODE_AUTO;
      if (!rows.length) rows = defaultRows();
      renderModes();
      renderAuto();
      renderFooter();
    };
    orderRow.node.onclick = () => {
      if (pick === PICK_ORDER) return;
      pick = PICK_ORDER;
      // 按顺序没有智能模型/强度选择，折回线路默认。
      rows = rows.map(row => ({
        ...row,
        autoModel: false,
        model: row.autoModel ? '' : row.model,
        effort: row.effort === 'auto' ? '' : row.effort,
      }));
      renderAuto();
      renderFooter();
    };
    difficultyRow.node.onclick = () => {
      if (pick === PICK_SMART && tiering === INTELLIGENCE_TIERING) return;
      pick = PICK_SMART;
      tiering = INTELLIGENCE_TIERING;
      if (smartPoolMode !== POOL_MODE_EXCLUDE && smartPoolMode !== POOL_MODE_INCLUDE) {
        smartPoolMode = POOL_MODE_EXCLUDE;
      }
      renderAuto();
      renderFooter();
    };
    tierPrice.onclick = () => {
      pick = PICK_SMART;
      tiering = INTELLIGENCE_TIERING;
      renderAuto();
      renderFooter();
    };
    tierManual.onclick = () => {
      if (tiering === DEFAULT_TIERING) return;
      tiering = DEFAULT_TIERING;
      rows = rows.map((row, index) => ({ ...row, tier: row.tier || (index % 2 ? 'complex' : 'simple') }));
      renderAuto();
      renderFooter();
    };
    stickyBox.onchange = () => { sticky = stickyBox.checked; };
    presetSelect.onchange = () => {
      const id = presetSelect.value;
      if (id) applyPreset(id);
      else { activePresetId = ''; show(presetDelete, false); }
    };
    presetOpen.onclick = () => { presetStatus.textContent = ''; showPresetForm(true); };
    presetCancel.onclick = () => showPresetForm(false);
    presetSave.onclick = () => savePreset();
    // 输入法组字时按回车是「确认候选词」，不是提交：不拦的话敲一两个拼音就触发保存，
    // 名字没打完就走了校验/保存流程。
    presetName.onkeydown = event => {
      if (event.key !== 'Enter') return;
      event.preventDefault();
      if (event.isComposing || event.keyCode === 229) return;
      savePreset();
    };
    presetDelete.onclick = () => deletePreset(activePresetId);
    lineSelect.onchange = () => {
      providerValue = lineSelect.value;
      modelValue = '';
      renderModel();
      renderSub();
      renderAccount();
      renderFooter();
    };
    modelSelect.onchange = () => {
      modelValue = currentModelValue();
      show(modelCustom, modelSelect.value === '__custom__');
      if (modelSelect.value === '__custom__') modelCustom.focus();
      renderEffort();
      renderFooter();
    };
    modelCustom.oninput = () => { modelValue = currentModelValue(); renderEffort(); renderFooter(); };
    modelRefresh.onclick = async event => {
      if (event) { event.preventDefault(); event.stopPropagation(); }
      if (modelRefresh.disabled) return;
      const cliAtClick = currentCli;
      const providerAtClick = providerValue;
      const marker = epoch;
      modelRefresh.disabled = true;
      modelRefresh.textContent = tt('runConfigModelRefreshing', '刷新中…');
      let models = [];
      try {
        models = cliAtClick === 'agy' && accounts.agyCatalog ? await accounts.loadPinnedCatalog(true) : await aiApi.refreshModelsForCli(cliAtClick, null,
          { force: true, providerId: providerAtClick });
      } catch (_) { models = []; }
      if (!closed && dialog.open && marker === epoch && currentCli === cliAtClick && providerValue === providerAtClick) {
        let selected = currentModelValue();
        // 刷新后重新匹配 OpenCode 线路和模型前缀。
        if (cliAtClick === 'opencode') {
          const resolved = resolveNativeLine(providerValue);
          if (resolved !== providerValue) {
            selected = rewriteNativeModel(selected, nativeLineId(providerValue), nativeLineId(resolved));
            providerValue = resolved;
          }
          renderLineSelect();
        }
        // Codex 的账号目录缓存在 run-config 自己的 catalogs 里，force 拿到的新
        // 清单要先回填，fillModel 才画得出来（与 watchCodexModels 的回填一致）。
        if ((cliAtClick === 'codex' || cliAtClick === 'codex-exp') && models.length) {
          const catalog = catalogs.get(cliAtClick);
          if (catalog) {
            catalogs.set(cliAtClick, { ...catalog, providers: catalog.providers.map(item =>
              item.id === providerAtClick ? { ...item, modelOptions: models.map(model => model.model) } : item) });
            providers = providersOf(cliAtClick);
          }
        }
        fillModel(providerValue, currentCli, selected);
        modelValue = currentModelValue();
        modelStatus.textContent = models.length
          ? tt('runConfigModelRefreshed', '模型列表已刷新：{count} 个', { count: models.length })
          : tt('runConfigModelRefreshFailed', '刷新失败，请稍后重试');
        modelStatus.hidden = false;
        renderFooter();
      }
      modelRefresh.disabled = false;
      modelRefresh.textContent = tt('runConfigModelRefresh', '刷新模型');
    };
    form.onsubmit = async event => {
      event.preventDefault();
      if (loading) return;
      submit.disabled = true;
      error.textContent = '';
      try {
        await save();
      } catch (cause) {
        error.textContent = cause.message;
        submit.disabled = false;
      }
    };

    // ── 启动 ────────────────────────────────────────────────────────────────
    async function boot() {
      accounts.boot();
      setBusy(true);
      try { await loadCatalog(currentCli); } catch (_) { /* 渲染里会把失败说出来 */ }
      if (closed || !dialog.open) return;
      providers = providersOf(currentCli);
      let desired = clean(config.provider);
      const items = lineItems(desired);
      // provider 为空 + 模型是 `<id>/<model>`：这是 OpenCode 自己的线路（保存时就是这么
      // 写的）。原生线路表第一次打开时可能还没拉回来，先记下来，等它到了再切过去。
      const nativeFromModel = currentCli === 'opencode' && !desired ? String(config.model || '').split('/')[0] : '';
      if (nativeFromModel) {
        // 旧会话的模型前缀可能还是别名 id（opencodego/x → opencode-go/x）：
        // 按目录里的真实线路 id 改写，下拉才能直接选中它。
        pendingNative = resolveNativeLine(nativeLineValue(nativeFromModel));
        modelValue = rewriteNativeModel(modelValue, nativeFromModel, nativeLineId(pendingNative));
        desired = pendingNative;
      }
      if (!desired && !providerless(currentCli)) {
        desired = fixedDefaultLine(currentCli, providers, catalogApi).value;
      }
      providerValue = items.some(item => item.value === desired) ? desired : (items[0] ? items[0].value : '');
      effortValue = config.effort === 'ultracode' ? 'xhigh' : config.effort || null;
      setBusy(false);
      renderModes();
      renderFixed();
      syncPresets();
      // 草稿没带子 agent：这一族有默认就预填一次（用户动过下拉则不碰）。
      if (subagentSection.seedDraft()) renderSub(true);
      renderAuto();
      if (options && options.defaultPresetId && !config.providerSelection && !clean(config.provider) && !clean(config.model)) {
        await applyPreset(options.defaultPresetId);
        if (closed || !dialog.open) return;
      }
      // 预设列表的「N 条线路已删除」标记要对应车道的线路目录：补一轮再重画。
      warmPresetCatalogs();
      renderFooter();
      warmOtherClis();
      // 自持账号 CLI（qoder/codebuddy）与 OpenCode 原生线路的模型目录是异步缓存；
      // 第一次打开是冷的，拉回来之后重画一遍 —— 上面记下的 pendingNative 这时才认得出。
      warmNativeModels(currentCli, epoch);
    }

    async function warmOtherClis() {
      const wanted = new Set([...availableClis().filter(item => item.ok).map(item => item.cli),
        ...rows.map(row => row.cli)].filter(Boolean));
      warmingOtherClis = true;
      if (wanted.has('opencode') && !aiApi.openCodeNativeProviders().length) {
        aiApi.refreshOpenCodeModels(() => { if (!closed && dialog.open) { renderPool(); renderFooter(); } });
      }
      for (const cli of wanted) {
        if (cli === currentCli || catalogs.has(cli)) continue;
        const current = epoch;
        try { await loadCatalog(cli); } catch (_) { /* 计数位会显示加载失败 */ }
        if (closed || !dialog.open || current !== epoch) return;
        renderCliCards();
        // Stored pools may include another product or an older compatible ID.
        // Refresh those rows when their catalog arrives, clearing stale warnings.
        renderPool();
        renderFooter();
      }
      warmingOtherClis = false;
      if (!closed && dialog.open) { renderPool(); renderFooter(); }
    }

    if (config.providerSelection && config.providerSelection.mode === 'auto') {
      mode = MODE_AUTO;
      pick = initialPick();
      tiering = initialTiering();
      const rt = configuredRouting;
      if (rt && SMART_PREFERENCES.includes(rt.preference)) smartPreference = rt.preference;
      if (rt && SMART_EVALUATORS.includes(rt.evaluator)) evaluator = rt.evaluator;
      else if (rt?.gateway || rt?.endpoint || rt?.provider === 'jev') evaluator = 'jev';
      if (rt && rt.allowAutoEffort != null) allowAutoEffort = rt.allowAutoEffort !== false;
      if (rt && rt.reevalIntervalMs != null && Number.isFinite(Number(rt.reevalIntervalMs))) {
        reevalIntervalMs = Math.max(0, Math.trunc(Number(rt.reevalIntervalMs)));
      }
      if (rt && rt.poolMode === POOL_MODE_EXCLUDE) {
        smartPoolMode = POOL_MODE_EXCLUDE;
        smartExcluded = new Set(Array.isArray(rt.excludedProviders) ? rt.excludedProviders : []);
      } else if (pick === PICK_SMART && Array.isArray(config.providerSelection.candidates) && config.providerSelection.candidates.length >= 2) {
        smartPoolMode = POOL_MODE_INCLUDE;
      }
      preferMaxQuota = config.providerSelection.preferMaxQuota !== false;
      rows = initialRows();
      activePresetId = clean(config.providerSelection.presetId);
      maxAttempts = Number(config.providerSelection.maxAttempts) || MIN_ATTEMPTS;
      sticky = config.providerSelection.sticky !== false;
    }
    boot();
    return dialog;
  }

  return Object.freeze({
    AUTO_CLIS,
    AUTO_MODEL_VALUE,
    CLI_PROTOCOLS,
    CREDENTIAL_CLIS,
    DEFAULT_EVALUATOR,
    DEFAULT_REEVAL_INTERVAL_MS,
    DEFAULT_TIERING,
    INTELLIGENCE_TIERING,
    MAX_ATTEMPTS,
    MAX_POOL_CANDIDATES,
    MIN_ATTEMPTS,
    MODE_AUTO,
    MODE_FIXED,
    NATIVE_PREFIX,
    OFFICIAL_GLOBAL_SMART_PRESET_ID,
    PICK_DIFFICULTY,
    PICK_ORDER,
    PICK_SMART,
    POOL_MODE_EXCLUDE,
    POOL_MODE_INCLUDE,
    PRESET_KEY,
    PRICE_TIERING,
    SMART_EVALUATORS,
    SMART_PREFERENCES,
    SUBAGENT_GUIDE_KEY,
    TIERS,
    TIER_KEYS,
    buildAutoSelection,
    buildFixedPatch,
    clearSummary,
    cliChoicesForLine,
    missingBuiltinLine,
    fixedDefaultLine,
    cliLineVerdict,
    guideSeen,
    isNativeLine,
    isOfficialPreset,
    lineShape,
    markGuideSeen,
    missingProviderLines,
    nativeLineId,
    nativeLineValue,
    normalizeSubagentRoute,
    officialOverrideOf,
    officialPresets,
    openCodeRouteName,
    open,
    pillModel,
    pillText,
    presetProvenance,
    refreshPresetCatalog,
    protocolOf,
    reorder,
    rowIssue,
    sameSubagentRoute,
    smartRulesPreference,
    subagentDefaultFor,
    subagentFamily,
    subagentFamilyLabel,
    syncSummary,
  });
});

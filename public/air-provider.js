'use strict';

(function initAirProvider(root) {
  if (!root || !root.document) return;
  const document = root.document;
  const catalogApi = root.MultiCCProviderCatalog;
  // 内置官方供应商的名字是服务端数据（'Codex 官方'），展示时按身份翻译；编辑框里
  // 仍读原始 name，免得把英文写回记录。见 public/provider-catalog.js。
  const displayName = provider => (catalogApi && catalogApi.providerDisplayName
    ? catalogApi.providerDisplayName(provider) : (provider && provider.name) || '');
  const protocols = [
    ['all', t('airProviderFilterAll')],
    ['account', t('airProviderFilterAccount')],
    ['apikey', t('airProviderFilterApiKey')],
    ['virtual', t('airProviderFilterVirtual')],
    ['agy', t('airProviderFilterAgy')],
  ];
  const VIEW_MODE_KEY = 'multicc.providerViewMode.v1';
  // ── 模板（provider templates）────────────────────────────────────────────
  // 模板只预填表单（CLI / 协议 / Base URL / 模型 / 档位别名），永远不含 key。
  // 本地内置一份保证第一次打开就有内容；GitHub 上的
  // public/provider-presets.json 是同一份目录的独立可更新版本，拉下来按 id
  // 覆盖同名模板、追加新模板，本地独有的保留。远端目录是不可信输入，字段
  // 白名单化在 provider-catalog.js 的 normalizePresetCatalog 里做。
  const PRESET_CACHE_KEY = 'multicc.providerPresets.v1';
  const PRESET_REMOTE_URLS = Object.freeze([
    'https://raw.githubusercontent.com/lsjwzh/MultiCC/main/public/provider-presets.json',
    'https://cdn.jsdelivr.net/gh/lsjwzh/MultiCC@main/public/provider-presets.json',
  ]);
  const PRESET_REFRESH_MS = 24 * 60 * 60 * 1000;
  const PRESET_FETCH_TIMEOUT_MS = 6000;
  // 与 public/provider-presets.json 同步（同 version、同条目；test-provider-catalog 校验）。
  const BUNDLED_PRESET_VERSION = '2026-10-27';
  const LOCAL_PRESETS = [
    { id: 'claude-api', appType: 'claude', name: t('airProviderPresetClaudeApi'), nameKey: 'airProviderPresetClaudeApi', baseUrl: 'https://api.anthropic.com', model: '', apiFormat: 'anthropic' },
    { id: 'claude-glm', appType: 'claude', name: t('airProviderPresetGlm'), nameKey: 'airProviderPresetGlm', baseUrl: 'https://open.bigmodel.cn/api/anthropic', model: 'glm-5.3', models: ['glm-5.3', 'glm-5.2'], apiFormat: 'anthropic', aliasMap: { fable: { model: 'glm-5.3', name: 'GLM5.3' } } },
    { id: 'claude-deepseek', appType: 'claude', name: 'DeepSeek', baseUrl: 'https://api.deepseek.com/anthropic', model: 'deepseek-v4-pro', models: ['deepseek-v4-pro', 'deepseek-flash'], apiFormat: 'anthropic' },
    { id: 'claude-kimi', appType: 'claude', name: 'Kimi (Moonshot)', baseUrl: 'https://api.moonshot.cn/anthropic', model: 'kimi-k3.1-pro', models: ['kimi-k3.1-pro', 'kimi-k3', 'kimi-k2.7-code'], apiFormat: 'anthropic' },
    { id: 'claude-minimax', appType: 'claude', name: 'MiniMax', baseUrl: 'https://api.minimax.cn/anthropic', model: 'MiniMax-M3', models: ['MiniMax-M3', 'MiniMax-M3.1-Flash'], apiFormat: 'anthropic' },
    { id: 'claude-qwen', appType: 'claude', name: t('airProviderPresetQwen'), nameKey: 'airProviderPresetQwen', baseUrl: 'https://dashscope.aliyuncs.com/apps/anthropic', model: 'qwen3.7-plus', models: ['qwen3.7-plus', 'qwen3.7-max', 'qwen3.6-flash'], apiFormat: 'anthropic' },
    { id: 'claude-openrouter', appType: 'claude', name: 'OpenRouter', baseUrl: 'https://openrouter.ai/api', model: 'anthropic/claude-sonnet-5.5', models: ['anthropic/claude-sonnet-5.5', 'anthropic/claude-opus-5.5', 'anthropic/claude-haiku-5.5'], apiFormat: 'anthropic' },
    { id: 'codex-deepseek', appType: 'codex', name: 'DeepSeek', baseUrl: 'https://api.deepseek.com', model: 'deepseek-v4-pro', models: ['deepseek-v4-pro', 'deepseek-flash'], apiFormat: 'openai_responses' },
    { id: 'codex-glm', appType: 'codex', name: t('airProviderPresetGlm'), nameKey: 'airProviderPresetGlm', baseUrl: 'https://open.bigmodel.cn/api/v1', model: 'glm-5.3', models: ['glm-5.3', 'glm-5.2'], apiFormat: 'openai_responses' },
    { id: 'codex-kimi', appType: 'codex', name: 'Kimi (Moonshot)', baseUrl: 'https://api.moonshot.cn/v1', model: 'kimi-k3.1-pro', models: ['kimi-k3.1-pro', 'kimi-k3', 'kimi-k2.7-code'], apiFormat: 'openai_responses' },
    { id: 'codex-qwen', appType: 'codex', name: t('airProviderPresetQwen'), nameKey: 'airProviderPresetQwen', baseUrl: 'https://dashscope.aliyuncs.com/compatible-mode/v1', model: 'qwen3.7-plus', models: ['qwen3.7-plus', 'qwen3.7-max', 'qwen3.6-flash'], apiFormat: 'openai_responses' },
    { id: 'codex-xf-maas', appType: 'codex', name: t('airProviderPresetXfMaas'), nameKey: 'airProviderPresetXfMaas', baseUrl: 'https://maas-coding-api.cn-huabei-1.xf-yun.com/v1', model: 'xopglm52', apiFormat: 'openai_responses' },
  ];
  const localPresetCatalog = presetCatalogOf({ version: BUNDLED_PRESET_VERSION, presets: LOCAL_PRESETS });
  let presetCatalog = localPresetCatalog;
  let presetSource = 'local';
  let presetSyncedAt = 0;
  let presetStatusNote = '';
  let presetRefreshInFlight = null;
  let presetLastAttemptAt = 0;
  let context = null;
  let data = null;
  // 余量走势（GET /api/providers/limit-history，Map<appType:id, entry>）。
  // 它是可选增强：接口不可用时保持 null，卡片照常渲染，只是不画曲线。
  let trend = null;
  // 「同步到本地终端」：GET /api/providers/local-cli 的结果，用来在卡片上标出
  // 终端当前在用的线路；接口不可用（旧服务端）时保持 null，卡片照常渲染。
  let localCli = null;
  let activeProtocol = 'all';
  let activeScene = 'accounts';
  let viewMode = (() => {
    try {
      return root.localStorage?.getItem(VIEW_MODE_KEY) === 'expert' ? 'expert' : 'simple';
    } catch (_) { return 'simple'; }
  })();
  const isExpertView = () => viewMode === 'expert';
  // 「全局智能」（official:global-smart）预设状态：来自 GET /api/run-config/presets，
  // 与 Provider 选择窗口共用 run-config-controls.js 的智能切换/JEV/排除控件与覆盖层契约。
  const OFFICIAL_GLOBAL_SMART_ID = 'official:global-smart';
  const GLOBAL_SMART_DEFAULT_REEVAL_MS = 24 * 60 * 60 * 1000;
  const GLOBAL_SMART_EVALUATORS = Object.freeze(['aux', 'jev', 'local']);
  const GLOBAL_SMART_JEV_GATEWAYS = Object.freeze(['vercel', 'openrouter', 'typesafe', 'custom']);
  const GLOBAL_SMART_VENDOR_NATIVE_CLIS = Object.freeze(['qoder', 'codebuddy', 'pi', 'commandcode', 'dsh', 'grok', 'agy']);
  const GLOBAL_SMART_VENDOR_NATIVE_SET = new Set(GLOBAL_SMART_VENDOR_NATIVE_CLIS);
  let globalSmartConfig = defaultGlobalSmart();
  let cachedUserPresets = [];
  let smartAvailableClis = null;
  let smartLoadingClis = false;
  let smartDialogCtrl = null;
  // 官方账号的「专用出口」来自这个插件里的身份（每个身份一套隔离的代理出口）。
  const EGRESS_PLUGIN_ID = 'chrome-proxy-launcher';
  // 每次打开编辑框都自增：异步拉回来的身份清单只能填进「当前这一次」打开的框，
  // 否则快速连点两条线路时会拿 A 的清单覆盖 B 的下拉。
  let egressLoadToken = 0;
  const requestedConnection = (() => {
    try {
      const value = new URLSearchParams(root.location?.search || '').get('providerConnection') || '';
      return ['device', 'native'].includes(value) ? value : '';
    } catch (_) { return ''; }
  })();
  let pendingConnection = requestedConnection;
  let moreMenuCloserBound = false;
  const latency = new Map();
  const resetCardResults = new Map();
  const el = id => document.getElementById(id);
  const make = (tag, text, className) => {
    const node = document.createElement(tag);
    if (text != null) node.textContent = text;
    if (className) node.className = className;
    return node;
  };
  const button = (text, handler, className = '') => {
    const node = make('button', text, className);
    node.type = 'button';
    node.onclick = handler;
    return node;
  };
  const protocolName = value => ({ anthropic: 'Anthropic Messages', openai_responses: 'OpenAI Responses' }[value] || value);
  // CLI 展示名走共享 CLI 目录（权威表：服务端 src/cli/cli-capability.js）。这里原本
  // 只列了 claude/codex/opencode/zcode 四个，其余 CLI（含 kimi、旧 claude-exp id）在线路上
  // 只能显示内部 id。
  const cliName = value => (catalogApi && catalogApi.cliDisplayName ? catalogApi.cliDisplayName(value) : value);

  function presetCatalogOf(value) {
    if (catalogApi && typeof catalogApi.normalizePresetCatalog === 'function') {
      return catalogApi.normalizePresetCatalog(value);
    }
    return value && Array.isArray(value.presets) ? value : null;
  }

  function presetList() {
    return presetCatalog && Array.isArray(presetCatalog.presets) ? presetCatalog.presets : [];
  }

  function presetById(id) {
    return presetList().find(preset => preset.id === id) || null;
  }

  function presetLabel(preset) {
    if (!preset) return '';
    if (preset.nameKey && typeof root.t === 'function') {
      const localized = root.t(preset.nameKey);
      if (localized && localized !== preset.nameKey) return localized;
    }
    return preset.name || preset.id;
  }

  // 下拉每次从目录重建：远端模板可能新增/改写了条目，硬编码的 option 列表
  // 只会在下一次发版前一直显示旧名字。当前选中项如果还在就保留。
  function renderPresetOptions() {
    const form = el('air-provider-form');
    const select = form && form.elements.preset;
    if (!select) return;
    const current = select.value;
    const custom = make('option', t('airProviderPresetCustom'));
    custom.value = '';
    const groups = new Map();
    for (const preset of presetList()) {
      if (!groups.has(preset.appType)) groups.set(preset.appType, []);
      groups.get(preset.appType).push(preset);
    }
    const options = [custom];
    for (const appType of ['claude', 'codex']) {
      const list = groups.get(appType) || [];
      if (!list.length) continue;
      const group = document.createElement('optgroup');
      group.label = t(appType === 'claude' ? 'airProviderPresetGroupClaude' : 'airProviderPresetGroupCodex');
      for (const preset of list) {
        const option = make('option', presetLabel(preset));
        option.value = preset.id;
        group.append(option);
      }
      options.push(group);
    }
    select.replaceChildren(...options);
    select.value = presetById(current) ? current : '';
  }

  function renderPresetStatus() {
    const node = el('air-provider-preset-status');
    if (!node) return;
    const base = presetSource === 'github'
      ? t('airProviderPresetSourceGithub', { time: new Date(presetSyncedAt).toLocaleString() })
      : t('airProviderPresetSourceLocal', { count: presetList().length });
    node.textContent = presetStatusNote ? `${base} · ${presetStatusNote}` : base;
  }

  function readPresetCache() {
    try {
      const raw = root.localStorage ? root.localStorage.getItem(PRESET_CACHE_KEY) : null;
      if (!raw) return null;
      const parsed = JSON.parse(raw);
      const catalog = presetCatalogOf(parsed && parsed.catalog);
      if (!catalog) return null;
      return { catalog, fetchedAt: Number(parsed.fetchedAt) || 0 };
    } catch (_) { return null; }
  }

  function writePresetCache(catalog, fetchedAt) {
    try {
      if (root.localStorage) {
        root.localStorage.setItem(PRESET_CACHE_KEY, JSON.stringify({ fetchedAt, catalog }));
      }
    } catch (_) { /* the cache is best-effort; the dialog still works without it */ }
  }

  function applyRemoteCatalog(catalog, fetchedAt) {
    const merged = catalogApi && typeof catalogApi.mergePresetCatalogs === 'function'
      ? catalogApi.mergePresetCatalogs(localPresetCatalog, catalog)
      : catalog;
    presetCatalog = merged || catalog || localPresetCatalog;
    presetSource = 'github';
    presetSyncedAt = fetchedAt;
    presetStatusNote = '';
    renderPresetOptions();
    renderPresetStatus();
  }

  function refreshPresets(manual) {
    if (presetRefreshInFlight) return presetRefreshInFlight;
    const fetchFn = typeof root.fetch === 'function' ? root.fetch.bind(root) : null;
    if (!fetchFn) return Promise.resolve(false);
    const button = el('air-provider-preset-refresh');
    if (button) button.disabled = true;
    if (manual) {
      presetStatusNote = '';
      const node = el('air-provider-preset-status');
      if (node) node.textContent = t('airProviderPresetRefreshing');
    }
    presetRefreshInFlight = (async () => {
      for (const url of PRESET_REMOTE_URLS) {
        const controller = typeof root.AbortController === 'function' ? new root.AbortController() : null;
        const timer = controller ? root.setTimeout(() => controller.abort(), PRESET_FETCH_TIMEOUT_MS) : null;
        try {
          const response = await fetchFn(`${url}?ts=${Date.now()}`, {
            cache: 'no-store',
            headers: { accept: 'application/json' },
            ...(controller ? { signal: controller.signal } : {}),
          });
          if (!response || !response.ok) continue;
          const catalog = presetCatalogOf(await response.json());
          if (!catalog) continue;
          const fetchedAt = Date.now();
          writePresetCache(catalog, fetchedAt);
          applyRemoteCatalog(catalog, fetchedAt);
          if (manual && context && typeof context.notice === 'function') {
            context.notice(t('airProviderPresetRefreshDone', { count: presetList().length }));
          }
          return true;
        } catch (_) { /* mirror unreachable: try the next one */ }
        finally { if (timer) root.clearTimeout(timer); }
      }
      presetStatusNote = t('airProviderPresetRefreshFailed');
      renderPresetStatus();
      return false;
    })().finally(() => {
      presetRefreshInFlight = null;
      const node = el('air-provider-preset-refresh');
      if (node) node.disabled = false;
    });
    return presetRefreshInFlight;
  }

  // 「自己连 GitHub 更新」：打开对话框时如果本地缓存已超过一天就静默拉一次。
  // 失败不影响任何操作 —— 继续用上一次成功拉到的目录，或内置的那份。
  function maybeRefreshPresets() {
    const now = Date.now();
    const cached = readPresetCache();
    if (cached && now - cached.fetchedAt < PRESET_REFRESH_MS) return;
    // Offline / blocked mirror: don't retry on every dialog open.
    if (now - presetLastAttemptAt < 60 * 60 * 1000) return;
    presetLastAttemptAt = now;
    void refreshPresets(false);
  }

  const cachedPresets = readPresetCache();
  if (cachedPresets) applyRemoteCatalog(cachedPresets.catalog, cachedPresets.fetchedAt);

  function setDialogView(view, highlightImport = false) {
    const hub = el('air-provider-create-choice');
    const apiFields = el('air-provider-api-fields');
    const nativeFields = el('air-provider-native-fields');
    const backBar = el('air-provider-hub-back');
    const intro = el('air-provider-dialog-intro');
    const isEditing = !!el('air-provider-form')?.elements?.providerId?.value;
    if (hub) hub.hidden = view !== 'hub';
    if (apiFields) apiFields.hidden = view !== 'api';
    if (nativeFields) nativeFields.hidden = view !== 'native';
    if (backBar) backBar.hidden = view === 'hub' || isEditing;
    if (intro) intro.hidden = isEditing || view === 'native';
    const importCard = el('air-provider-hub-import');
    if (importCard) importCard.classList.toggle('is-highlighted', view === 'hub' && !!highlightImport);
    if (view === 'native' && nativeFields) {
      root.MultiCCAirProviderAdvanced?.renderNative(nativeFields, context);
    }
  }

  function syncHubAvailability() {
    const agyBtn = document.querySelector('[data-provider-account="agy"]');
    if (agyBtn) agyBtn.hidden = !agyState;
    const importBtn = el('air-provider-import');
    if (importBtn && data) {
      importBtn.disabled = !data.ccSwitchStatus.available;
      importBtn.title = data.ccSwitchStatus.available ? t('airProviderImportTitle') : (data.ccSwitchStatus.message || t('airProviderImportUnavailable'));
    }
  }

  function ensureDialog() {
    if (el('air-provider-dialog')) return el('air-provider-dialog');
    const dialog = make('dialog', null, 'provider-dialog service-dialog');
    dialog.id = 'air-provider-dialog';
    dialog.innerHTML = `
      <form id="air-provider-form">
        <div class="section-heading"><div><span class="eyebrow">${t('airAdminPanelProvider')}</span><h2 id="air-provider-form-title">${t('airProviderFormTitleNew')}</h2></div><button type="button" id="air-provider-close" aria-label="${t('airProviderClose')}">×</button></div>
        <p id="air-provider-dialog-intro" class="air-provider-dialog-intro">${t('airProviderFormIntro')}</p>
        <div id="air-provider-hub-back" class="air-hub-back-bar" hidden><button type="button" class="air-hub-back-btn" id="air-provider-hub-back-btn">${t('airProviderHubBack')}</button></div>
        <div id="air-provider-create-choice" class="air-provider-hub">
          <div class="air-hub-tier">
            <span class="air-hub-tier-label">${t('airProviderHubPrimaryGroup')}</span>
            <div class="air-hub-grid">
              <section class="air-hub-card">
                <div class="air-hub-card-head">
                  <span class="air-hub-icon account" aria-hidden="true">◎</span>
                  <div class="air-hub-card-copy"><strong>${t('airProviderAddAccount')}</strong><span>${t('airProviderAddAccountDesc')}</span></div>
                </div>
                <div class="air-hub-actions">
                  <button type="button" data-provider-account="claude">Claude</button>
                  <button type="button" data-provider-account="codex">Codex</button>
                  <button type="button" data-provider-account="agy" hidden>${t('airProviderProtocolAgy')}</button>
                </div>
              </section>
              <section class="air-hub-card">
                <div class="air-hub-card-head">
                  <span class="air-hub-icon" aria-hidden="true">⌘</span>
                  <div class="air-hub-card-copy"><strong>${t('airProviderAddByKey')}</strong><span>${t('airProviderAddByKeyDesc')}</span></div>
                </div>
                <div class="air-hub-actions">
                  <button type="button" data-provider-key="claude">Claude · Anthropic</button>
                  <button type="button" data-provider-key="codex">Codex · OpenAI</button>
                </div>
              </section>
            </div>
          </div>
          <div class="air-hub-tier">
            <div class="air-hub-tier-head">
              <span class="air-hub-tier-label">${t('airProviderHubImportGroup')}</span>
              <button type="button" class="air-hub-tier-link" data-provider-share-records>${t('airProviderShareRecordsBtn')} ↗</button>
            </div>
            <div class="air-hub-grid">
              <section class="air-hub-card" id="air-provider-hub-import">
                <div class="air-hub-card-head">
                  <span class="air-hub-icon import" aria-hidden="true">⇄</span>
                  <div class="air-hub-card-copy"><strong>${t('airProviderImportCardTitle')}</strong><span>${t('airProviderImportCardDesc')}</span></div>
                </div>
                <div class="air-hub-actions">
                  <button type="button" data-provider-import-code>${t('airProviderImportShareCode')}</button>
                  <button type="button" id="air-provider-import">${t('airProviderImportFromCcSwitch')}</button>
                </div>
              </section>
              <section class="air-hub-card">
                <div class="air-hub-card-head">
                  <span class="air-hub-icon virtual" aria-hidden="true">❖</span>
                  <div class="air-hub-card-copy"><strong>${t('airProviderVirtual')}</strong><span>${t('airProviderVirtualDesc')}</span></div>
                </div>
                <div class="air-hub-actions">
                  <button type="button" data-provider-virtual>${t('airProviderVirtualCreate')}</button>
                </div>
              </section>
            </div>
          </div>
          <div class="air-hub-tier">
            <span class="air-hub-tier-label">${t('airProviderHubOtherGroup')}</span>
            <div class="air-hub-strip">
              <div class="air-hub-strip-copy">
                <span class="air-hub-icon native" aria-hidden="true">›_</span>
                <div class="air-hub-card-copy"><strong>${t('airProviderHubNativeTitle')}</strong><span>${t('airProviderHubNativeDesc')}</span></div>
              </div>
              <button type="button" data-provider-native>${t('airProviderHubNativeOpen')}</button>
            </div>
          </div>
        </div>
        <div id="air-provider-api-fields">
        <p id="air-provider-official-hint" class="air-migration-note" hidden>${t('airProviderOfficialLockedHint')}</p>
        <input type="hidden" name="providerId">
        <label>${t('airProviderPresetLabel')}<select name="preset"><option value="">${t('airProviderPresetCustom')}</option></select></label>
        <div id="air-provider-preset-sync" class="air-provider-preset-sync">
          <span id="air-provider-preset-status"></span>
          <button type="button" id="air-provider-preset-refresh">${t('airProviderPresetRefresh')}</button>
        </div>
        <div class="form-row"><label>CLI<select name="appType"><option value="claude">Claude</option><option value="codex">Codex</option></select></label><label>${t('airProviderUpstreamProtocol')}<select name="apiFormat" disabled><option value="anthropic">Anthropic Messages</option><option value="openai_responses">OpenAI Responses</option></select></label></div>
        <p id="air-provider-protocol-hint" class="air-provider-protocol-hint"></p>
        <label>${t('airProviderName')}<input name="name" required maxlength="240" placeholder="${t('airProviderNamePlaceholder')}"></label>
        <label>Base URL<input name="baseUrl" maxlength="2048" placeholder="${t('airProviderBaseUrlPlaceholder')}"></label>
        <label>API Key<input name="authToken" type="password" maxlength="4096" autocomplete="off" placeholder="${t('airProviderTokenPlaceholder')}"></label>
        <label>${t('airProviderDefaultModel')}<input name="model" maxlength="240" placeholder="${t('airProviderModelPlaceholder')}"></label>
        <label>${t('airProviderOptionalModels')}<textarea name="models" rows="3" placeholder="${t('airProviderModelsPlaceholder')}"></textarea></label>
        <label id="air-provider-cli-relay" style="display:flex;align-items:flex-start;gap:10px;padding:10px 12px;border:1px solid var(--line,rgba(148,163,184,.24));border-radius:10px;cursor:pointer" hidden><input type="checkbox" name="cliRelay" style="width:auto;margin-top:3px"><span><strong style="display:block">${t('airProviderCliRelayTitle')}</strong><small style="display:block;opacity:.78;line-height:1.45">${t('airProviderCliRelayHint')}</small></span></label>
        <details id="air-provider-aliases"><summary>${t('airProviderAliasSummary')}</summary><div class="provider-alias-grid"><span>${t('airProviderTierColumn')}</span><span>${t('airProviderDisplayNameColumn')}</span><span>${t('airProviderRealModelColumn')}</span></div></details>
        <details id="air-provider-egress-ip"><summary>${t('airProviderEgressIpSummary')}</summary><p>${t('airProviderEgressIpBody')}</p><textarea name="egressIpAllowlist" rows="3" placeholder="${t('airProviderEgressIpPlaceholder')}"></textarea></details>
        <details id="air-provider-egress-binding"><summary>${t('airProviderEgressBindingSummary')}</summary><p>${t('airProviderEgressBindingBody')}</p><p id="air-provider-egress-binding-hint" class="air-migration-note" hidden></p><label>${t('airProviderEgressBindingLabel')}<select name="egressBinding"><option value="">${t('airProviderEgressBindingOff')}</option></select></label></details>
        <details id="air-provider-quota-guard"><summary>${t('airProviderQuotaGuardSummary')}</summary><p>${t('airQuotaGuardDesc')}</p><label class="air-provider-qg-toggle"><input type="checkbox" name="quotaGuardEnabled"><span>${t('airQuotaGuardEnabled')}</span></label><div class="form-row air-provider-qg-fields"><label><span>${t('airQuotaGuardFiveHour')}</span><input type="number" name="quotaGuardFiveHour" min="1" max="100" step="1"></label><label><span>${t('airQuotaGuardWeekly')}</span><input type="number" name="quotaGuardWeekly" min="1" max="100" step="1"></label><label><span>${t('airQuotaGuardMonthly')}</span><input type="number" name="quotaGuardMonthly" min="1" max="100" step="1"></label></div></details>
        <p id="air-provider-form-error" role="alert"></p>
        <div class="schedule-form-actions"><button type="button" id="air-provider-cancel">${t('airProviderCancel')}</button><button type="submit" id="air-provider-save" class="primary">${t('airProviderCreate')}</button></div>
        </div>
        <div id="air-provider-native-fields" hidden></div>
      </form>`;
    const aliases = dialog.querySelector('#air-provider-aliases');
    for (const tier of ['opus', 'sonnet', 'haiku', 'fable']) {
      const row = make('div', null, 'provider-alias-grid provider-alias-row');
      row.append(make('strong', tier[0].toUpperCase() + tier.slice(1)));
      const name = make('input'); name.name = `alias-${tier}-name`; name.placeholder = t('airProviderAliasNamePlaceholder');
      const model = make('input'); model.name = `alias-${tier}-model`; model.placeholder = t('airProviderAliasModelPlaceholder');
      row.append(name, model); aliases.append(row);
    }
    document.body.append(dialog);
    const form = el('air-provider-form');
    el('air-provider-close').onclick = () => dialog.close();
    el('air-provider-hub-back-btn').onclick = () => setDialogView('hub');
    dialog.querySelector('[data-provider-virtual]').onclick = () => {
      dialog.close(); root.MultiCCVirtualProvider?.open({ providers: data?.providers || [], api: context.api, onSaved: load });
    };
    dialog.querySelector('[data-provider-import-code]').onclick = () => {
      dialog.close();
      root.MultiCCAirProviderAdvanced?.openImport(context);
    };
    dialog.querySelector('[data-provider-share-records]').onclick = () => {
      dialog.close();
      root.MultiCCAirProviderAdvanced?.openShareRecords(context);
    };
    el('air-provider-import').onclick = () => { void importProviders(true); };
    dialog.querySelector('[data-provider-native]').onclick = () => setDialogView('native');
    el('air-provider-cancel').onclick = () => dialog.close();
    form.elements.preset.onchange = () => applyPreset(form.elements.preset.value);
    form.elements.appType.onchange = changeDialogAppType;
    form.elements.baseUrl.addEventListener('input', syncCliRelayVisibility);
    form.elements.quotaGuardEnabled.onchange = syncQuotaGuardFields;
    renderPresetOptions();
    renderPresetStatus();
    el('air-provider-preset-refresh').onclick = () => { void refreshPresets(true); };
    form.onsubmit = saveEditor;
    dialog.querySelectorAll('[data-provider-key]').forEach(control => {
      control.onclick = () => {
        form.elements.appType.value = control.dataset.providerKey;
        setDialogView('api');
        syncDialogProtocol();
        syncCliRelayVisibility();
        form.elements.preset.focus();
      };
    });
    dialog.querySelectorAll('[data-provider-account]').forEach(control => {
      control.onclick = () => {
        dialog.close();
        if (control.dataset.providerAccount === 'agy') void loginOwnAgyAccount();
        else root.MultiCCOfficialAccounts?.add(control.dataset.providerAccount);
      };
    });
    return dialog;
  }

  // 协议不是独立选项：claude 线路存 ANTHROPIC_* env、codex 线路存 wire_api=responses
  // 的 config.toml，服务端（core.js apiFormatForAppType）按线路池定死协议并拒收
  // 矛盾组合。这里只把结果显示出来，下拉永远只读。
  function protocolForAppType(appType) {
    return appType === 'claude' ? 'anthropic' : 'openai_responses';
  }

  function syncDialogProtocol() {
    const form = el('air-provider-form');
    if (!form) return;
    const claude = form.elements.appType.value === 'claude';
    form.elements.apiFormat.value = protocolForAppType(form.elements.appType.value);
    form.elements.apiFormat.disabled = true;
    el('air-provider-protocol-hint').textContent = t(claude ? 'airProviderProtocolHintClaude' : 'airProviderProtocolHintCodex');
    el('air-provider-aliases').hidden = !claude;
    syncCliRelayVisibility();
  }

  // 同一厂商两种协议的模板按 id 约定成对：`claude-<vendor>` / `codex-<vendor>`。
  function siblingPreset(preset, appType) {
    const vendor = String(preset && preset.id || '').replace(/^(claude|codex)-/, '');
    return vendor ? presetById(`${appType}-${vendor}`) : null;
  }

  // 套了模板后再切 CLI：模板里的 Base URL / 模型是另一种协议的，留着就会把
  // Anthropic 地址存进 Codex 线路。有同厂商另一协议的模板就整套换过去（已填的
  // API Key 保留），没有就清掉模板带进来的字段，回到自定义。
  function changeDialogAppType() {
    const form = el('air-provider-form');
    if (!form) return;
    const appType = form.elements.appType.value;
    const current = presetById(form.elements.preset.value);
    if (current && current.appType !== appType) {
      const sibling = siblingPreset(current, appType);
      if (sibling) {
        form.elements.preset.value = sibling.id;
        applyPreset(sibling.id);
        return;
      }
      form.elements.preset.value = '';
      if (form.elements.baseUrl.value.trim() === (current.baseUrl || '')) form.elements.baseUrl.value = '';
      if (form.elements.model.value.trim() === (current.model || '')) form.elements.model.value = '';
      form.elements.models.value = '';
      fillAliases(form, null);
    }
    syncDialogProtocol();
  }

  function applyPreset(key) {
    const preset = presetById(key);
    const form = el('air-provider-form');
    if (!preset || !form) return;
    form.elements.appType.value = preset.appType;
    form.elements.name.value = presetLabel(preset);
    form.elements.baseUrl.value = preset.baseUrl || '';
    form.elements.model.value = preset.model || '';
    form.elements.apiFormat.value = protocolForAppType(preset.appType);
    form.elements.models.value = (preset.models && preset.models.length ? preset.models : [preset.model])
      .filter(Boolean).join('\n');
    fillAliases(form, preset.aliasMap || null);
    syncDialogProtocol();
    syncCliRelayVisibility();
    form.elements.authToken.focus();
  }

  function aliasMapFrom(form) {
    const aliases = {};
    for (const tier of ['opus', 'sonnet', 'haiku', 'fable']) {
      const model = form.elements[`alias-${tier}-model`].value.trim();
      const name = form.elements[`alias-${tier}-name`].value.trim();
      if (model) aliases[tier] = { model, name };
    }
    return aliases;
  }

  function fillAliases(form, values) {
    for (const tier of ['opus', 'sonnet', 'haiku', 'fable']) {
      form.elements[`alias-${tier}-model`].value = values?.[tier]?.model || '';
      form.elements[`alias-${tier}-name`].value = values?.[tier]?.name || '';
    }
  }

  // 「专用出口」下拉：插件里的身份清单是活的（用户可能刚在插件页面里改名、
  // 删除），所以每次打开编辑框都重新拉一次。插件不在 / 二进制缺失 / 还没有
  // 身份，都停在说明文案上；已保存但插件里已经删掉的身份保留成一个占位项，
  // 保存时不会因为「下拉里没有它」被静默清掉。
  async function fillEgressBinding(binding) {
    const form = el('air-provider-form');
    const select = form && form.elements.egressBinding;
    const hint = el('air-provider-egress-binding-hint');
    if (!select || !hint) return;
    const token = ++egressLoadToken;
    const saved = binding && binding.profileId;
    // 只有真正读到了身份清单才算「可写」：插件缺失/二进制不可用时保存不提交
    // egressBinding（PATCH 里缺省=不动），免得出一次故障就把绑定清掉。
    form.dataset.egressBindingState = 'unavailable';
    const off = make('option', t('airProviderEgressBindingOff'));
    off.value = '';
    select.replaceChildren(off);
    select.value = '';
    select.disabled = true;
    hint.hidden = false;
    hint.textContent = t('airProviderEgressBindingLoading');
    let entry = null;
    try {
      const payload = await context.api('/api/plugins');
      entry = (payload.plugins || []).find(item => item && item.id === EGRESS_PLUGIN_ID) || null;
    } catch (error) {
      if (token !== egressLoadToken) return;
      hint.textContent = t('airProviderEgressBindingLoadFailed', { message: error.message });
      return;
    }
    if (token !== egressLoadToken) return;
    if (!entry) {
      hint.textContent = t('airProviderEgressBindingNoPlugin');
      return;
    }
    if (!entry.engine || !entry.engine.available) {
      hint.textContent = (entry.engine && entry.engine.reason) || t('airProviderEgressBindingNoPlugin');
      return;
    }
    let profiles = [];
    try {
      const listed = await context.api(`/api/plugins/${EGRESS_PLUGIN_ID}/run`, { command: 'list', input: {} });
      profiles = Array.isArray(listed && listed.profiles) ? listed.profiles : [];
    } catch (error) {
      if (token !== egressLoadToken) return;
      hint.textContent = t('airProviderEgressBindingLoadFailed', { message: error.message });
      return;
    }
    if (token !== egressLoadToken) return;
    const seen = new Set();
    const options = [off];
    for (const profile of profiles) {
      if (!profile || typeof profile.id !== 'string' || !profile.id) continue;
      seen.add(profile.id);
      const option = make('option', `${profile.name || profile.id}${profile.egressText ? ` · ${profile.egressText}` : ''}`);
      option.value = profile.id;
      options.push(option);
    }
    // 已绑定但插件里找不到：保留占位项并标出来，别把配置悄悄改掉。
    if (saved && !seen.has(saved)) {
      const missing = make('option', t('airProviderEgressBindingSaved', { id: saved }));
      missing.value = saved;
      options.push(missing);
    }
    select.replaceChildren(...options);
    select.value = saved || '';
    // 清单读到了就算「可写」—— 没有身份也允许把已有绑定清成「不使用」。
    form.dataset.egressBindingState = 'ready';
    select.disabled = !profiles.length && !saved;
    hint.hidden = !!profiles.length;
    hint.textContent = profiles.length ? '' : t('airProviderEgressBindingNoProfiles');
  }

  // 「远程 CLI」开关只对能落成借道线路的输入开放：类型是 claude/codex 且当前
  // Base URL 已是 `…/claude-proxy/<id>/remote` 或 `…/codex-proxy/<id>`。
  // 直接看输入而不是已保存的 provider，新建时填完地址就能勾，编辑时换成借道
  // 地址也会即时出现/消失。
  function syncCliRelayVisibility() {
    const form = el('air-provider-form');
    const box = el('air-provider-cli-relay');
    if (!form || !box) return;
    const appType = form.elements.appType.value;
    const baseUrl = form.elements.baseUrl.value.trim();
    const relay = (appType === 'claude' || appType === 'codex')
      && !!root.isRelayImportProvider?.({ appType, hasToken: true, baseUrl });
    box.hidden = !relay;
  }

  function syncQuotaGuardFields() {
    const form = el('air-provider-form');
    if (!form) return;
    const disabled = !form.elements.quotaGuardEnabled.checked;
    for (const name of ['quotaGuardFiveHour', 'quotaGuardWeekly', 'quotaGuardMonthly']) {
      form.elements[name].disabled = disabled;
    }
  }

  function openEditor(provider = null, options = {}) {
    if (provider?.virtual) return root.MultiCCVirtualProvider?.open({ provider, providers: data.providers, api: context.api, onSaved: load });
    const dialog = ensureDialog();
    const form = el('air-provider-form');
    form.reset();
    const locked = !!provider?.isOfficial;
    form.elements.providerId.value = provider?.id || '';
    form.elements.appType.value = provider?.appType || 'claude';
    form.elements.appType.disabled = !!provider;
    form.elements.apiFormat.value = protocolForAppType(form.elements.appType.value);
    form.elements.name.value = provider?.name || '';
    form.elements.baseUrl.value = provider?.baseUrl || '';
    form.elements.model.value = provider?.model || '';
    form.elements.models.value = (provider?.modelOptions || []).join('\n');
    form.elements.authToken.placeholder = provider?.hasToken ? t('airProviderTokenKeep', { mask: provider.tokenMask || t('airProviderSet') }) : t('airProviderTokenUnset');
    fillAliases(form, provider?.aliasMap);
    const egressIpAllowlist = provider?.egressIpAllowlist || [];
    form.elements.egressIpAllowlist.value = egressIpAllowlist.join('\n');
    el('air-provider-egress-ip').open = egressIpAllowlist.length > 0;
    form.elements.cliRelay.checked = provider?.cliRelay === true;
    syncCliRelayVisibility();
    // 专用出口只对官方账号线路开放（别的线路自己就指明了上游）。
    const binding = locked && provider?.egressBinding ? provider.egressBinding : null;
    el('air-provider-egress-binding').hidden = !locked;
    el('air-provider-egress-binding').open = !!(binding && binding.profileId);
    if (locked) void fillEgressBinding(binding);
    else form.dataset.egressBindingState = '';
    const qg = provider?.quotaGuard || null;
    form.elements.quotaGuardEnabled.checked = qg ? qg.enabled !== false : locked;
    form.elements.quotaGuardFiveHour.value = String(qg?.fiveHourPercent ?? 98);
    form.elements.quotaGuardWeekly.value = String(qg?.weeklyPercent ?? 98);
    form.elements.quotaGuardMonthly.value = String(qg?.monthlyPercent ?? 98);
    syncQuotaGuardFields();
    el('air-provider-quota-guard').open = !!qg;
    syncDialogProtocol();
    // Official providers are OAuth-managed: identity/credential fields are read-only
    // here (login/account switching lives in the dedicated official-account flow),
    // leaving only the advanced settings below (egress-IP allowlist) editable.
    form.dataset.official = locked ? '1' : '';
    form.elements.preset.disabled = locked;
    form.elements.name.disabled = locked;
    form.elements.baseUrl.disabled = locked;
    form.elements.authToken.disabled = locked;
    form.elements.model.disabled = locked;
    form.elements.models.disabled = locked;
    for (const tier of ['opus', 'sonnet', 'haiku', 'fable']) {
      form.elements[`alias-${tier}-model`].disabled = locked;
      form.elements[`alias-${tier}-name`].disabled = locked;
    }
    el('air-provider-official-hint').hidden = !locked;
    el('air-provider-form-title').textContent = provider ? t('airProviderEditTitle', { name: displayName(provider) }) : t('airProviderFormTitleNew');
    el('air-provider-save').textContent = provider ? t('airProviderSave') : t('airProviderCreate');
    el('air-provider-form-error').textContent = '';
    syncHubAvailability();
    const targetView = provider ? 'api' : (options.view === 'native' ? 'native' : 'hub');
    setDialogView(targetView, !provider && options.view === 'device');
    // 模板只用于新建线路；编辑已有 Provider 时不打扰远端。
    if (!provider) maybeRefreshPresets();
    if (!dialog.open) dialog.showModal();
  }

  async function saveEditor(event) {
    event.preventDefault();
    const form = event.currentTarget;
    const save = el('air-provider-save');
    const error = el('air-provider-form-error');
    const providerId = form.elements.providerId.value;
    const appType = form.elements.appType.value;
    const egressIpAllowlist = form.elements.egressIpAllowlist.value
      .split(/[\n,]/).map(item => item.trim()).filter(Boolean);
    const readPct = (name) => {
      const n = Number(form.elements[name].value);
      return Number.isFinite(n) && n >= 1 && n <= 100 ? n : 98;
    };
    const quotaGuard = {
      enabled: !!form.elements.quotaGuardEnabled.checked,
      fiveHourPercent: readPct('quotaGuardFiveHour'),
      weeklyPercent: readPct('quotaGuardWeekly'),
      monthlyPercent: readPct('quotaGuardMonthly'),
    };
    let body;
    if (form.dataset.official === '1') {
      // OAuth-managed identity: only the advanced settings below are ours to write.
      body = { egressIpAllowlist, quotaGuard };
      // 身份清单没读到（插件缺失/二进制不可用）就别提交绑定字段：PATCH 里缺省
      // 表示「不动」，提交一个空值反而会把已有绑定清掉。
      if (form.dataset.egressBindingState === 'ready') {
        const profileId = form.elements.egressBinding.value.trim();
        body.egressBinding = profileId ? { pluginId: EGRESS_PLUGIN_ID, profileId } : null;
      }
    } else {
      const model = form.elements.model.value.trim();
      body = {
        name: form.elements.name.value.trim(),
        baseUrl: form.elements.baseUrl.value.trim(),
        model,
        models: catalogApi.normalizeModelOptions(form.elements.models.value, model),
        apiFormat: protocolForAppType(appType),
        egressIpAllowlist,
        quotaGuard,
      };
      const token = form.elements.authToken.value.trim();
      if (!providerId || token) body.authToken = token;
      if (appType === 'claude') body.aliasMap = aliasMapFrom(form);
      if (!el('air-provider-cli-relay').hidden) body.cliRelay = !!form.elements.cliRelay.checked;
      if (!providerId) body.appType = appType;
    }
    save.disabled = true; error.textContent = '';
    try {
      const path = providerId ? `/api/providers/${encodeURIComponent(appType)}/${encodeURIComponent(providerId)}` : '/api/providers';
      await context.api(path, body, providerId ? 'PATCH' : 'POST');
      el('air-provider-dialog').close();
      context.notice(providerId ? t('airProviderUpdated') : t('airProviderCreated'));
      await load();
    } catch (reason) { error.textContent = reason.message; }
    finally { save.disabled = false; }
  }

  function providerStat(provider) {
    const stat = (data?.stats || []).find(item => item.providerId === provider.id);
    if (!stat) return t('airProviderNoUsage');
    return t('airProviderUsageStat', {
      tokens: catalogApi.formatCompactTokens(stat.totalTokens),
      turns: stat.turnCount,
      sessions: stat.sessionCount,
    });
  }

  function renderResetCards(provider) {
    const host = make('div', null, 'air-provider-reset-cards');
    const label = make('span');
    const refresh = button(t('airProviderResetCardsQuery'), () => void loadCards());
    host.append(label, refresh);
    const key = `${provider.appType}:${provider.id}`;
    function paint() {
      const result = resetCardResults.get(key);
      if (!result) { label.textContent = t('airProviderResetCardsUnknown'); return; }
      if (!result.ok) { label.textContent = t('airProviderResetCardsFailed'); return; }
      const now = Date.now();
      const cards = result.cards.filter(card => !card.expiresAt || card.expiresAt > now);
      const count = cards.reduce((sum, card) => sum + card.count, 0);
      const expiries = cards.filter(card => card.expiresAt).map(card =>
        t('airProviderResetCardsExpiry', { count: card.count, date: new Date(card.expiresAt).toLocaleString() }));
      const unknown = cards.some(card => !card.expiresAt) ? t('airProviderResetCardsExpiryUnknown') : '';
      label.textContent = [t('airProviderResetCardsCount', { count }), ...expiries, unknown].filter(Boolean).join(' · ');
      label.title = t('airProviderResetCardsUpdated', { time: new Date(result.fetchedAt).toLocaleString() });
    }
    async function loadCards() {
      refresh.disabled = true; refresh.textContent = t('airProviderResetCardsLoading');
      try {
        const result = await context.api(`/api/providers/${encodeURIComponent(provider.appType)}/${encodeURIComponent(provider.id)}/reset-cards`, {}, 'POST');
        if (!result || result.ok !== true || !Array.isArray(result.cards) || !Number.isFinite(result.fetchedAt)
            || result.cards.some(card => !Number.isInteger(card.count) || card.count < 1 || (card.expiresAt != null && !Number.isFinite(card.expiresAt)))) throw new Error('invalid response');
        resetCardResults.set(key, result);
      } catch (_) { resetCardResults.set(key, { ok: false }); }
      paint(); refresh.disabled = false; refresh.textContent = t('airProviderResetCardsQuery');
    }
    host._paintResetCards = paint;
    paint();
    return host;
  }

  function localLoginButton(cli, disabled) {
    const control = button(t(disabled ? 'airProviderEnableLogin' : 'airProviderDisableLogin'), async () => {
      control.disabled = true;
      const id = cli === 'agy' ? 'agy-native:agy' : `${cli}-official`;
      try {
        await context.api(`/api/providers/${cli}/${encodeURIComponent(id)}`, { disabled: !disabled }, 'PATCH');
        if (cli === 'agy') await loadAgyAccounts();
        else await load();
        context.notice(t(disabled ? 'airProviderLoginEnabled' : 'airProviderLoginDisabled'));
      } catch (error) {
        context.notice(error.message);
      } finally { control.disabled = false; }
    }, disabled ? 'primary' : '');
    control.title = t('airProviderLoginToggleHint');
    control.dataset.localLogin = cli;
    return control;
  }

  function bindMoreMenuCloser() {
    if (moreMenuCloserBound || typeof document.addEventListener !== 'function') return;
    moreMenuCloserBound = true;
    document.addEventListener('click', event => {
      const target = event.target;
      document.querySelectorAll('.air-provider-more[open], .air-provider-apply[open]').forEach(menu => {
        if (!target || typeof menu.contains !== 'function' || !menu.contains(target)) menu.open = false;
      });
    });
  }

  const localCliApi = () => root.MultiCCAirProviderLocalCli;

  function renderProviderCard(provider) {
    const terminal = provider.id === `${provider.appType}-official` && !provider.officialAccountId;
    const account = !!provider.officialAccountId;
    const disabled = terminal && data.disabledLocalLogins[provider.appType];
    const card = make('article', null, 'air-provider-card');
    if (disabled) card.classList.add('is-disabled');
    card.dataset.providerId = provider.id;
    const head = make('div', null, 'air-provider-card-head');
    const title = make('div');
    const markGlyph = provider.virtual ? 'V' : (provider.appType === 'claude' ? 'C' : 'O');
    const markClass = `provider-cli-mark ${provider.virtual ? 'virtual' : provider.appType}`;
    title.append(make('span', markGlyph, markClass));
    const copy = make('span', null, 'air-provider-card-copy');
    const humanSub = provider.virtual
      ? t('airProviderCardSubVirtual', { cli: cliName(provider.appType) })
      : (terminal
        ? t('airProviderCardSubTerminal', { cli: cliName(provider.appType) })
        : (account
          ? t('airProviderCardSubAccount', { cli: cliName(provider.appType) })
          : t('airProviderCardSubApiKey', { cli: cliName(provider.appType) })));
    copy.append(
      make('strong', displayName(provider)),
      make('small', humanSub, 'air-provider-sub-human'),
      make('small', `${cliName(provider.appType)} · ${protocolName(provider.apiFormat)}`, 'air-provider-sub-expert'),
    );
    title.append(copy);
    const tags = make('div', null, 'air-provider-tags');
    if (disabled) tags.append(make('span', t('airProviderDisabled'), 'disabled-tag'));
    if (terminal) tags.append(make('span', t('airProviderTerminalTag'), 'is-expert-tag'));
    else if (account) tags.append(make('span', t('airProviderAccountTag')));
    if (provider.hasToken) tags.append(make('span', t('airProviderKeyConfigured')));
    // 终端在用：本地各 CLI 配置文件指向这条线路（直连写盘或经 MultiCC 本机代理）。
    const activeClis = localCliApi()?.activeLocalClisFor(localCli, provider) || { direct: [], proxy: [] };
    if (activeClis.direct.length) {
      tags.append(make('span', t('airLocalCliCardActive', { clis: activeClis.direct.map(cliName).join(' / ') }), 'local-cli'));
    }
    if (activeClis.proxy.length) {
      const tag = make('span', t('airLocalCliCardProxyActive', { clis: activeClis.proxy.map(cliName).join(' / ') }), 'local-cli-proxy');
      tag.title = t('airLocalCliProxyHint');
      tags.append(tag);
    }
    if (provider.virtual) tags.append(make('span', t('airProviderVirtual'), 'virtual-tag'));
    if (provider.cliRelay) {
      const tag = make('span', t('airProviderCliRelayTag'), 'local-cli');
      tag.title = t('airProviderCliRelayHint');
      tags.append(tag);
    }
    // 专用出口：卡片上标出来，免得要逐个点开编辑框才知道这个账号从哪个 IP 出去。
    if (provider.egressBinding && provider.egressBinding.profileId) {
      const tag = make('span', t('airProviderEgressBindingTag'));
      tag.title = provider.egressBinding.profileId;
      tags.append(tag);
    }
    if (provider.quotaGuard) {
      if (provider.quotaGuard.enabled) {
        tags.append(make('span', t('airProviderQuotaGuardTag', {
          fiveHour: provider.quotaGuard.fiveHourPercent,
          weekly: provider.quotaGuard.weeklyPercent,
          monthly: provider.quotaGuard.monthlyPercent,
        })));
      } else if (provider.isOfficial) {
        tags.append(make('span', t('airProviderQuotaGuardOffTag'), 'is-expert-tag'));
      }
    }
    head.append(title, tags);
    const endpointText = provider.baseUrl || (terminal
      ? t('airProviderTerminalRoute', { cli: cliName(provider.appType) })
      : t('airProviderAccountRoute'));
    const endpoint = make('p', endpointText, `air-provider-endpoint${provider.virtual ? '' : ' is-expert-only'}`);
    endpoint.title = endpointText;
    card.append(head, endpoint);
    if (provider.virtual) {
      endpoint.textContent = `同 ${cliName(provider.appType)} 的 ${provider.virtual.members.length} 条线路 · ${provider.virtual.strategy === 'ordered' ? '按顺序使用' : '优先使用即将到期线路'}`;
      endpoint.title = endpoint.textContent;
      const state = provider.virtualStatus;
      const status = make('p', state?.error || `可用 ${state?.availableCount ?? '—'} 条 · 当前 ${state?.members?.find(p => p.id === state.selectedId)?.name || '暂无可用成员'}`, 'air-provider-limit');
      card.append(status);
      if (state?.members?.length) {
        const list = make('div', null, 'air-provider-virtual-members');
        for (const member of state.members) {
          const reasons = { expired: '已到期', exhausted: '余量耗尽', cooldown: '暂不可用', missing: '成员已删除', login: '需要登录', model: '模型不兼容', guard: '出口或额度保护暂停' };
          const info = make('p', `${member.name || member.id} · ${reasons[member.reason] || '可用'} · ${member.limit?.summaryText || '余量未知'}`, 'air-provider-virtual-member');
          if (member.expiresAt) info.append(document.createTextNode(` · 到期 ${new Date(member.expiresAt).toLocaleString()}`));
          if (member.subscription?.nextBillingAt) info.append(document.createTextNode(` · 下次续费 ${new Date(member.subscription.nextBillingAt).toLocaleDateString()}`));
          list.append(info);
        }
        card.append(list);
      }
    }
    // 实时余量与 24h 迷你走势提至关键视觉位，让用户先看健康度再看静态规格。
    const limitView = resolveLimit(provider);
    const trendEntry = trend ? root.MultiCCProviderTrend?.entryFor(trend, provider) : null;
    const openTrendDetail = () => openTrend(provider, trendEntry);
    const trendBlock = trendEntry
      ? root.MultiCCProviderTrend?.renderInline(provider, trendEntry, { onOpen: openTrendDetail })
      : null;
    if (limitView?.text || trendBlock) {
      const health = make('div', null, 'air-provider-health');
      if (limitView?.text) {
        const limit = make('p', limitView.text, 'air-provider-limit');
        limit.title = limitView.title;
        limit.style.color = limitView.color;
        health.append(limit);
      }
      if (trendBlock) health.append(trendBlock);
      card.append(health);
    }
    const modelText = provider.model || t('airProviderModelFollowCatalog');
    const usageText = providerStat(provider);
    const facts = make('div', null, 'air-provider-facts');
    facts.append(
      fact(t('airProviderDefaultModel'), modelText),
      fact(t('airProviderOptionalModels'), provider.modelOptions.length ? t('airProviderModelCount', { count: provider.modelOptions.length }) : t('airProviderDynamicDiscovery')),
      fact(t('airProviderAvailableCli'), provider.compatibleClis.map(cliName).join(' / ') || cliName(provider.appType)),
      fact(t('airProviderTotalUsage'), usageText),
    );
    const details = make('details', null, 'air-provider-card-details');
    details.open = isExpertView();
    const detailsSummary = make('summary');
    const summaryLabel = (account || terminal) && !disabled
      ? t('airProviderCardSpecsAccountSummary')
      : t('airProviderCardSpecsSummary');
    const summaryPreview = make('span', `${summaryLabel} · ${modelText}`, 'air-provider-details-preview');
    const summaryChevron = make('span', `${t('airProviderCardSpecsToggle')} ▾`, 'air-provider-details-toggle');
    detailsSummary.append(summaryPreview, summaryChevron);
    const detailsBody = make('div', null, 'air-provider-card-details-body');
    detailsBody.append(facts);
    if ((account || terminal) && !disabled) {
      const accountMeta = make('div', null, 'air-provider-account-meta');
      const subscription = make('div', null, 'air-provider-subscription');
      accountMeta.append(subscription, renderResetCards(provider));
      detailsBody.append(accountMeta);
      root.MultiCCProviderSubscription?.mount(subscription, { vendor: provider.appType,
        accountId: provider.officialAccountId, subscription: provider.subscription, api: path => context.api(path) });
    }
    details.append(detailsSummary, detailsBody);
    card.append(details);
    const actions = make('div', null, 'air-provider-card-actions');
    if (disabled) {
      actions.append(localLoginButton(provider.appType, disabled));
      actions.append(button(t('airProviderReassignAction'), () => openReassign(provider)));
      card.append(actions);
      return card;
    }
    // 高频操作留在底栏直出：应用到终端 / 测速 / 编辑 / 重登（官方）/ 共享；低频维护操作收进「更多」。
    const apply = localCliApi()?.renderApplyControl(provider, activeClis, {
      cliName,
      onSync: syncToTerminal,
    });
    if (apply) actions.append(apply);
    const speed = button(latency.has(provider.id) ? latency.get(provider.id) : t('airProviderSpeedTest'), () => speedTest(provider, speed));
    actions.append(speed);
    actions.append(button(t('airProviderEdit'), () => openEditor(provider)));
    if (account || terminal) actions.append(button(t('airProviderRelogin'), () => root.MultiCCOfficialAccounts?.relogin(provider.appType, account ? provider.officialAccountId : 'global')));
    // 生成一份带独立令牌的借道分享码（manage-provider-relay.js，弹层自带样式）。
    // 官方 Provider 同样可借道：出借方在本机用官方登录 / OAuth 凭证代发请求，
    // 接收方只拿到分享码里的 provider 范围凭据，永远看不到上游 key 或 OAuth token
    // （服务端 relay-share 与代理链路都支持，见 docs/configuration.md 的
    // Remote provider relay）。删除仍是官方入口的禁区（内置线路不可删）。
    actions.append(button(t('airProviderRelayShare'), () => {
      root.MultiCCAirProviderAdvanced?.prepare(context);
      root.shareRelayProvider?.(provider.appType, provider.id);
    }));
    const more = make('details', null, 'air-provider-more');
    const moreSummary = make('summary', `${t('airProviderMoreActions')} ▾`);
    const moreMenu = make('div', null, 'air-provider-more-menu');
    const menuItem = (text, handler, className = '') => button(text, event => {
      more.open = false;
      handler(event);
    }, className);
    if (provider.cliRelay) {
      const syncDisabled = menuItem(t('airProviderSyncToTerminal'), () => {});
      syncDisabled.disabled = true;
      syncDisabled.title = t('airProviderSyncToTerminalCliRelayHint');
      moreMenu.append(syncDisabled);
    }
    // 批量迁移：把「主线路绑在这条线路上的所有会话」一次搬到另一条兼容线路上。
    moreMenu.append(menuItem(t('airProviderReassignAction'), () => openReassign(provider)));
    // 通过分享码导入的线路：支持一键切换「本地命令回调模式」（CLI 级借道），
    // 以及把原始导入信息再复制出来，转给别人时不必回到出借方重新生成。
    if (root.isRelayImportProvider?.(provider)) {
      const cliRelayBtn = menuItem(
        provider.cliRelay ? t('airProviderCliRelayDisable') : t('airProviderCliRelayEnable'),
        () => toggleCliRelay(provider, cliRelayBtn),
      );
      cliRelayBtn.dataset.cliRelayToggle = provider.id;
      cliRelayBtn.title = t('airProviderCliRelayHint');
      moreMenu.append(cliRelayBtn);
      // 与「共享到其他设备」同一前置：Air 不加载 manage.js，弹层要的 providerApi / showToast
      // 等裸全局靠 prepare 补。漏掉它，点下去就是静默的 ReferenceError（无弹层、无剪贴板）。
      moreMenu.append(menuItem(t('airProviderRelayCopyImport'), () => {
        root.MultiCCAirProviderAdvanced?.prepare(context);
        root.copyRelayImportInfo?.(provider.appType, provider.id);
      }));
    }
    if (terminal) {
      const toggleLogin = localLoginButton(provider.appType, disabled);
      const origClick = toggleLogin.onclick;
      toggleLogin.onclick = event => { more.open = false; origClick?.(event); };
      moreMenu.append(toggleLogin);
    }
    if (!terminal) {
      moreMenu.append(menuItem(t('airProviderDelete'), () => removeProvider(provider), 'danger'));
    }
    more.append(moreSummary, moreMenu);
    actions.append(more);
    card.append(actions);
    // 点卡片展开余量详情。卡片里有测速/编辑/删除/更多菜单等控件，点到它们不能顺带弹层；
    // 趋势块自己接管点击（并 stopPropagation），键盘焦点也落在趋势块上。
    if (provider.limit || trendEntry) {
      card.classList.add('air-provider-card-expandable');
      card.onclick = event => {
        const target = event.target;
        if (target && typeof target.closest === 'function'
          && target.closest('button, a, input, select, textarea, label, dialog, details, summary')) return;
        openTrendDetail();
      };
    }
    return card;
  }

  async function toggleCliRelay(provider, btn) {
    const next = !provider.cliRelay;
    btn.disabled = true;
    try {
      await context.api(
        `/api/providers/${encodeURIComponent(provider.appType)}/${encodeURIComponent(provider.id)}`,
        { cliRelay: next },
        'PATCH',
      );
      context.notice(next ? t('airProviderCliRelayEnabled') : t('airProviderCliRelayDisabled'));
      await load();
    } catch (reason) {
      context.notice(reason.message || t('airProviderFailed'), true);
      btn.disabled = false;
    }
  }

  function openTrend(provider, entry) {
    root.MultiCCProviderTrend?.openDetail(provider, entry, {
      api: path => context.api(path),
      name: displayName(provider),
    });
  }

  function fact(label, value) {
    const node = make('span');
    node.append(make('small', label), make('strong', value));
    return node;
  }

  function controlsApi() { return root.MultiCCRunConfigControls || null; }
  function editorApi() { return root.MultiCCAutoProviderEditor || null; }
  function aiConfigApi() { return root.MultiCCChatAiConfig || null; }

  function tt(key, fallback, params) {
    const out = typeof root.t === 'function' ? root.t(key, params) : '';
    if (out && out !== key) return out;
    if (!params) return fallback;
    return String(fallback).replace(/\{(\w+)\}/g, (match, name) => (
      Object.prototype.hasOwnProperty.call(params, name) ? params[name] : match));
  }

  function smartOfficialStore() {
    const controls = controlsApi();
    return controls && typeof controls.createOfficialOverrideStore === 'function'
      ? controls.createOfficialOverrideStore({ storage: () => root.localStorage, tt })
      : null;
  }

  function defaultGlobalSmart() {
    const controls = controlsApi();
    if (controls && typeof controls.officialPresetBase === 'function') {
      return { ...controls.officialPresetBase(tt), customRules: '' };
    }
    return {
      id: OFFICIAL_GLOBAL_SMART_ID,
      name: tt('runConfigOfficialGlobalSmart', '全局智能'),
      official: true,
      protocol: 'anthropic',
      pick: 'smart',
      tiering: 'intelligence',
      smartPreference: 'balanced',
      evaluator: 'aux',
      poolMode: 'exclude',
      excludedProviders: [],
      customRules: '',
      allowAutoEffort: true,
      preferMaxQuota: true,
      reevalIntervalMs: GLOBAL_SMART_DEFAULT_REEVAL_MS,
      maxAttempts: 2,
      sticky: true,
      recent: false,
      savedAt: 0,
      candidates: [],
    };
  }

  function isOfficialGlobalSmartPreset(item) {
    const controls = controlsApi();
    if (controls && typeof controls.isOfficialPreset === 'function') return controls.isOfficialPreset(item);
    return !!(item && typeof item === 'object'
      && (item.official === true || String(item.id || '').trim() === OFFICIAL_GLOBAL_SMART_ID));
  }

  function normalizeGlobalSmart(entry) {
    const base = defaultGlobalSmart();
    if (!entry || typeof entry !== 'object') return base;
    const pref = ['quality', 'balanced', 'quota_saver'].includes(entry.smartPreference)
      ? entry.smartPreference : base.smartPreference;
    const rawEval = String(entry.evaluator || '').trim().toLowerCase();
    const evaluator = GLOBAL_SMART_EVALUATORS.includes(rawEval) ? rawEval : base.evaluator;
    const reevalRaw = Number(entry.reevalIntervalMs);
    const reevalIntervalMs = Number.isFinite(reevalRaw) && reevalRaw >= 0
      ? Math.trunc(reevalRaw) : base.reevalIntervalMs;
    const excludedProviders = Array.isArray(entry.excludedProviders)
      ? [...new Set(entry.excludedProviders.map(v => String(v || '').trim()).filter(Boolean))]
      : [];
    const jevGateway = evaluator === 'jev'
      ? (GLOBAL_SMART_JEV_GATEWAYS.includes(String(entry.jevGateway || '').trim().toLowerCase())
        ? String(entry.jevGateway).trim().toLowerCase() : '')
      : '';
    const jevEndpoint = evaluator === 'jev' && jevGateway === 'custom'
      ? String(entry.jevEndpoint || '').trim().slice(0, 300) : '';
    const jevModel = evaluator === 'jev' ? String(entry.jevModel || '').trim().slice(0, 200) : '';
    const jevApiKeyName = evaluator === 'jev' ? String(entry.jevApiKeyName || '').trim().slice(0, 128) : '';
    return {
      ...base,
      smartPreference: pref,
      evaluator,
      ...(jevGateway ? { jevGateway } : {}),
      ...(jevEndpoint ? { jevEndpoint } : {}),
      ...(jevModel ? { jevModel } : {}),
      ...(jevApiKeyName ? { jevApiKeyName } : {}),
      reevalIntervalMs,
      excludedProviders,
      customRules: typeof entry.customRules === 'string' ? entry.customRules.slice(0, 1000) : '',
      allowAutoEffort: entry.allowAutoEffort !== false,
      preferMaxQuota: entry.preferMaxQuota !== false,
      sticky: entry.sticky !== false,
      savedAt: Number(entry.savedAt) || 0,
    };
  }

  function syncOfficialOverrideCache(entry) {
    const controls = controlsApi();
    const store = smartOfficialStore();
    if (!controls || !store) return;
    store.write(controls.officialOverrideOf(entry, tt));
  }

  async function loadGlobalSmart() {
    try {
      const payload = await context.api('/api/run-config/presets');
      const list = Array.isArray(payload?.presets) ? payload.presets : [];
      const official = list.find(isOfficialGlobalSmartPreset);
      cachedUserPresets = list.filter(item => !isOfficialGlobalSmartPreset(item));
      globalSmartConfig = normalizeGlobalSmart(official);
      syncOfficialOverrideCache(globalSmartConfig);
    } catch (_) {
      // 接口不可用时保留默认只读值，页面照常渲染。
    }
    renderDefaults();
  }

  function smartPreferenceLabel(value) {
    if (value === 'quality') return t('runConfigSmartPrefQuality');
    if (value === 'quota_saver') return t('runConfigSmartPrefSaver');
    return t('runConfigSmartPrefBalanced');
  }

  function smartEvaluatorLabel(value) {
    if (value === 'local') return tt('runConfigSmartEvalLocal', '只用本地规则');
    if (value === 'jev') return tt('runConfigSmartEvalJev', '用 JEV 专用判定服务');
    return tt('runConfigSmartEvalAssistant', '用 AI 助手里的模型（默认）');
  }

  function smartCliMark(doc, cli, extra) {
    const short = catalogApi && catalogApi.cliShortMark
      ? catalogApi.cliShortMark(cli) : String(cli || '').slice(0, 2).toUpperCase();
    const node = make('span', short, `air-cli-mark rc-mark${extra ? ` ${extra}` : ''}`);
    node.dataset.cli = String(cli || '').trim();
    return node;
  }

  function smartLimitBadge(provider) {
    if (!provider || !catalogApi || typeof catalogApi.formatProviderQuotaBadge !== 'function') return null;
    const info = catalogApi.formatProviderQuotaBadge(provider);
    if (!info || !info.text) return null;
    const badge = make('span', info.text, `rc-limit-badge${info.tone ? ` is-${info.tone}` : ''}`);
    if (info.title) badge.title = info.title;
    return badge;
  }

  function smartAvailableCliList() {
    if (Array.isArray(smartAvailableClis) && smartAvailableClis.length) return smartAvailableClis;
    return [
      { cli: 'claude', ok: true },
      { cli: 'codex', ok: true },
      ...(agyState ? [{ cli: 'agy', ok: true }] : []),
    ];
  }

  function collectGlobalSmartPrimaryLines() {
    const controls = controlsApi();
    const aiApi = aiConfigApi();
    const nativePickerItems = () => (aiApi && typeof aiApi.openCodeNativeProviders === 'function'
      ? aiApi.openCodeNativeProviders().map(item => ({
        providerId: item.value, cli: 'opencode', model: '',
        label: String(item.label || item.value).replace(/^OpenCode 原生 · /, ''),
      }))
      : []);
    const vendorNativeProvidersFor = cli => (aiApi && typeof aiApi.vendorNativeProvidersFor === 'function'
      ? aiApi.vendorNativeProvidersFor(cli) : []);
    const providersOf = cli => (data && catalogApi && typeof catalogApi.providersForCli === 'function'
      ? catalogApi.providersForCli(data, cli)
      : (data?.providers || []).filter(p => !p.virtual && (!p.appType || p.appType === cli)));
    if (controls && typeof controls.collectPrimarySmartLines === 'function') {
      return controls.collectPrimarySmartLines({
        availableClis: smartAvailableCliList(),
        nativePickerItems,
        vendorNativeSet: GLOBAL_SMART_VENDOR_NATIVE_SET,
        vendorNativeProvidersFor,
        providersOf,
        cliChoiceLabel: cliName,
      });
    }
    return (data?.providers || []).filter(p => !p.virtual).map(p => {
      const cli = p.appType || 'claude';
      const pid = String(p.id);
      return { key: `${cli}:${pid}`, cli, cliLabel: cliName(cli), providerId: pid, label: displayName(p), model: p.model || '', provider: p };
    });
  }

  function refreshSmartAvailableClis(onDone) {
    if (!context || typeof context.api !== 'function') return;
    smartLoadingClis = true;
    const aiApi = aiConfigApi();
    Promise.resolve(context.api('/api/cli/availability')).then(info => {
      if (Array.isArray(info?.clis)) {
        smartAvailableClis = info.clis.map(item => ({
          cli: catalogApi?.cliCanonical ? catalogApi.cliCanonical(item.cli) : item.cli,
          ok: item.ok === true,
        }));
      }
      if (smartAvailableClis?.some(item => item.cli === 'opencode' && item.ok)
        && aiApi && typeof aiApi.openCodeNativeProviders === 'function'
        && !aiApi.openCodeNativeProviders().length
        && typeof aiApi.refreshOpenCodeModels === 'function') {
        aiApi.refreshOpenCodeModels(() => onDone?.());
      }
    }).catch(() => { /* fallback to local provider list */ }).finally(() => {
      smartLoadingClis = false;
      onDone?.();
    });
  }

  function ensureGlobalSmartDialog() {
    const existing = el('air-global-smart-dialog');
    if (existing && smartDialogCtrl) return existing;
    const dialog = make('dialog', null, 'provider-dialog service-dialog');
    dialog.id = 'air-global-smart-dialog';
    dialog.innerHTML = `
      <form id="air-global-smart-form">
        <div class="section-heading">
          <div><span class="eyebrow">${t('airAdminPanelProvider')}</span><h2>${t('airGlobalSmartTitle')}</h2></div>
          <button type="button" id="air-global-smart-close" aria-label="${t('airProviderClose')}">×</button>
        </div>
        <p class="air-provider-dialog-intro" style="margin:0">${t('airGlobalSmartIntro')}</p>
        <div id="air-global-smart-controls"></div>
        <div class="air-smart-section">
          <span class="air-smart-section-label">${t('airGlobalSmartOptionsLabel')}</span>
          <div class="air-smart-toggles">
            <label class="air-smart-toggle-pill"><input type="checkbox" name="preferMaxQuota"><span>${t('airGlobalSmartPreferMaxQuota')}</span></label>
            <label class="air-smart-toggle-pill"><input type="checkbox" name="sticky"><span>${t('runConfigSticky')}</span></label>
            <label class="air-smart-toggle-pill"><input type="checkbox" name="allowAutoEffort"><span>${t('airGlobalSmartAutoEffort')}</span></label>
          </div>
        </div>
        <div class="air-smart-section">
          <span class="air-smart-section-label">${t('runConfigSmartExcludeLabel')}</span>
          <p class="air-smart-hint">${t('airGlobalSmartExcludeHint')}</p>
          <div id="air-global-smart-exclude-host" class="rc-exclude-host"></div>
        </div>
        <details id="air-global-smart-advanced" class="air-smart-advanced-fold">
          <summary>
            <span>${t('airGlobalSmartAdvancedSummary')}</span>
            <span id="air-global-smart-adv-badge" class="air-smart-adv-badge">${t('airGlobalSmartAdvancedHint')}</span>
          </summary>
          <div id="air-global-smart-advanced-host" class="air-smart-advanced-body"></div>
        </details>
        <p id="air-global-smart-error" role="alert"></p>
        <div class="air-smart-dialog-foot">
          <button type="button" id="air-global-smart-reset">${t('chatWidthReset')}</button>
          <div class="air-smart-dialog-foot-right">
            <button type="button" id="air-global-smart-cancel">${t('airProviderCancel')}</button>
            <button type="submit" id="air-global-smart-save" class="primary">${t('airProviderSave')}</button>
          </div>
        </div>
      </form>`;
    document.body.append(dialog);

    const form = el('air-global-smart-form');
    const controlsHost = el('air-global-smart-controls');
    const excludeHost = el('air-global-smart-exclude-host');
    const controls = controlsApi();
    const dom = catalogApi && catalogApi.dom;
    const smartRequest = (path, body, method) => context.api(path, body, method);

    const draft = {
      preference: 'balanced',
      evaluator: 'aux',
      reevalIntervalMs: GLOBAL_SMART_DEFAULT_REEVAL_MS,
      customRules: '',
      excluded: new Set(),
      jevInitial: null,
    };
    let jevPanel = null;
    const jevHost = make('div', null, 'rc-jev-host');
    jevHost.hidden = true;

    const smartSection = controls && dom && typeof controls.createSmartSection === 'function'
      ? controls.createSmartSection({
        doc: document,
        el: dom.el,
        option: dom.option,
        segment: dom.segment,
        segButton: dom.segButton,
        show: dom.show,
        tt,
        request: smartRequest,
        isAlive: () => dialog.isConnected,
        onPreference: value => { draft.preference = value; syncDialog(); },
        onEvaluator: value => { draft.evaluator = value; syncDialog(); },
        onReeval: value => { draft.reevalIntervalMs = value; syncDialog(); },
        onCustomRules: value => { draft.customRules = value; },
      })
      : null;

    const advHost = el('air-global-smart-advanced-host');
    const advFold = el('air-global-smart-advanced');
    const advBadge = el('air-global-smart-adv-badge');
    if (smartSection) {
      smartSection.smartBox.insertBefore(jevHost, smartSection.reevalRow);
      // 保留原有统一控件，但按小白认知分层：策略偏好留在最上方直出，
      // 判定器 / JEV / 自定义规则 / 重评间隔 / 智能表同步整块收进可展开的进阶折页。
      if (advHost && smartSection.smartBox.children.length > 1) {
        const advChildren = [...smartSection.smartBox.children].slice(1);
        for (const child of advChildren) advHost.append(child);
      }
      controlsHost.append(smartSection.smartBox);
    }

    const isItemExcluded = item => draft.excluded.has(item.key) || draft.excluded.has(item.providerId);

    const excludeControl = controls && dom && typeof controls.createSmartExcludeList === 'function'
      ? controls.createSmartExcludeList({
        host: excludeHost,
        el: dom.el,
        mark: smartCliMark,
        tt,
        onToggle: key => {
          const item = collectGlobalSmartPrimaryLines().find(line => line.key === key);
          if (draft.excluded.has(key) || (item && draft.excluded.has(item.providerId))) {
            draft.excluded.delete(key);
            if (item) draft.excluded.delete(item.providerId);
          } else {
            draft.excluded.add(key);
          }
          renderExcludeList();
        },
        onRestoreAll: () => {
          draft.excluded.clear();
          renderExcludeList();
        },
      })
      : null;

    function renderExcludeList() {
      if (!excludeControl) return;
      const items = collectGlobalSmartPrimaryLines().map(item => ({
        ...item,
        excluded: isItemExcluded(item),
        badge: smartLimitBadge(item.provider),
      }));
      excludeControl.update({ items, loading: smartLoadingClis });
    }

    function ensureJevPanel(forceRebuild) {
      if (forceRebuild && jevPanel) {
        jevPanel.element.remove();
        jevPanel = null;
      }
      const useJev = draft.evaluator === 'jev';
      jevHost.hidden = !useJev;
      if (useJev && !jevPanel && controls && dom && typeof controls.createJevPanel === 'function') {
        jevPanel = controls.createJevPanel(document, {
          dom,
          tt,
          editor: editorApi(),
          initial: draft.jevInitial,
          routingKey: aiConfigApi()?.routingKeyApi?.(smartRequest),
        });
        jevHost.append(jevPanel.element);
      }
    }

    function syncDialog(forceRebuildJev = false) {
      if (smartSection) {
        smartSection.sync({
          visible: true,
          preference: draft.preference,
          evaluator: draft.evaluator,
          reevalIntervalMs: draft.reevalIntervalMs,
          poolMode: 'exclude',
          customRules: draft.customRules,
        });
      }
      ensureJevPanel(forceRebuildJev);
      if (advBadge) {
        const customized = draft.evaluator !== 'aux'
          || Boolean(String(draft.customRules || '').trim())
          || draft.reevalIntervalMs !== GLOBAL_SMART_DEFAULT_REEVAL_MS;
        advBadge.textContent = customized ? t('airGlobalSmartAdvancedCustomized') : t('airGlobalSmartAdvancedHint');
        advBadge.classList.toggle('is-custom', customized);
      }
      if (advFold && draft.evaluator === 'jev') advFold.open = true;
      renderExcludeList();
    }

    function loadIntoForm(config) {
      const normalized = normalizeGlobalSmart(config);
      draft.preference = normalized.smartPreference;
      draft.evaluator = normalized.evaluator;
      draft.reevalIntervalMs = normalized.reevalIntervalMs;
      draft.customRules = normalized.customRules;
      draft.excluded = new Set(normalized.excludedProviders);
      draft.jevInitial = controls && typeof controls.routingFromPresetJev === 'function'
        ? controls.routingFromPresetJev(normalized)
        : null;
      form.elements.preferMaxQuota.checked = normalized.preferMaxQuota;
      form.elements.sticky.checked = normalized.sticky;
      form.elements.allowAutoEffort.checked = normalized.allowAutoEffort;
      syncDialog(true);
    }

    function readDraftForSave() {
      const evaluator = GLOBAL_SMART_EVALUATORS.includes(draft.evaluator) ? draft.evaluator : 'aux';
      let jevFields = {};
      if (evaluator === 'jev') {
        const routing = jevPanel ? jevPanel.read() : (draft.jevInitial || { gateway: 'vercel' });
        if (routing.gateway === 'custom') {
          const endpointErr = editorApi()?.customEndpointError?.(routing.endpoint);
          if (endpointErr) return { error: endpointErr };
        }
        jevFields = controls && typeof controls.jevFieldsFromRouting === 'function'
          ? controls.jevFieldsFromRouting(evaluator, routing)
          : {};
      }
      // 规范化排除清单：命中本机原始线路的历史裸 id 统一升级成 `cli:providerId`，
      // 其余跨机/未加载线路的排除项原样保留，避免误删。
      const lines = collectGlobalSmartPrimaryLines();
      const byBareId = new Map();
      for (const line of lines) {
        if (!byBareId.has(line.providerId)) byBareId.set(line.providerId, []);
        byBareId.get(line.providerId).push(line.key);
      }
      const excludedSet = new Set();
      for (const raw of draft.excluded) {
        const token = String(raw || '').trim();
        if (!token) continue;
        if (token.includes(':')) {
          excludedSet.add(token);
        } else if (byBareId.has(token)) {
          for (const composite of byBareId.get(token)) excludedSet.add(composite);
        } else {
          excludedSet.add(token);
        }
      }
      return {
        value: normalizeGlobalSmart({
          smartPreference: draft.preference,
          evaluator,
          ...jevFields,
          reevalIntervalMs: draft.reevalIntervalMs,
          customRules: evaluator === 'local' ? '' : String(draft.customRules || '').trim(),
          excludedProviders: [...excludedSet],
          preferMaxQuota: !!form.elements.preferMaxQuota.checked,
          sticky: !!form.elements.sticky.checked,
          allowAutoEffort: !!form.elements.allowAutoEffort.checked,
          savedAt: Date.now(),
        }),
      };
    }

    el('air-global-smart-close').onclick = () => dialog.close();
    el('air-global-smart-cancel').onclick = () => dialog.close();
    el('air-global-smart-reset').onclick = () => {
      loadIntoForm(defaultGlobalSmart());
      el('air-global-smart-error').textContent = '';
      context?.notice(t('airGlobalSmartResetDone'));
    };
    form.onsubmit = saveGlobalSmart;
    smartDialogCtrl = { loadIntoForm, renderExcludeList, readDraftForSave };
    return dialog;
  }

  function paintGlobalSmartForm(config) {
    ensureGlobalSmartDialog();
    smartDialogCtrl?.loadIntoForm(config);
  }

  function openGlobalSmartEditor() {
    const dialog = ensureGlobalSmartDialog();
    el('air-global-smart-error').textContent = '';
    paintGlobalSmartForm(globalSmartConfig);
    if (!dialog.open) dialog.showModal();
    refreshSmartAvailableClis(() => {
      if (dialog.open) smartDialogCtrl?.renderExcludeList();
    });
  }

  async function saveGlobalSmart(event) {
    event.preventDefault();
    const save = el('air-global-smart-save');
    const error = el('air-global-smart-error');
    const draftResult = smartDialogCtrl ? smartDialogCtrl.readDraftForSave() : { value: defaultGlobalSmart() };
    if (draftResult.error) {
      error.textContent = draftResult.error;
      return;
    }
    const next = draftResult.value;
    save.disabled = true;
    error.textContent = '';
    try {
      // 保存前先拉最新用户预设表，避免覆盖另一台设备刚保存的自定义预设。
      let userPresets = cachedUserPresets;
      try {
        const latest = await context.api('/api/run-config/presets');
        if (Array.isArray(latest?.presets)) {
          userPresets = latest.presets.filter(item => !isOfficialGlobalSmartPreset(item));
        }
      } catch (_) { /* keep cached list on transient read error */ }
      const result = await context.api('/api/run-config/presets', {
        presets: [next, ...userPresets],
      }, 'PUT');
      const savedList = Array.isArray(result?.presets) ? result.presets : [];
      const savedOfficial = savedList.find(isOfficialGlobalSmartPreset) || next;
      cachedUserPresets = savedList.filter(item => !isOfficialGlobalSmartPreset(item));
      globalSmartConfig = normalizeGlobalSmart(savedOfficial);
      syncOfficialOverrideCache(globalSmartConfig);
      renderDefaults();
      el('air-global-smart-dialog').close();
      context.notice(t('airGlobalSmartSaved'));
    } catch (reason) {
      error.textContent = reason.message || t('airProviderFailed');
    } finally {
      save.disabled = false;
    }
  }

  function renderDefaults() {
    const panel = el('air-provider-defaults');
    if (!panel) return;
    const badge = button(`⚡ ${t('airProviderDefaultsSmartBadge')}`, openGlobalSmartEditor, 'air-provider-defaults-badge');
    badge.id = 'air-global-smart-trigger';
    const chips = make('div', null, 'air-provider-smart-chips');
    chips.append(
      make('span', smartPreferenceLabel(globalSmartConfig.smartPreference), 'air-provider-smart-chip is-accent'),
      make('span', smartEvaluatorLabel(globalSmartConfig.evaluator), 'air-provider-smart-chip'),
    );
    if (globalSmartConfig.excludedProviders.length) {
      chips.append(make('span', t('airGlobalSmartExcludeCount', { count: globalSmartConfig.excludedProviders.length }), 'air-provider-smart-chip is-warn'));
    }
    if (globalSmartConfig.evaluator !== 'local' && globalSmartConfig.customRules.trim()) {
      chips.append(make('span', t('airGlobalSmartHasRules'), 'air-provider-smart-chip'));
    }
    const editBtn = button(t('airGlobalSmartConfigure'), openGlobalSmartEditor, 'air-provider-smart-edit-btn');
    editBtn.id = 'air-global-smart-edit';
    panel.replaceChildren(
      badge,
      chips,
      editBtn,
      make('p', t('airProviderDefaultsSmartHint'), 'air-provider-defaults-hint'),
    );
  }

  function routeCategoryOf(item) {
    if (!item) return 'apikey';
    if (item.virtual) return 'virtual';
    const isTerminal = item.id === `${item.appType}-official` && !item.officialAccountId;
    if (item.officialAccountId || isTerminal) return 'account';
    return 'apikey';
  }

  function syncProtocolVisibility() {
    const agyTab = document.querySelector('.air-provider-tab[data-protocol="agy"]');
    if (agyTab) agyTab.hidden = !agyState;
    if (activeProtocol === 'agy' && !agyState) {
      activeProtocol = 'all';
      document.querySelectorAll('.air-provider-tab').forEach(item => item.classList.toggle('active', item.dataset.protocol === activeProtocol));
    }
    const grid = el('air-provider-cards');
    if (grid) grid.hidden = activeProtocol === 'agy';
    const agyPanel = el('air-provider-agy-accounts');
    if (agyPanel) agyPanel.hidden = !agyState || (activeProtocol !== 'all' && activeProtocol !== 'account' && activeProtocol !== 'agy');
  }

  function updateTabCounts() {
    const cards = data ? [...data.providers, ...data.disabledProviders] : [];
    const agyCount = agyState ? (agyState.accounts.length + 1) : 0;
    const accountCards = cards.filter(item => routeCategoryOf(item) === 'account').length;
    const apikeyCards = cards.filter(item => routeCategoryOf(item) === 'apikey').length;
    const virtualCards = cards.filter(item => routeCategoryOf(item) === 'virtual').length;
    const counts = {
      all: cards.length + agyCount,
      account: accountCards + agyCount,
      apikey: apikeyCards,
      virtual: virtualCards,
      agy: agyCount,
    };
    document.querySelectorAll('.air-provider-tab').forEach(tab => {
      const badge = tab.querySelector('.air-provider-tab-count');
      const value = counts[tab.dataset.protocol];
      if (badge && Number.isFinite(value)) badge.textContent = String(value);
    });
    const sceneCount = el('air-scene-accounts-count');
    if (sceneCount) sceneCount.textContent = String(counts.all);
  }

  function renderCards() {
    const grid = el('air-provider-cards');
    if (!grid || !data) return;
    el('air-provider-count').textContent = t('airProviderCount', {
      routes: data.providers.length,
      credentials: data.providers.filter(item => item.hasToken || item.isOfficial).length,
    });
    updateTabCounts();
    syncProtocolVisibility();
    if (activeProtocol === 'agy') return;
    const cards = [...data.providers, ...data.disabledProviders];
    const rows = activeProtocol === 'all' ? cards : cards.filter(item => routeCategoryOf(item) === activeProtocol);
    grid.replaceChildren(...rows.map(renderProviderCard));
    if (!rows.length && !(activeProtocol === 'account' && agyState)) {
      grid.append(make('p', t('airProviderEmptyProtocol'), 'admin-empty'));
    }
  }

  function setProtocol(value) {
    activeProtocol = value;
    document.querySelectorAll('.air-provider-tab').forEach(item => item.classList.toggle('active', item.dataset.protocol === value));
    syncProtocolVisibility();
    renderCards();
  }

  async function speedTest(provider, control) {
    control.disabled = true; control.textContent = t('airProviderSpeedTesting');
    try {
      const result = await context.api(`/api/providers/${encodeURIComponent(provider.appType)}/${encodeURIComponent(provider.id)}/speedtest`, {}, 'POST');
      latency.set(provider.id, result.ok ? `${result.ms} ms` : `${t('airProviderFailed')}${result.status ? ` ${result.status}` : ''}`);
    } catch (error) { latency.set(provider.id, `${t('airProviderFailed')}${error.status ? ` ${error.status}` : ''}`); }
    renderCards();
  }

  const refKey = kind => kind.replace(/(^|_)([a-z])/g, (_, __, c) => c.toUpperCase());

  // Match the references returned by the target machine, including saved CLI profiles.
  function showReferences(provider, refs, failed) {
    const dialog = make('dialog', null, 'provider-dialog service-dialog air-provider-refs-dialog');
    const form = make('form'); form.method = 'dialog';
    const head = make('div', null, 'section-heading');
    const title = make('div');
    title.append(make('span', t('airAdminPanelProvider'), 'eyebrow'), make('h2', t('airProviderInUseTitle', { name: displayName(provider), count: refs.count })));
    head.append(title, button('×', () => dialog.close()));
    const canForce = refs.forceable && !failed;
    const bodyKey = failed ? 'airProviderInUseDetachFailed' : canForce ? 'airProviderInUseBody' : 'airProviderInUseManual';
    form.append(head, make('p', t(bodyKey)));
    for (const kind of refs.kinds) {
      const items = refs.items.filter(item => item.kind === kind);
      const group = make('section', null, 'air-provider-ref-group');
      const groupHead = make('header');
      groupHead.append(make('strong', `${t(`airProviderRefKind${refKey(kind)}`)} · ${items.length}`));
      if (!['session', 'other'].includes(kind)) {
        groupHead.append(make('small', t(`airProviderRefEffect${refKey(kind)}`)));
      }
      const list = make('ul');
      for (const item of items) {
        const row = make('li');
        const label = make(item.sessionId ? 'a' : 'span', item.title);
        label.title = item.title;
        if (item.sessionId) {
          label.href = `/chat.html?session=${encodeURIComponent(item.sessionId)}`;
          label.target = '_blank';
          label.rel = 'noopener';
        }
        row.append(label);
        if (item.error || (item.detail && item.detail !== item.title)) row.append(make('code', item.error || item.detail));
        list.append(row);
      }
      group.append(groupHead, list); form.append(group);
    }
    if (canForce && refs.items.some(item => item.sessionId)) form.append(make('p', t('airProviderInUseRunningWarn'), 'air-provider-ref-warn'));
    const actions = make('div', null, 'schedule-form-actions');
    actions.append(button(t('airProviderInUseCancel'), () => dialog.close()));
    if (canForce) {
      actions.append(button(t('airProviderForceDelete'), async (event) => {
        event.currentTarget.disabled = true;
        dialog.close();
        await deleteProvider(provider, true);
      }, 'danger'));
    }
    form.append(actions); dialog.append(form);
    dialog.onclose = () => dialog.remove();
    document.body.append(dialog); dialog.showModal();
  }

  async function deleteProvider(provider, force) {
    const path = `/api/providers/${encodeURIComponent(provider.appType)}/${encodeURIComponent(provider.id)}${force ? '?force=1' : ''}`;
    try {
      const result = await context.api(path, undefined, 'DELETE');
      const detached = Array.isArray(result.detached) ? result.detached : [];
      const deferred = detached.filter(item => item && item.deferred).length;
      context.notice(result.forced
        ? `${t('airProviderForceDeleted', { name: displayName(provider), count: detached.length })}${deferred ? t('airProviderForceDeletedDeferred', { count: deferred }) : ''}`
        : t('airProviderDeleted', { name: displayName(provider) }));
      await load();
    } catch (error) {
      const refs = catalogApi.deleteReferenceDisplayData(error);
      if (refs.count && (error.code === 'PROVIDER_IN_USE' || error.code === 'PROVIDER_DETACH_FAILED')) {
        context.notice('');
        showReferences(provider, refs, error.code === 'PROVIDER_DETACH_FAILED');
        if (error.code === 'PROVIDER_DETACH_FAILED') await load();
        return;
      }
      context.notice(`${error.message}${refs.count ? t('airProviderStillReferenced', { items: refs.items.map(item => item.title).join(t('airProviderListSeparator')) }) : ''}`);
    }
  }

  async function removeProvider(provider) {
    if (!confirm(t('airProviderDeleteConfirm', { name: displayName(provider) }))) return;
    await deleteProvider(provider, false);
  }

  // ── 批量迁移会话 ───────────────────────────────────────────────────────────
  //
  // 把「主线路绑在这条线路上的所有会话」一次搬到另一条兼容线路上。服务端契约
  // （src/provider-reassign.js，与 AI 配置弹窗同一套 PATCH）：
  //   POST .../reassign-sessions {}                             → 列出会话 + 兼容目标
  //   POST .../reassign-sessions {targetProviderId, dryRun:true} → 逐会话预演
  //   POST .../reassign-sessions {targetProviderId}              → 真迁移
  // Auto 选择会话不会被搬（单会话 PATCH 会顺手退出 Auto），子任务/默认线路也不动，
  // 服务端只把它们计入 otherReferences —— 弹层里照实说明。
  const reassignReasonKeys = {
    auto_selection: 'airProviderReassignReasonAutoSelection',
    cli_incompatible: 'airProviderReassignReasonCliIncompatible',
    system_session: 'airProviderReassignReasonSystemSession',
    patch_rejected: 'airProviderReassignReasonPatchRejected',
  };
  const reassignReason = item => (item.reason
    ? t(reassignReasonKeys[item.reason] || 'airProviderReassignReasonUnknown')
    : '');

  function openReassign(provider) {
    const path = `/api/providers/${encodeURIComponent(provider.appType)}/${encodeURIComponent(provider.id)}/reassign-sessions`;
    const dialog = make('dialog', null, 'provider-dialog service-dialog air-provider-refs-dialog');
    const form = make('form'); form.method = 'dialog';
    const head = make('div', null, 'section-heading');
    const title = make('div');
    title.append(make('span', t('airAdminPanelProvider'), 'eyebrow'),
      make('h2', t('airProviderReassignTitle', { name: displayName(provider) })));
    head.append(title, button('×', () => dialog.close()));
    const host = make('div');
    const error = make('p', null, 'air-provider-ref-warn');
    const actions = make('div', null, 'schedule-form-actions');
    const confirm = button(t('airProviderReassignConfirm'), () => apply(), 'primary');
    confirm.disabled = true;
    actions.append(button(t('airProviderReassignClose'), () => dialog.close()), confirm);
    form.append(head, make('p', t('airProviderReassignIntro')), host, error, actions);
    dialog.append(form);
    dialog.onclose = () => dialog.remove();
    document.body.append(dialog);
    dialog.showModal();

    let plan = null;
    let preview = null;
    let target = '';

    function group(titleText, rows, options = {}) {
      const section = make('section', null, 'air-provider-ref-group');
      const header = make('header');
      header.append(make('strong', `${titleText} · ${rows.length}`));
      if (options.note) header.append(make('small', options.note));
      const list = make('ul');
      for (const row of rows) {
        const item = make('li');
        item.append(make('span', row.label));
        if (row.detail) item.append(make('code', row.detail));
        list.append(item);
      }
      section.append(header, list);
      return section;
    }

    function sessionDetail(session) {
      const bits = [cliName(session.cli)];
      if (session.model) bits.push(session.model);
      return bits.join(' · ');
    }

    // 目标下拉：只列服务端算过「至少有一个会话搬得过去」的线路。选项里带上
    // 可迁移/将跳过的条数，用户不用点开就知道这条目标会漏掉谁。
    function targetPicker() {
      const label = make('label');
      label.append(make('span', t('airProviderReassignTargetLabel')));
      const select = make('select');
      const placeholder = make('option', plan.targets.length
        ? t('airProviderReassignTargetPlaceholder') : t('airProviderReassignNoTargets'));
      placeholder.value = ''; select.append(placeholder);
      for (const item of plan.targets) {
        // 目标线路有余量缓存就挂在选项后面，挑目标时顺带看清还剩多少。
        const targetProvider = data?.providers.find(entry => entry.id === item.id && entry.appType === provider.appType);
        const limitText = targetProvider?.limit ? resolveLimit(targetProvider)?.text : '';
        const option = make('option', t('airProviderReassignTargetOption', {
          name: item.name, count: item.compatibleSessions,
        }) + (limitText ? ` · ${limitText}` : ''));
        option.value = item.id;
        if (item.skippedSessions) option.title = t('airProviderReassignTargetSkip', { count: item.skippedSessions });
        select.append(option);
      }
      select.value = target;
      select.disabled = !plan.targets.length;
      select.onchange = async () => {
        target = select.value;
        preview = null;
        if (target) {
          try { preview = await context.api(path, { targetProviderId: target, dryRun: true }, 'POST'); }
          catch (reason) { setError(t('airProviderReassignFailed', { message: reason.message })); }
        }
        render();
      };
      label.append(select);
      return label;
    }

    function setError(message) { error.textContent = message || ''; }

    function render() {
      host.replaceChildren();
      if (!plan) { host.append(make('p', t('airProviderReassignLoading'), 'admin-empty')); return; }
      if (!plan.total) {
        host.append(make('p', t('airProviderReassignEmpty'), 'admin-empty'));
        confirm.disabled = true;
        return;
      }
      host.append(make('p', t('airProviderReassignCount', { count: plan.total })));
      const other = plan.otherReferences || {};
      const otherCount = (other.auto_candidate || 0) + (other.subagent || 0) + (other.default || 0) + (other.aux || 0);
      if (otherCount) host.append(make('p', t('airProviderReassignOtherRefs', { count: otherCount }), 'admin-empty'));
      const rows = (preview && preview.results
        ? preview.results.map(item => ({
          status: item.status,
          label: item.label,
          detail: [sessionDetail(item), item.modelReset
            ? t('airProviderReassignModelReset', {
              from: item.modelBefore || t('airProviderReassignModelDefault'),
              to: item.modelAfter || t('airProviderReassignModelDefault'),
            }) : ''].filter(Boolean).join(' · '),
        }))
        : plan.sessions.map(item => ({
          status: item.reason ? 'skipped' : 'bound',
          label: item.label,
          detail: item.reason ? reassignReason(item) : sessionDetail(item),
        })));
      host.append(group(t('airProviderReassignBoundTitle'), rows, { note: t('airProviderReassignModelNote') }));
      host.append(targetPicker());
      if (preview) {
        host.append(group(t('airProviderReassignWillSwitch'),
          rows.filter(item => item.status === 'switched'), {
            note: preview.deferred ? t('airProviderReassignDeferredCount', { count: preview.deferred }) : '',
          }));
        host.append(group(t('airProviderReassignWillSkip'), rows.filter(item => item.status === 'skipped')));
      }
      if (plan.truncated) host.append(make('p', t('airProviderReassignTruncated', { count: plan.sessions.length }), 'admin-empty'));
      confirm.disabled = !target;
    }

    async function apply() {
      if (!target) return;
      confirm.disabled = true;
      setError('');
      try {
        const result = await context.api(path, { targetProviderId: target }, 'POST');
        const skipped = result.results.filter(item => item.status === 'skipped');
        dialog.close();
        context.notice(`${t('airProviderReassignDone', {
          count: result.switched, skipped: result.skipped,
        })}${result.deferred ? t('airProviderReassignDoneDeferred', { count: result.deferred }) : ''}`
          + (skipped.length ? ` · ${t('airProviderReassignSkippedList', {
            items: skipped.map(item => `${item.label}(${reassignReason(item) || t('airProviderReassignReasonUnknown')})`).join(t('airProviderListSeparator')),
          })}` : ''));
        await load();
      } catch (reason) {
        confirm.disabled = false;
        setError(t('airProviderReassignFailed', { message: reason.message }));
      }
    }

    render();
    context.api(path, { dryRun: true }, 'POST')
      .then(result => { plan = result; render(); })
      .catch(reason => {
        plan = { total: 0, results: [], targets: [], sessions: [], otherReferences: {} };
        setError(t('airProviderReassignFailed', { message: reason.message }));
        render();
      });
  }

  // ── 同步到本地终端（委托给 public/air-provider-local-cli.js） ────────────────
  async function loadLocalCli() {
    try {
      localCli = await context.api('/api/providers/local-cli');
    } catch (_) {
      localCli = null;
    }
    renderLocalCliBar();
    if (data) renderCards();
  }

  function setScene(scene) {
    activeScene = ['accounts', 'terminal', 'usage'].includes(scene) ? scene : 'accounts';
    localCliApi()?.syncSceneSelection?.(activeScene);
  }

  function applyViewMode(nextMode, persist = false) {
    viewMode = nextMode === 'expert' ? 'expert' : 'simple';
    if (persist) {
      try { root.localStorage?.setItem(VIEW_MODE_KEY, viewMode); } catch (_) {}
    }
    localCliApi()?.syncViewModeDom?.(isExpertView());
  }

  function renderLocalCliBar() {
    localCliApi()?.renderBar(el('air-local-cli-grid'), {
      data,
      localCli,
      agyState,
      cliName,
      displayName,
      onReset: resetLocalCli,
      onSync: syncToTerminal,
      onActivateAgy: activateAgyAccount,
      onDeactivateAgy: deactivateAgyAccount,
    });
    localCliApi()?.updateTerminalSceneBadge?.(localCli, agyState);
  }

  function resetLocalCli(cli, appType) {
    return localCliApi()?.resetLocalCli(cli, appType, {
      context,
      localCli,
      cliName,
      reload: loadLocalCli,
    });
  }

  function syncToTerminal(provider, options = {}) {
    return localCliApi()?.syncToTerminal(provider, options, {
      context,
      localCli,
      cliName,
      displayName,
      reload: loadLocalCli,
    });
  }

  async function importProviders(closeDialogOnDone = false) {
    const control = el('air-provider-import');
    if (control) control.disabled = true;
    try {
      const result = await context.api('/api/providers/import', {}, 'POST');
      if (closeDialogOnDone) el('air-provider-dialog')?.close();
      context.notice(t('airProviderSyncDone', { imported: result.imported, updated: result.updated }));
      await load();
    } catch (error) { context.notice(error.message); }
    finally { if (control) control.disabled = data?.ccSwitchStatus?.available === false; }
  }

  function renderShell() {
    bindMoreMenuCloser();
    const page = make('div', null, `air-provider-page${isExpertView() ? ' is-expert-view' : ''}`);

    // 顶部分场景 Tab 栏 + 小白/专家视图切换开关（布局构造委托给 air-provider-local-cli.js）
    const sceneBar = localCliApi()?.renderSceneBar?.({
      isExpertView,
      onSelectScene: setScene,
      onToggleViewMode: () => applyViewMode(isExpertView() ? 'simple' : 'expert', true),
    }) || make('div', null, 'air-provider-scene-bar');

    // ── Scene 1：我的 AI 与线路 ────────────────────────────────────────────
    const accountsScene = make('div', null, 'air-provider-scene-panel');
    accountsScene.dataset.scenePanel = 'accounts';

    // Stage 1 · 新对话默认怎么选 AI？（点击打开原有统一全局智能设置弹窗）
    const hero = make('section', null, 'air-provider-hero');
    const heroHead = make('div', null, 'air-provider-hero-head');
    const heroCopy = make('div', null, 'air-provider-hero-copy');
    heroCopy.append(
      make('span', t('airAdminPanelProvider'), 'eyebrow'),
      make('h3', t('airProviderDefaultsQuestion')),
    );
    const count = make('strong', t('airProviderLoadingCount'), 'air-provider-count-pill');
    count.id = 'air-provider-count';
    heroHead.append(heroCopy, count);
    const defaultsBody = make('div', null, 'air-provider-defaults');
    defaultsBody.id = 'air-provider-defaults';
    hero.append(heroHead, defaultsBody);

    // Stage 2 · 我的线路主舞台：按人话分类筛选 + 零功能丢失的清晰卡片
    const stage = make('section', null, 'air-provider-stage');
    const stageHead = make('div', null, 'air-provider-stage-head');
    const stageCopy = make('div', null, 'air-provider-stage-copy');
    stageCopy.append(make('h3', t('airProviderStageRoutesTitle')), make('p', t('airProviderStageRoutesDesc')));
    stageHead.append(stageCopy);
    const toolbar = make('div', null, 'air-provider-toolbar');
    const tabs = make('div', null, 'air-provider-tabs');
    for (const [value, label] of protocols) {
      const tab = button('', () => setProtocol(value), 'air-provider-tab');
      tab.dataset.protocol = value;
      tab.append(make('span', label), make('span', '0', 'air-provider-tab-count'));
      tabs.append(tab);
    }
    toolbar.append(tabs);
    const cards = make('div', null, 'air-provider-cards'); cards.id = 'air-provider-cards';
    const agySection = agyAccountsPanel();
    stage.append(stageHead, toolbar, cards, agySection);
    accountsScene.append(hero, stage);

    // ── Scene 2：电脑终端同步（进阶） ──────────────────────────────────────
    const terminalScene = make('div', null, 'air-provider-scene-panel');
    terminalScene.dataset.scenePanel = 'terminal';
    const localCliPanel = localCliApi()?.renderPanel() || make('section', null, 'air-local-cli-panel');
    terminalScene.append(localCliPanel);

    // ── Scene 3：用量与分享（保留原有完整用量面板 + 对外共享记录） ──────────
    const usageScene = make('div', null, 'air-provider-scene-panel');
    usageScene.dataset.scenePanel = 'usage';
    const sharePanel = localCliApi()?.renderSharePanel?.({
      onImport: () => root.MultiCCAirProviderAdvanced?.openImport(context),
      onOpenRecords: () => root.MultiCCAirProviderAdvanced?.openShareRecords(context),
    }) || make('section', null, 'admin-panel air-provider-share-panel');
    usageScene.append(sharePanel);

    page.append(sceneBar, accountsScene, terminalScene, usageScene);
    el('admin-content').replaceChildren(page);
    renderDefaults();
    renderLocalCliBar();
    void loadGlobalSmart();
    void loadAgyAccounts();
    setProtocol(activeProtocol);
    // 用量统计保持原 MultiCCAirUsage 完整口径，渲染后归位进「用量与分享」场景页。
    void root.MultiCCAirUsage?.render(page, context);
    const renderedUsage = page.querySelector('.air-usage');
    if (renderedUsage) usageScene.insertBefore(renderedUsage, sharePanel);
    setScene(activeScene);
    if (pendingConnection) {
      const target = pendingConnection;
      pendingConnection = '';
      openEditor(null, { view: target });
    }
  }

  async function load() {
    const grid = el('air-provider-cards');
    if (grid) grid.replaceChildren(make('p', t('airProviderLoadingList'), 'admin-empty'));
    try {
      data = catalogApi.normalizeCatalog(await context.api('/api/providers'));
      root._providerData = data; // manage-provider-relay.js 的 shareRelayProvider 只认这个裸全局
      renderDefaults(); renderCards();
      syncHubAvailability();
      void loadLocalCli();
      void loadTrend();
    } catch (error) {
      if (grid) grid.replaceChildren(make('p', t('airProviderLoadFailed', { message: error.message }), 'admin-empty error'));
    }
  }

  // 余量走势与线路列表分开拉：趋势接口不可用（旧服务端 / 无原生内核）时
  // 只是没有曲线，线路页照常显示。
  async function loadTrend() {
    try {
      trend = root.MultiCCProviderTrend?.normalizeResponse(
        await context.api('/api/providers/limit-history?range=24h&points=40'),
      ) || null;
      if (data && trend) renderCards();
    } catch (_) { trend = null; }
  }

  function render(nextContext) {
    context = nextContext;
    ensureDialog();
    renderShell();
    void load();
  }

  // 兼容旧入口与深链：原先的「更多连接方式」已统一收进「新增 Provider」弹窗。
  function toggleAdvanced(section) {
    openEditor(null, { view: section === 'device' ? 'device' : 'native' });
  }

  // ── Antigravity (agy) 多账号管理面板 ────────────────────────────────────────
  // agy 使用独立 HOME（~/.gemini）隔离多账号，不在 Claude/Codex provider 表中；
  // 若服务端未开启 `/api/agy/accounts`（旧前门或无 agy 夹具），面板保持隐藏。
  let agyState = null;

  function agyAccountsPanel() {
    const panel = make('section', null, 'admin-panel air-agy-panel');
    panel.id = 'air-provider-agy-accounts';
    panel.hidden = true;
    const head = make('div', null, 'admin-panel-head');
    const titleWrap = make('div');
    titleWrap.append(make('h3', t('airOfficialAcctAgySection')), make('p', t('airOfficialAcctAgySectionHint')));
    const actions = make('div', null, 'air-agy-head-actions');
    actions.id = 'air-provider-agy-actions';
    actions.append(
      button(t('airOfficialAcctAgyLoginOwn'), () => void loginOwnAgyAccount(), 'primary'),
      button(t('airOfficialAcctAgyShareOut'), () => void shareOwnAgyAccount('choose')),
      button(t('airOfficialAcctAgyImportCode'), () => openAgyCodeImport('')),
    );
    head.append(titleWrap, actions);
    const list = make('div', null, 'air-agy-list');
    list.id = 'air-provider-agy-list';
    panel.append(head, list);
    return panel;
  }

  function renderAgyAccounts() {
    const panel = el('air-provider-agy-accounts');
    const host = el('air-provider-agy-list');
    syncHubAvailability();
    updateTabCounts();
    renderLocalCliBar();
    if (!panel || !host) return;
    syncProtocolVisibility();
    if (!agyState) return;
    const actionsEl = el('air-provider-agy-actions');
    if (actionsEl) {
      actionsEl.querySelector('[data-agy-mutagen]')?.remove();
      const mut = agyState.mutagen;
      if (mut && mut.installed) {
        const badge = make('span', t('airOfficialAcctAgyMutagenReady', { version: mut.version || mut.targetVersion || '' }), 'default');
        badge.dataset.agyMutagen = '1';
        actionsEl.append(badge);
      } else {
        const installBtn = button(t('airOfficialAcctAgyMutagenInstall'), () => void installAgyMutagen(installBtn));
        installBtn.dataset.agyMutagen = '1';
        actionsEl.append(installBtn);
      }
    }
    const rows = [];
    if (isAgyCliMissing()) {
      rows.push(buildAgyCliMissingBanner());
    }
    const local = agyState.local || { loggedIn: false };
    const localInUse = !agyState.active && !local.disabled;
    const localRow = make('div', null, 'air-agy-row is-local');
    localRow.dataset.agyAccount = 'local';
    localRow.append(make('strong', t('airOfficialAcctAgyLocal')));
    localRow.append(make('span', local.loggedIn
      ? (local.email ? `${t('airOfficialAcctSignedIn')} · ${local.email}` : t('airOfficialAcctSignedIn'))
      : `${t('airOfficialAcctSignedOut')} · ${t('airOfficialAcctAgyNoLocal')}`));
    if (local.disabled) localRow.append(make('span', t('airProviderDisabled')));
    else if (localInUse) localRow.append(make('span', t('airOfficialAcctAgyLocalActive'), 'default'));
    const localOps = make('div', null, 'air-agy-ops');
    localOps.append(localLoginButton('agy', local.disabled === true));
    if (!localInUse && !local.disabled) localOps.append(button(t('airOfficialAcctAgyUseLocal'), () => void deactivateAgyAccount()));
    if (localOps.childElementCount) localRow.append(localOps);
    rows.push(localRow);
    if (!agyState.accounts.length) {
      rows.push(make('p', t('airOfficialAcctAgyEmpty'), 'admin-empty'));
    }
    for (const account of agyState.accounts) {
      const isRemote = account.kind === 'remote' && account.remote;
      const row = make('div', null, 'air-agy-row');
      row.dataset.agyAccount = account.id;
      const label = account.label || t('airOfficialAcctAgyAccount', { id: account.id.slice(0, 6) });
      row.append(make('strong', label));
      const isRelay = isRemote && account.remote.transport === 'relay';
      if (isRelay) {
        let relayHost = account.remote.relayBaseUrl || '';
        try { relayHost = new URL(relayHost).host; } catch (_) {}
        row.append(make('span', [t('airOfficialAcctAgyRelayBadge'), relayHost].filter(Boolean).join(' · ')));
        row.append(make('span', t('airOfficialAcctAgyHostEgressManaged'), 'default'));
      } else if (isRemote) {
        const modeText = account.remote.fileMode === 'remote_mcp'
          ? t('airOfficialAcctAgyRemoteModeMcp')
          : t('airOfficialAcctAgyRemoteModeMutagen');
        const hostPart = account.remote.hostAccountId
          ? `Host · ${account.remote.hostAccountLabel || account.remote.hostAccountId.slice(0, 8)}`
          : '';
        const hostEgressText = account.remote.hostEgressProfile
          ? `🌐 ${account.remote.hostEgressProfile} (Host)`
          : t('airOfficialAcctAgyHostEgressManaged');
        row.append(make('span', [t('airOfficialAcctAgyRemoteBadge'), hostPart, account.remote.sshTarget, modeText].filter(Boolean).join(' · ')));
        row.append(make('span', hostEgressText, 'default'));
      } else {
        const statusText = account.loggedIn
          ? [t('airOfficialAcctSignedIn'), account.email, account.expiresAt && account.expiresAt <= Date.now() ? t('airOfficialAcctAgyExpired') : ''].filter(Boolean).join(' · ')
          : t('airOfficialAcctSignedOut');
        row.append(make('span', statusText));
        if (account.egressBinding && account.egressBinding.profileId) {
          row.append(make('span', `🌐 ${account.egressBinding.profileId}`, 'default'));
        }
      }
      if (account.active) row.append(make('span', t('airOfficialAcctActive'), 'default'));
      const ops = make('div', null, 'air-agy-ops');
      if (!account.active) ops.append(button(t('airOfficialAcctActivate'), () => void activateAgyAccount(account.id)));
      if (isRelay) {
        ops.append(
          button(t('airOfficialAcctAgyRemoteTest'), () => void testRemoteAgyAccount(account.id)),
          button(t('airOfficialAcctAgyRelayCopyCode'), () => {
            root.MultiCCAirProviderAdvanced?.prepare(context);
            root.copyAgyRelayImportCode?.(account.id);
          }),
        );
      } else if (isRemote) {
        ops.append(button(t('airOfficialAcctAgyRemoteTest'), () => void testRemoteAgyAccount(account.id)));
      } else {
        if (account.loggedIn) {
          ops.append(
            // 账号行只保留一个「分享」按钮，弹窗里再选 Remote MCP（默认）/ Mutagen。
            button(t('airOfficialAcctAgyShare'), () => {
              root.MultiCCAirProviderAdvanced?.prepare(context);
              root.chooseAgyShare?.(account.id, label);
            }, 'primary'),
            button(t('airOfficialAcctAgyRelogin'), () => void startRemoteAgyLogin(account.id, label)),
            button(t('airOfficialAcctAgyEditEgress'), () => editAgyAccountEgress(account)),
          );
        } else {
          ops.append(
            button(t('airOfficialAcctAgyWebLogin'), () => void startRemoteAgyLogin(account.id, label), 'primary'),
            button(t('airOfficialAcctAgyEditEgress'), () => editAgyAccountEgress(account)),
          );
        }
      }
      ops.append(button(t('airOfficialAcctDelete'), () => void deleteAgyAccount(account.id), 'danger'));
      row.append(ops);
      rows.push(row);
    }
    host.replaceChildren(...rows);
  }

  const AGY_DEFAULT_INSTALL_CMD = 'curl -fsSL https://antigravity.google/cli/install.sh | bash';

  function agyInstallCommand(explicit) {
    return explicit || agyState?.cli?.installCommand || AGY_DEFAULT_INSTALL_CMD;
  }

  function isAgyCliMissing() {
    return !!(agyState && agyState.cli && agyState.cli.installed === false);
  }

  function isAgyNotInstalledError(error) {
    return !!(error && (error.code === 'agy_not_installed' || error.details?.code === 'agy_not_installed'));
  }

  function copyAgyInstallCommand(cmd) {
    if (navigator.clipboard && window.isSecureContext !== false) {
      navigator.clipboard.writeText(cmd).then(
        () => context?.notice(t('airOfficialAcctAgyCliCmdCopied')),
        () => context?.notice(t('airOfficialAcctSigninCopyFailed')),
      );
    }
  }

  async function runAgyCliInstall({ onProgress, onDone, onError } = {}) {
    const notify = (msg, log) => { if (typeof onProgress === 'function') onProgress(msg, log || ''); };
    notify(t('airOfficialAcctAgyCliInstalling'), '');
    let jobId = null;
    try {
      const started = await context.api('/api/cli/agy/install', {}, 'POST');
      if (started && started.alreadyInstalled) {
        await loadAgyAccounts();
        if (typeof onDone === 'function') onDone();
        return true;
      }
      jobId = started && started.jobId;
    } catch (error) {
      if (error && (error.jobId || error.details?.jobId)) {
        jobId = error.jobId || error.details.jobId;
      } else {
        const msg = (error && error.message) || 'unknown';
        if (typeof onError === 'function') onError(msg, '');
        return false;
      }
    }
    if (!jobId) {
      if (typeof onError === 'function') onError('missing jobId', '');
      return false;
    }
    const deadline = Date.now() + 8 * 60 * 1000;
    while (Date.now() < deadline) {
      let job = null;
      try {
        const res = await context.api(`/api/cli/install-status/${encodeURIComponent(jobId)}`);
        job = res && res.job;
      } catch (_) {
        job = null;
      }
      if (job) {
        if (job.status === 'done') {
          await loadAgyAccounts();
          if (typeof onDone === 'function') onDone(job.logTail || '');
          return true;
        }
        if (job.status === 'error') {
          const detail = [job.logTail, job.hint].filter(Boolean).join('\n\n');
          if (typeof onError === 'function') onError(job.error || 'install failed', detail);
          return false;
        }
        notify(t('airOfficialAcctAgyCliInstalling'), job.logTail || '');
      }
      await new Promise(resolve => setTimeout(resolve, 1500));
    }
    if (typeof onError === 'function') onError(t('airCliUpdateTimeout'), '');
    return false;
  }

  function buildAgyCliMissingBanner(noticeText) {
    const cmd = agyInstallCommand();
    const box = make('div');
    box.dataset.agyCliMissing = '1';
    box.style.cssText = 'border:1px solid rgba(210,153,34,.55);background:rgba(210,153,34,.08);border-radius:10px;padding:10px 12px;display:flex;flex-direction:column;gap:8px;font-size:12px';
    const msg = make('div', noticeText || t('airOfficialAcctAgyCliMissingBanner'));
    msg.style.cssText = 'color:#b45309;line-height:1.6;font-weight:500';
    const row = make('div');
    row.style.cssText = 'display:flex;gap:6px;align-items:center;flex-wrap:wrap';
    const code = make('code', cmd);
    code.style.cssText = 'flex:1;min-width:180px;overflow-x:auto;white-space:nowrap;user-select:all;padding:5px 8px;border:1px solid var(--line, #d8e5f2);border-radius:6px;font-size:11px;background:var(--surface, #fff)';
    const logEl = make('pre');
    logEl.hidden = true;
    logEl.style.cssText = 'margin:0;padding:8px;max-height:140px;overflow:auto;font-size:11px;line-height:1.45;border-radius:6px;background:rgba(15,23,42,.06);white-space:pre-wrap;word-break:break-word';
    const statusEl = make('div');
    statusEl.hidden = true;
    statusEl.style.cssText = 'font-size:12px;line-height:1.5';
    const installBtn = button(t('airOfficialAcctAgyCliInstall'), async () => {
      installBtn.disabled = true;
      installBtn.textContent = t('airOfficialAcctAgyCliInstalling');
      statusEl.hidden = false;
      statusEl.style.color = '#b45309';
      statusEl.textContent = t('airOfficialAcctAgyCliInstalling');
      await runAgyCliInstall({
        onProgress: (text, log) => {
          statusEl.textContent = text;
          if (log) { logEl.hidden = false; logEl.textContent = log; logEl.scrollTop = logEl.scrollHeight; }
        },
        onDone: () => {
          statusEl.style.color = '#15803d';
          statusEl.textContent = t('airOfficialAcctAgyCliInstalled');
          context?.notice(t('airOfficialAcctAgyCliInstalled'));
          box.style.borderColor = 'rgba(21,128,61,.45)';
          box.style.background = 'rgba(21,128,61,.08)';
          msg.style.color = '#15803d';
          msg.textContent = t('airOfficialAcctAgyCliInstalled');
          installBtn.hidden = true;
        },
        onError: (errMsg, detail) => {
          installBtn.disabled = false;
          installBtn.textContent = t('airOfficialAcctAgyCliInstall');
          statusEl.style.color = '#d1242f';
          statusEl.textContent = t('airOfficialAcctAgyCliInstallFailed', { message: errMsg });
          if (detail) { logEl.hidden = false; logEl.textContent = detail; logEl.scrollTop = logEl.scrollHeight; }
          context?.notice(t('airOfficialAcctAgyCliInstallFailed', { message: errMsg }));
        },
      });
    }, 'primary');
    const copyBtn = button(t('airOfficialAcctAgyCliCopyCmd'), () => copyAgyInstallCommand(cmd));
    row.append(installBtn, copyBtn, code);
    box.append(msg, row, statusEl, logEl);
    return box;
  }

  function openAgyCliInstallModal(onInstalled, explicitCmd) {
    const cmd = agyInstallCommand(explicitCmd);
    const overlay = make('div');
    overlay.style.cssText = 'position:fixed;inset:0;background:rgba(15,23,42,.55);z-index:10000;display:flex;align-items:center;justify-content:center;padding:16px';
    const card = make('div', null, 'admin-panel');
    card.style.cssText = 'width:500px;max-width:94vw;padding:18px;display:flex;flex-direction:column;gap:10px;background:var(--surface, #fff)';
    const desc = make('p', t('airOfficialAcctAgyCliInstallDesc'));
    desc.style.cssText = 'margin:0;font-size:12px;line-height:1.6';
    const cmdRow = make('div');
    cmdRow.style.cssText = 'display:flex;gap:6px;align-items:center;min-width:0';
    const code = make('code', cmd);
    code.style.cssText = 'flex:1;min-width:0;white-space:nowrap;overflow-x:auto;user-select:all;padding:6px 8px;border:1px solid var(--line, #d8e5f2);border-radius:8px;font-size:12px';
    cmdRow.append(code, button(t('airOfficialAcctAgyCliCopyCmd'), () => copyAgyInstallCommand(cmd)));
    const statusEl = make('div');
    statusEl.style.cssText = 'font-size:12px;line-height:1.5';
    const logEl = make('pre');
    logEl.hidden = true;
    logEl.style.cssText = 'margin:0;padding:8px;max-height:160px;overflow:auto;font-size:11px;line-height:1.45;border-radius:8px;background:rgba(15,23,42,.06);white-space:pre-wrap;word-break:break-word';
    const close = () => overlay.remove();
    const foot = make('div', null, 'air-provider-card-actions');
    foot.style.justifyContent = 'flex-end';
    const continueBtn = button(t('airOfficialAcctAgyCliContinueLogin'), () => {
      close();
      if (typeof onInstalled === 'function') void onInstalled();
    }, 'primary');
    continueBtn.hidden = true;
    const installBtn = button(t('airOfficialAcctAgyCliInstall'), async () => {
      installBtn.disabled = true;
      installBtn.textContent = t('airOfficialAcctAgyCliInstalling');
      statusEl.style.color = '#b45309';
      statusEl.textContent = t('airOfficialAcctAgyCliInstalling');
      await runAgyCliInstall({
        onProgress: (text, log) => {
          statusEl.textContent = text;
          if (log) { logEl.hidden = false; logEl.textContent = log; logEl.scrollTop = logEl.scrollHeight; }
        },
        onDone: () => {
          statusEl.style.color = '#15803d';
          statusEl.textContent = t('airOfficialAcctAgyCliInstalled');
          installBtn.hidden = true;
          if (typeof onInstalled === 'function') continueBtn.hidden = false;
          context?.notice(t('airOfficialAcctAgyCliInstalled'));
        },
        onError: (errMsg, detail) => {
          installBtn.disabled = false;
          installBtn.textContent = t('airOfficialAcctAgyCliInstall');
          statusEl.style.color = '#d1242f';
          statusEl.textContent = t('airOfficialAcctAgyCliInstallFailed', { message: errMsg });
          if (detail) { logEl.hidden = false; logEl.textContent = detail; logEl.scrollTop = logEl.scrollHeight; }
        },
      });
    }, 'primary');
    foot.append(button(t('airOfficialAcctCancel'), close), installBtn, continueBtn);
    card.append(
      make('h3', t('airOfficialAcctAgyCliInstallTitle')),
      desc,
      make('div', t('airOfficialAcctAgyCliManualHint')),
      cmdRow,
      statusEl,
      logEl,
      foot,
    );
    overlay.append(card);
    overlay.onclick = e => { if (e.target === overlay) close(); };
    document.body.append(overlay);
  }

  function applyAgyResponse(payload) {
    if (!payload || !Array.isArray(payload.accounts)) return null;
    agyState = {
      accounts: payload.accounts.filter(item => item && /^[a-f0-9]{16}$/.test(String(item.id || ''))),
      active: payload.active || null,
      local: payload.local || null,
      mutagen: payload.mutagen || agyState?.mutagen || null,
      cli: payload.cli || agyState?.cli || null,
    };
    renderAgyAccounts();
    return agyState;
  }

  async function loadAgyAccounts() {
    try {
      const payload = await context.api('/api/agy/accounts');
      applyAgyResponse(payload);
    } catch (_) {
      agyState = null;
      renderAgyAccounts();
    }
  }
  root.MultiCCAgyAccountsReload = () => void loadAgyAccounts();

  function buildAgyEgressControl(preselect = '') {
    const wrap = make('div');
    wrap.style.cssText = 'display:flex;flex-direction:column;gap:4px';
    const select = document.createElement('select');
    select.style.cssText = 'width:100%;box-sizing:border-box;padding:7px 10px;border:1px solid var(--line, #d8e5f2);border-radius:8px';
    const hint = make('div', t('airProviderEgressBindingLoading'));
    hint.style.cssText = 'font-size:11px;color:#b45309;line-height:1.5';
    const openBtn = button(t('airProviderEgressOpenPlugin'), () => { if (root.open) root.open('/air?view=plugins', '_blank', 'noopener'); });
    openBtn.hidden = true;
    wrap.append(make('label', t('airProviderEgressSelectLabel')), select, make('div', t('airProviderEgressSelectBody')), hint, openBtn);
    let alive = true;
    const populate = async (keep) => {
      select.innerHTML = '';
      const off = document.createElement('option'); off.value = ''; off.textContent = t('airProviderEgressBindingOff');
      select.append(off);
      select.disabled = true;
      hint.hidden = false; hint.textContent = t('airProviderEgressBindingLoading'); openBtn.hidden = true;
      try {
        const pluginsPayload = await context.api('/api/plugins');
        const entry = ((pluginsPayload && pluginsPayload.plugins) || []).find(item => item && item.id === EGRESS_PLUGIN_ID);
        if (!alive) return;
        if (!entry || !entry.engine || !entry.engine.available) {
          hint.textContent = (entry && entry.engine && entry.engine.reason) || t('airProviderEgressBindingNoPlugin');
          openBtn.hidden = false;
          return;
        }
        const listed = await context.api(`/api/plugins/${EGRESS_PLUGIN_ID}/run`, { command: 'list', input: {} }, 'POST');
        if (!alive) return;
        const usable = (Array.isArray(listed && listed.profiles) ? listed.profiles : []).filter(p => p && typeof p.id === 'string' && p.id);
        for (const p of usable) {
          const opt = document.createElement('option');
          opt.value = p.id;
          opt.textContent = `${p.name || p.id}${p.egressText ? ` · ${p.egressText}` : ''}`;
          select.append(opt);
        }
        const target = keep || preselect;
        select.value = usable.some(p => p.id === target) ? target : (preselect === '' && !keep && usable[0] ? usable[0].id : '');
        select.disabled = !usable.length;
        if (usable.length) { hint.hidden = true; }
        else { hint.textContent = t('airProviderEgressBindingNoProfiles'); openBtn.hidden = false; }
      } catch (error) {
        if (!alive) return;
        hint.textContent = t('airProviderEgressBindingLoadFailed', { message: error.message });
        openBtn.hidden = false;
      }
    };
    const onFocus = () => void populate(select.value);
    root.addEventListener?.('focus', onFocus);
    void populate(preselect);
    return {
      el: wrap,
      value: () => (select.value.trim() ? { pluginId: EGRESS_PLUGIN_ID, profileId: select.value.trim() } : null),
      destroy: () => { alive = false; root.removeEventListener?.('focus', onFocus); },
    };
  }

  function createAgyAccount() {
    const overlay = make('div');
    overlay.style.cssText = 'position:fixed;inset:0;background:rgba(15,23,42,.55);z-index:10000;display:flex;align-items:center;justify-content:center;padding:16px';
    const card = make('div', null, 'admin-panel');
    card.style.cssText = 'width:440px;max-width:94vw;padding:18px;display:flex;flex-direction:column;gap:8px;background:var(--surface, #fff)';
    const labelIn = document.createElement('input');
    labelIn.type = 'text'; labelIn.maxLength = 64; labelIn.placeholder = t('airOfficialAcctLabelPlaceholder');
    labelIn.style.cssText = 'width:100%;box-sizing:border-box;padding:7px 10px;border:1px solid var(--line, #d8e5f2);border-radius:8px';
    const egress = buildAgyEgressControl('');
    const errEl = make('div'); errEl.style.cssText = 'font-size:12px;color:#d1242f';
    const close = () => { egress.destroy(); overlay.remove(); };
    const foot = make('div', null, 'air-provider-card-actions'); foot.style.justifyContent = 'flex-end';
    foot.append(
      button(t('airOfficialAcctCancel'), close),
      button(t('airOfficialAcctCreateAndLogin'), async () => {
        errEl.textContent = '';
        try {
          const payload = await context.api('/api/agy/accounts', { label: labelIn.value.trim(), egressBinding: egress.value() }, 'POST');
          applyAgyResponse(payload);
          if (activeProtocol !== 'all' && activeProtocol !== 'agy') setProtocol('agy');
          close();
          context?.notice(t('airOfficialAcctAgyCreated'));
          if (payload?.created?.id) await startRemoteAgyLogin(payload.created.id, payload.created.label);
        } catch (error) { errEl.textContent = t('airOfficialAcctFailed', { message: error.message }); }
      }, 'primary'),
    );
    const missingBanner = isAgyCliMissing()
      ? buildAgyCliMissingBanner(t('airOfficialAcctAgyCliCreateNotice'))
      : null;
    card.append(
      make('h3', t('airOfficialAcctAgyCreateTitle')),
      ...(missingBanner ? [missingBanner] : []),
      labelIn,
      egress.el,
      errEl,
      foot,
    );
    overlay.append(card);
    overlay.onclick = e => { if (e.target === overlay) close(); };
    document.body.append(overlay);
  }

  function editAgyAccountEgress(account) {
    const name = account.label || t('airOfficialAcctAgyAccount', { id: account.id.slice(0, 6) });
    const overlay = make('div');
    overlay.style.cssText = 'position:fixed;inset:0;background:rgba(15,23,42,.55);z-index:10000;display:flex;align-items:center;justify-content:center;padding:16px';
    const card = make('div', null, 'admin-panel');
    card.style.cssText = 'width:440px;max-width:94vw;padding:18px;display:flex;flex-direction:column;gap:8px;background:var(--surface, #fff)';
    const egress = buildAgyEgressControl((account.egressBinding && account.egressBinding.profileId) || '__NONE__');
    const errEl = make('div'); errEl.style.cssText = 'font-size:12px;color:#d1242f';
    const close = () => { egress.destroy(); overlay.remove(); };
    const foot = make('div', null, 'air-provider-card-actions'); foot.style.justifyContent = 'flex-end';
    foot.append(
      button(t('airOfficialAcctCancel'), close),
      button(t('airOfficialAcctAgyRemoteSave'), async () => {
        errEl.textContent = '';
        try {
          applyAgyResponse(await context.api(`/api/agy/accounts/${encodeURIComponent(account.id)}`, { egressBinding: egress.value() }, 'PATCH'));
          close();
          context?.notice(t('airOfficialAcctAgyEditEgressSaved'));
        } catch (error) { errEl.textContent = t('airOfficialAcctFailed', { message: error.message }); }
      }, 'primary'),
    );
    card.append(make('h3', t('airOfficialAcctAgyEditEgressTitle', { name })), egress.el, errEl, foot);
    overlay.append(card);
    overlay.onclick = e => { if (e.target === overlay) close(); };
    document.body.append(overlay);
  }

  // 本机登录导入/分享都会生成一份账号副本。按邮箱（有则）或来源去重，已存在就复用，
  // 避免每点一次分享就复制一个账号。
  function findLocalShareAccount() {
    const local = agyState?.local || {};
    const email = String(local.email || '').trim();
    const accounts = Array.isArray(agyState?.accounts) ? agyState.accounts : [];
    const candidates = accounts.filter(account =>
      (account.kind || 'local') === 'local'
      && ['import', 'import-local', 'share-local'].includes(account.source));
    if (email) {
      const same = candidates.find(account => String(account.email || '').trim() === email);
      if (same) return same;
    }
    // 本机是钥匙串型、拿不到邮箱时，复用分享流程建的那一份。
    return candidates.find(account => account.source === 'share-local') || null;
  }

  async function importLocalAgyAccount(sourceKind) {
    const payload = await context.api('/api/agy/accounts/import', { label: '', source: sourceKind }, 'POST');
    applyAgyResponse(payload);
    return payload && payload.created;
  }

  // “使用本机已登录的 agy”改为登录流程里的一个选项，不再单独占一个按钮。
  async function useLocalAgyLogin() {
    const existing = findLocalShareAccount();
    if (existing) {
      context?.notice(t('airOfficialAcctAgyLocalReused', { name: existing.email || existing.label || existing.id.slice(0, 6) }));
      return;
    }
    try {
      const local = agyState?.local || {};
      await importLocalAgyAccount('import-local');
      if (local.credential === 'keychain') {
        // 钥匙串登录只在本机可用；跨设备分享请改用网页授权登录建一个带令牌的账号。
        context?.notice(t('airOfficialAcctAgyKeychainImported'));
      } else {
        context?.notice(t('airOfficialAcctAgyLocalImported'));
      }
    } catch (error) { context?.notice(t('airOfficialAcctFailed', { message: error.message })); }
  }

  function openAgyLoginChoice() {
    return new Promise(resolve => {
      const overlay = make('div');
      overlay.style.cssText = 'position:fixed;inset:0;background:rgba(15,23,42,.55);z-index:10000;display:flex;align-items:center;justify-content:center;padding:16px';
      const card = make('div', null, 'admin-panel');
      card.style.cssText = 'width:440px;max-width:94vw;padding:18px;display:flex;flex-direction:column;gap:8px;background:var(--surface, #fff)';
      const finish = value => { overlay.remove(); resolve(value); };
      const foot = make('div', null, 'air-provider-card-actions');
      foot.style.justifyContent = 'flex-end';
      foot.append(
        button(t('airOfficialAcctCancel'), () => finish(null)),
        button(t('airOfficialAcctAgyUseLocalLogin'), () => finish('local')),
        button(t('airOfficialAcctAgyLoginNew'), () => finish('new'), 'primary'),
      );
      card.append(
        make('h3', t('airOfficialAcctAgyLoginChoiceTitle')),
        make('p', t('airOfficialAcctAgyLoginChoiceHint')),
        foot,
      );
      overlay.append(card);
      overlay.onclick = event => { if (event.target === overlay) finish(null); };
      document.body.append(overlay);
    });
  }

  async function loginOwnAgyAccount() {
    if (isAgyCliMissing()) {
      openAgyCliInstallModal(() => loginOwnAgyAccount());
      return;
    }
    const local = agyState?.local || {};
    if (local.loggedIn) {
      const choice = await openAgyLoginChoice();
      if (choice === 'local') { await useLocalAgyLogin(); return; }
      if (choice !== 'new') return;
    }
    createAgyAccount();
  }

  // 选取可分享的本地已登录账号：优先当前激活且已登录的独立账号 → 任意已登录的本地账号 →
  // 本机默认登录对应的可复用副本，确保新用户刚通过网页授权登录后就能直接点顶部「分享」。
  function findShareableLocalAccount() {
    const accounts = Array.isArray(agyState?.accounts) ? agyState.accounts : [];
    const loggedInLocals = accounts.filter(account =>
      (account.kind || 'local') === 'local' && account.loggedIn);
    const active = loggedInLocals.find(account => account.active);
    if (active) return active;
    if (loggedInLocals.length) return loggedInLocals[0];
    return findLocalShareAccount();
  }

  // Host 分享账号：优先分享已有已登录本地账号；否则一步导入本机默认登录（去重复用）并打开分享弹窗。
  async function shareOwnAgyAccount(kind) {
    let account = findShareableLocalAccount();
    if (!account) {
      const local = agyState?.local || {};
      if (!local.loggedIn) { context?.notice(t('airOfficialAcctAgyNeedLocalLogin')); return; }
      try {
        account = await importLocalAgyAccount('share-local');
        if (local.credential === 'keychain') context?.notice(t('airOfficialAcctAgyKeychainImported'));
      } catch (error) { context?.notice(t('airOfficialAcctFailed', { message: error.message })); return; }
    }
    if (!account || !account.id) return;
    root.MultiCCAirProviderAdvanced?.prepare(context);
    const label = account.label || account.email || t('airOfficialAcctAgyLocal');
    if (kind === 'ssh') root.shareAgySshAccount?.(account.id, label);
    else if (kind === 'relay') root.shareAgyAccount?.(account.id, label);
    else root.chooseAgyShare?.(account.id, label);
  }

  function openAgyCodeImport(kind) {
    root.MultiCCAirProviderAdvanced?.prepare(context);
    if (kind && typeof root.importAgyShareCode === 'function') root.importAgyShareCode(kind);
    else root.importRelayProvider?.('');
  }

  function openRemoteAgyModal() {
    const overlay = make('div');
    overlay.style.cssText = 'position:fixed;inset:0;background:rgba(15,23,42,.55);z-index:10000;display:flex;align-items:center;justify-content:center;padding:16px';
    const card = make('div', null, 'admin-panel');
    card.style.cssText = 'width:480px;max-width:94vw;max-height:92vh;overflow:auto;padding:18px;display:flex;flex-direction:column;gap:8px;background:var(--surface, #fff)';
    const ctlStyle = 'width:100%;box-sizing:border-box;padding:7px 10px;border:1px solid var(--line, #d8e5f2);border-radius:8px';
    const input = (placeholder, type = 'text') => {
      const elInput = document.createElement('input');
      elInput.type = type;
      elInput.placeholder = placeholder;
      elInput.style.cssText = ctlStyle;
      return elInput;
    };
    const labelIn = input(t('airOfficialAcctLabelPlaceholder'));
    const sshIn = input(t('airOfficialAcctAgyRemoteSshLabel'));
    const portIn = input(t('airOfficialAcctAgyRemotePortLabel'), 'number');
    const keyIn = input(t('airOfficialAcctAgyRemoteKeyLabel'));
    const binIn = input(t('airOfficialAcctAgyRemoteBinLabel'));
    const homeIn = input(t('airOfficialAcctAgyRemoteHomeLabel'));
    const modeSel = document.createElement('select'); modeSel.style.cssText = ctlStyle;
    const optM = document.createElement('option'); optM.value = 'mutagen'; optM.textContent = t('airOfficialAcctAgyRemoteModeMutagen');
    const optR = document.createElement('option'); optR.value = 'remote_mcp'; optR.textContent = t('airOfficialAcctAgyRemoteModeMcp');
    modeSel.append(optM, optR);
    const adv = document.createElement('details');
    adv.style.cssText = 'font-size:12px;border-top:1px solid var(--line, #d8e5f2);padding-top:6px';
    const advSum = document.createElement('summary'); advSum.textContent = t('airOfficialAcctAgyHostAdvanced'); advSum.style.cursor = 'pointer';
    const advBox = make('div'); advBox.style.cssText = 'display:flex;flex-direction:column;gap:6px;margin-top:6px';
    advBox.append(binIn, homeIn);
    adv.append(advSum, advBox);
    const errEl = make('div'); errEl.style.cssText = 'font-size:12px;color:#d1242f';
    const foot = make('div', null, 'air-provider-card-actions'); foot.style.justifyContent = 'flex-end';
    const close = () => overlay.remove();
    foot.append(
      button(t('airOfficialAcctCancel'), close),
      button(t('airOfficialAcctAgyRemoteSave'), async () => {
        errEl.textContent = '';
        const sshTarget = sshIn.value.trim();
        if (!sshTarget) { errEl.textContent = t('airOfficialAcctAgyRemoteSshRequired'); return; }
        const portVal = portIn.value.trim();
        const remote = {
          sshTarget,
          ...(portVal ? { sshPort: Number(portVal) } : {}),
          ...(keyIn.value.trim() ? { sshIdentityFile: keyIn.value.trim() } : {}),
          ...(homeIn.value.trim() ? { remoteHome: homeIn.value.trim() } : {}),
          ...(binIn.value.trim() ? { remoteAgyBin: binIn.value.trim() } : {}),
          fileMode: modeSel.value || 'mutagen',
        };
        try {
          const payload = await context.api('/api/agy/accounts/remote', { label: labelIn.value.trim(), remote }, 'POST');
          applyAgyResponse(payload);
          close();
          context?.notice(t('airOfficialAcctAgyRemoteCreated'));
        } catch (error) {
          errEl.textContent = t('airOfficialAcctFailed', { message: error.message });
        }
      }, 'primary'),
    );
    card.append(
      make('h3', t('airOfficialAcctAgyRemoteTitle')),
      make('p', t('airOfficialAcctAgyRemoteDesc')),
      labelIn, sshIn, portIn, keyIn,
      make('label', t('airOfficialAcctAgyRemoteModeLabel')), modeSel,
      adv,
      errEl, foot,
    );
    overlay.append(card);
    overlay.onclick = e => { if (e.target === overlay) close(); };
    document.body.append(overlay);
  }

  async function startRemoteAgyLogin(id, label) {
    const account = agyState?.accounts?.find(item => item.id === id);
    const isRemote = !!(account && account.kind === 'remote' && account.remote);
    if (!isRemote && isAgyCliMissing()) {
      openAgyCliInstallModal(() => startRemoteAgyLogin(id, label));
      return;
    }
    context?.notice(t('airOfficialAcctReopeningLogin'));
    try {
      const res = await context.api(`/api/agy/accounts/${encodeURIComponent(id)}/remote-login`, {}, 'POST');
      openRemoteAgySigninSheet(id, res?.oauthUrl || '', label);
    } catch (error) {
      if (isAgyNotInstalledError(error)) {
        openAgyCliInstallModal(() => startRemoteAgyLogin(id, label), error.installCommand || error.details?.installCommand);
        return;
      }
      context?.notice(t('airOfficialAcctAgyRemoteSigninFailed', { message: error.message }));
    }
  }

  function openRemoteAgySigninSheet(accountId, oauthUrl, label) {
    const overlay = make('div');
    overlay.style.cssText = 'position:fixed;inset:0;background:rgba(15,23,42,.55);z-index:10000;display:flex;align-items:center;justify-content:center;padding:16px';
    const card = make('div', null, 'admin-panel');
    card.style.cssText = 'width:540px;max-width:94vw;padding:18px;display:flex;flex-direction:column;gap:10px;background:var(--surface, #fff)';
    const phase = make('div', t('airOfficialAcctSigninWaiting'));
    phase.style.cssText = 'font-size:12px;color:#b45309';
    let currentUrl = oauthUrl || '';
    const urlCode = make('code', currentUrl);
    urlCode.style.cssText = 'flex:1;min-width:0;white-space:nowrap;overflow-x:auto;user-select:all;padding:6px 8px;border:1px solid var(--line, #d8e5f2);border-radius:8px;font-size:12px';
    const urlRow = make('div');
    urlRow.style.cssText = 'display:flex;gap:6px;align-items:center;min-width:0';
    urlRow.append(
      urlCode,
      button(t('airOfficialAcctSigninCopy'), () => {
        if (navigator.clipboard) navigator.clipboard.writeText(currentUrl).then(() => context?.notice(t('airOfficialAcctSigninCopied')));
      }),
      button(t('airOfficialAcctSigninOpen'), () => { if (currentUrl && root.open) root.open(currentUrl, '_blank', 'noopener'); }),
    );
    const cbIn = document.createElement('input');
    cbIn.type = 'text';
    cbIn.placeholder = t('airOfficialAcctAgyRemoteSigninPlaceholder');
    cbIn.style.cssText = 'flex:1;min-width:220px;padding:7px 10px;border:1px solid var(--line, #d8e5f2);border-radius:8px;font-size:12px';
    const errEl = make('div'); errEl.style.cssText = 'font-size:12px;color:#d1242f;word-break:break-word';
    const submitBtn = button(t('airOfficialAcctPasteAction'), async () => {
      const raw = cbIn.value.trim();
      if (!raw) return;
      submitBtn.disabled = true; cbIn.disabled = true; errEl.textContent = '';
      phase.textContent = t('airOfficialAcctSigninSubmitting');
      try {
        const res = await context.api(`/api/agy/accounts/${encodeURIComponent(accountId)}/remote-login-callback`, { callback: raw }, 'POST');
        if (res && res.state === 'complete') {
          phase.style.color = '#15803d';
          phase.textContent = res.email
            ? t('airOfficialAcctAgyRemoteSigninDoneEmail', { email: res.email })
            : t('airOfficialAcctAgyRemoteSigninDone');
          await loadAgyAccounts();
          setTimeout(() => overlay.remove(), 1400);
          return;
        }
        phase.textContent = t('airOfficialAcctPasteAccepted');
      } catch (error) {
        cbIn.disabled = false; submitBtn.disabled = false;
        phase.textContent = t('airOfficialAcctSigninWaiting');
        errEl.textContent = t('airOfficialAcctAgyRemoteSigninFailed', { message: error.message });
      }
    }, 'primary');
    const cbRow = make('div');
    cbRow.style.cssText = 'display:flex;gap:6px;flex-wrap:wrap';
    cbRow.append(cbIn, submitBtn);
    const foot = make('div', null, 'air-provider-card-actions');
    foot.style.justifyContent = 'flex-end';
    foot.append(
      button(t('airOfficialAcctSigninRetry'), async () => {
        errEl.textContent = ''; phase.textContent = t('airOfficialAcctReopeningLogin');
        try {
          const res = await context.api(`/api/agy/accounts/${encodeURIComponent(accountId)}/remote-login`, {}, 'POST');
          currentUrl = res?.oauthUrl || '';
          urlCode.textContent = currentUrl;
          phase.textContent = t('airOfficialAcctSigninWaiting');
        } catch (error) {
          errEl.textContent = t('airOfficialAcctAgyRemoteSigninFailed', { message: error.message });
        }
      }),
      button(t('airOfficialAcctSigninLater'), () => overlay.remove()),
    );
    card.append(
      make('h3', t('airOfficialAcctAgyRemoteSigninTitle', { name: label || accountId.slice(0, 6) })),
      phase,
      make('p', t('airOfficialAcctAgyRemoteSigninStep1')),
      urlRow,
      make('p', t('airOfficialAcctAgyRemoteSigninStep2')),
      cbRow,
      errEl,
      foot,
    );
    overlay.append(card);
    document.body.append(overlay);
  }

  async function testRemoteAgyAccount(id) {
    context?.notice(t('airOfficialAcctAgyRemoteTesting'));
    try {
      const res = await context.api(`/api/agy/accounts/${encodeURIComponent(id)}/test`, {}, 'POST');
      if (res && res.ok) {
        const detail = [res.agyVersion, res.nodeVersion].filter(Boolean).join(' · ') || 'SSH OK';
        context?.notice(t('airOfficialAcctAgyRemoteTestOk', { detail }));
      } else {
        context?.notice(t('airOfficialAcctAgyRemoteTestFailed', { message: (res && res.error) || 'unknown' }));
      }
    } catch (error) {
      context?.notice(t('airOfficialAcctAgyRemoteTestFailed', { message: error.message }));
    }
  }

  async function installAgyMutagen(btn) {
    if (btn) { btn.disabled = true; btn.textContent = t('airOfficialAcctAgyMutagenInstalling'); }
    context?.notice(t('airOfficialAcctAgyMutagenInstalling'));
    try {
      const payload = await context.api('/api/agy/mutagen/install', {}, 'POST');
      if (payload && Array.isArray(payload.accounts)) applyAgyResponse(payload);
      else await loadAgyAccounts();
      const ver = agyState?.mutagen?.version || agyState?.mutagen?.targetVersion || '';
      context?.notice(t('airOfficialAcctAgyMutagenInstalled', { version: ver }));
    } catch (error) {
      context?.notice(t('airOfficialAcctAgyMutagenInstallFailed', { message: error.message }));
      if (btn) { btn.disabled = false; btn.textContent = t('airOfficialAcctAgyMutagenInstall'); }
    }
  }

  async function activateAgyAccount(id) {
    try {
      applyAgyResponse(await context.api(`/api/agy/accounts/${encodeURIComponent(id)}/activate`, {}, 'POST'));
      context?.notice(t('airOfficialAcctSwitched'));
    } catch (error) { context?.notice(t('airOfficialAcctSwitchFailed', { message: error.message })); }
  }

  async function deactivateAgyAccount() {
    try {
      applyAgyResponse(await context.api('/api/agy/accounts/deactivate', {}, 'POST'));
      context?.notice(t('airOfficialAcctSwitched'));
    } catch (error) { context?.notice(t('airOfficialAcctSwitchFailed', { message: error.message })); }
  }

  async function deleteAgyAccount(id) {
    if (typeof confirm === 'function' && !confirm(t('airOfficialAcctDeleteConfirm'))) return;
    try {
      applyAgyResponse(await context.api(`/api/agy/accounts/${encodeURIComponent(id)}`, undefined, 'DELETE'));
      context?.notice(t('airOfficialAcctDeleted'));
    } catch (error) { context?.notice(t('airOfficialAcctDeleteFailed', { message: error.message })); }
  }

  // 顶栏的「刷新」一起刷：线路、全局智能配置、AGY、走势和用量都会变。
  function refresh() {
    void load();
    void loadGlobalSmart();
    void loadAgyAccounts();
    void loadTrend();
    return root.MultiCCAirUsage?.reload();
  }

  function resolveLimit(provider) {
    return root.QuotaBarView?.resolveProviderLimit(provider.limit, {
      translate: (key, params, fallback) => {
        const translated = t(key, params);
        return translated && translated !== key ? translated : fallback;
      },
      rolled: t('quotaRolledWindow'),
    });
  }

  // Repaint time tokens without fetching quotas or rebuilding card controls.
  root.setInterval(() => {
    if (document.hidden || !data) return;
    document.querySelectorAll('.air-provider-reset-cards').forEach(host => host._paintResetCards?.());
    document.querySelectorAll('.air-provider-card[data-provider-id]').forEach(card => {
      const provider = data.providers.find(item => item.id === card.dataset.providerId);
      const limit = card.querySelector('.air-provider-limit');
      const view = provider && limit && resolveLimit(provider);
      if (view) { limit.textContent = view.text; limit.title = view.title; limit.style.color = view.color; }
    });
  }, 30_000);

  root.MultiCCAirProvider = Object.freeze({ render, refresh, openEditor, openGlobalSmartEditor, toggleAdvanced });
  // Mutagen 导入弹窗的「高级：手动填写 SSH 连接信息」需要复用本面板的远程表单。
  root.MultiCCAirAgyRemoteForm = () => openRemoteAgyModal();
})(typeof window !== 'undefined' ? window : null);

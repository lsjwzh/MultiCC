// multicc shared model/alias helpers.
//
// Loaded by BOTH chat.html and manage.html, right after i18n.js (it uses tt()).
// Owns the PURE pieces of the provider/model UI logic that were previously
// byte-duplicated across chat.js and manage.js. Exposed as plain globals
// (window.*) so the classic chat.js / manage.js scripts can reference them
// bare, exactly as they referenced their own local copies before.
//
// Page-state-coupled helpers (providerAliasMap / providerAliasTiers /
// modelDisplayName, which read each page's own provider-list cache) stay in
// their respective pages — only provably-pure, byte-identical logic lives here.
(function () {
  // Claude model choices for new sessions. value '' = follow the user's /model
  // default. __custom__ = free-text model id.
  const CLAUDE_MODEL_OPTIONS = [
    { value: '', labelKey: 'defaultClaudeSetting' },
    { value: 'claude-opus-5-5', label: 'Opus 5.5' },
    { value: 'claude-opus-5', label: 'Opus 5' },
    { value: 'claude-opus-5[1m]', label: 'Opus 5 (1M context)' },
    { value: 'claude-opus-4-8', label: 'Opus 4.8' },
    { value: 'claude-sonnet-5-5', label: 'Sonnet 5.5' },
    { value: 'claude-sonnet-5', label: 'Sonnet 5' },
    { value: 'claude-sonnet-4-6', label: 'Sonnet 4.6' },
    { value: 'claude-fable-5-2', label: 'Fable 5.2' },
    { value: 'claude-fable-5-1', label: 'Fable 5.1' },
    { value: 'claude-fable-5', label: 'Fable 5' },
    { value: 'claude-fable-5[1m]', label: 'Fable 5 (1M context)' },
    { value: 'claude-haiku-5-5', label: 'Haiku 5.5' },
    { value: 'claude-haiku-4-5-20251001', label: 'Haiku 4.5' },
    { value: '__custom__', labelKey: 'custom' },
  ];

  // Claude alias tiers in display/precedence order. Single source of truth for
  // the vocabulary previously hardcoded as ['opus','sonnet','haiku','fable'] at
  // 6+ sites across chat.js and manage.js.
  const ALIAS_TIERS = ['opus', 'sonnet', 'haiku', 'fable'];

  // Short display name for a wire model id, falling back to the id itself.
  function modelShortName(model) {
    const live = readClaudeModelsSync().find(o => o && o.model === model);
    if (live && live.label) return live.label;
    const opt = CLAUDE_MODEL_OPTIONS.find(o => o.value === model);
    return opt ? (opt.labelKey ? tt(opt.labelKey) : opt.label) : model;
  }

  // Ordered [tier, entry] pairs for an alias-mapped relay, or []. Pure over the
  // resolved aliasMap — single source of truth for the tier-filter+order logic
  // that providerAliasTiers (chat.js & manage.js) and rebuildModelOptions
  // (manage.js) previously reimplemented.
  function aliasTiersFromMap(aliasMap) {
    if (!aliasMap) return [];
    return ALIAS_TIERS.filter(t => aliasMap[t] && aliasMap[t].model).map(t => [t, aliasMap[t]]);
  }

  // Format an alias-tier option label as "tier · displayName · wireModelId"
  // (别名 - 展示名 - 真实id). displayName is omitted when the entry has none,
  // yielding "tier · wireModelId".
  function formatAliasTierLabel(tier, entry) {
    const e = entry || {};
    return `${tier}${e.name ? ` · ${e.name}` : ''} · ${e.model}`;
  }

  // ── OpenCode live model list ────────────────────────────────────────────
  // GET /api/opencode/models enumerates the local opencode CLI's available
  // provider/model pairs (cached server-side for 1 hour — opencode refreshes
  // its own models.dev cache on a 60-minute timer). We mirror that in the
  // browser for the same hour, so repeated picker opens stay snappy while an
  // upstream rename still lands the same day. Returns an array of
  // {provider, model, label} entries; see routes/opencode-models.js.
  const OPENCODE_MODELS_TTL_MS = 60 * 60 * 1000; // 1 hour
  const OPENCODE_MODELS_KEY = 'multicc.opencode.models.v2';
  let opencodeModelsPromise = null;

  function readOpenCodeCache() {
    try {
      const raw = window.localStorage && window.localStorage.getItem(OPENCODE_MODELS_KEY);
      if (!raw) return null;
      const obj = JSON.parse(raw);
      if (!obj || typeof obj !== 'object') return null;
      const at = Number(obj.at) || 0;
      const models = Array.isArray(obj.models) ? obj.models : [];
      if (!at || (Date.now() - at) >= OPENCODE_MODELS_TTL_MS) return null;
      if (!models.length) return null;
      return { at, models };
    } catch (_) { return null; }
  }

  function writeOpenCodeCache(models) {
    try {
      if (window.localStorage) {
        window.localStorage.setItem(OPENCODE_MODELS_KEY, JSON.stringify({ at: Date.now(), models }));
      }
    } catch (_) { /* ignore quota / disabled storage */ }
  }

  // `force` is the user asking for a fresh list (the picker's 刷新模型 button):
  // it ignores the localStorage copy and asks the server to skip its own cache.
  // Without it this is a cache read plus, at worst, one fetch per hour.
  async function loadOpenCodeModels(options) {
    const force = !!(options && options.force);
    const cached = force ? null : readOpenCodeCache();
    if (cached) return cached.models;
    if (!force && opencodeModelsPromise) return opencodeModelsPromise;
    opencodeModelsPromise = (async () => {
      try {
        const url = force ? '/api/opencode/models?refresh=1' : '/api/opencode/models';
        const data = await window.fetch(url, { credentials: 'same-origin' })
          .then(r => (r && r.ok ? r.json() : null));
        const models = data && Array.isArray(data.models) ? data.models : [];
        if (models.length) writeOpenCodeCache(models);
        return models;
      } catch (_) { return []; } finally { opencodeModelsPromise = null; }
    })();
    return opencodeModelsPromise;
  }

  // ── Qoder CN live model list ────────────────────────────────────────────
  // GET /api/qoder/models runs `qoderclicn --list-models` (cached server-side
  // for 1 day) and returns the catalog entitled to the logged-in account.
  // Mirrored here for 1 day too. Entries are {model, label}; see
  // routes/qoder-models.js.
  const QODER_MODELS_TTL_MS = 24 * 60 * 60 * 1000; // 1 day
  const QODER_MODELS_KEY = 'multicc.qoder.models.v1';
  let qoderModelsPromise = null;

  function readQoderCache() {
    try {
      const raw = window.localStorage && window.localStorage.getItem(QODER_MODELS_KEY);
      if (!raw) return null;
      const obj = JSON.parse(raw);
      if (!obj || typeof obj !== 'object') return null;
      const at = Number(obj.at) || 0;
      const models = Array.isArray(obj.models) ? obj.models : [];
      if (!at || (Date.now() - at) >= QODER_MODELS_TTL_MS) return null;
      if (!models.length) return null;
      return { at, models };
    } catch (_) { return null; }
  }

  function writeQoderCache(models) {
    try {
      if (window.localStorage) {
        window.localStorage.setItem(QODER_MODELS_KEY, JSON.stringify({ at: Date.now(), models }));
      }
    } catch (_) { /* ignore quota / disabled storage */ }
  }

  // Synchronous cache peek for callers that build a <select> inline and cannot
  // await (manage.html's session create/edit dialog). Returns [] on a miss.
  function readQoderModelsSync() {
    const cached = readQoderCache();
    return cached ? cached.models : [];
  }

  // `force` = the picker's 刷新模型 button: ignore localStorage and ask the
  // server to skip its own cache, exactly like loadOpenCodeModels.
  async function loadQoderModels(options) {
    const force = !!(options && options.force);
    const cached = force ? null : readQoderCache();
    if (cached) return cached.models;
    if (!force && qoderModelsPromise) return qoderModelsPromise;
    qoderModelsPromise = (async () => {
      try {
        const url = force ? '/api/qoder/models?refresh=1' : '/api/qoder/models';
        const data = await window.fetch(url, { credentials: 'same-origin' })
          .then(r => (r && r.ok ? r.json() : null));
        const models = data && Array.isArray(data.models) ? data.models : [];
        // Only persist the real catalog: caching the offline tier fallback for
        // a day would hide the models once the CLI recovers.
        if (models.length && data.source !== 'fallback') writeQoderCache(models);
        return models;
      } catch (_) { return []; } finally { qoderModelsPromise = null; }
    })();
    return qoderModelsPromise;
  }

  // ── WorkBuddy (codebuddy) live model list ───────────────────────────────
  // GET /api/codebuddy/models parses `codebuddy --help` (server-side cache 1
  // hour) — the CLI auto-updates and its --model help line is the only local
  // source tracking the vendor's rapid releases. Mirrored here for 1 hour
  // too. Entries are {model, label}; see routes/codebuddy-models.js.
  const CODEBUDDY_MODELS_TTL_MS = 60 * 60 * 1000; // 1 hour
  const CODEBUDDY_MODELS_KEY = 'multicc.codebuddy.models.v1';
  let codebuddyModelsPromise = null;

  function readCodebuddyCache() {
    try {
      const raw = window.localStorage && window.localStorage.getItem(CODEBUDDY_MODELS_KEY);
      if (!raw) return null;
      const obj = JSON.parse(raw);
      if (!obj || typeof obj !== 'object') return null;
      const at = Number(obj.at) || 0;
      const models = Array.isArray(obj.models) ? obj.models : [];
      if (!at || (Date.now() - at) >= CODEBUDDY_MODELS_TTL_MS) return null;
      if (!models.length) return null;
      return { at, models };
    } catch (_) { return null; }
  }

  function writeCodebuddyCache(models) {
    try {
      if (window.localStorage) {
        window.localStorage.setItem(CODEBUDDY_MODELS_KEY, JSON.stringify({ at: Date.now(), models }));
      }
    } catch (_) { /* ignore quota / disabled storage */ }
  }

  function readCodebuddyModelsSync() {
    const cached = readCodebuddyCache();
    return cached ? cached.models : [];
  }

  // Same `force` contract as loadOpenCodeModels / loadQoderModels.
  async function loadCodebuddyModels(options) {
    const force = !!(options && options.force);
    const cached = force ? null : readCodebuddyCache();
    if (cached) return cached.models;
    if (!force && codebuddyModelsPromise) return codebuddyModelsPromise;
    codebuddyModelsPromise = (async () => {
      try {
        const url = force ? '/api/codebuddy/models?refresh=1' : '/api/codebuddy/models';
        const data = await window.fetch(url, { credentials: 'same-origin' })
          .then(r => (r && r.ok ? r.json() : null));
        const models = data && Array.isArray(data.models) ? data.models : [];
        if (models.length && data.source !== 'fallback') writeCodebuddyCache(models);
        return models;
      } catch (_) { return []; } finally { codebuddyModelsPromise = null; }
    })();
    return codebuddyModelsPromise;
  }

  // ── Command Code / Grok live model lists ────────────────────────────────
  // GET /api/commandcode/models (`commandcode --list-models`, entries carry the
  // vendor's own `group`) and GET /api/grok/models (`grok models`). Same
  // 1-hour contract as WorkBuddy; one small factory instead of a third copy.
  //
  // `keepCurrent` additionally mirrors the response's `current` entry — the
  // model the CLI would run right now with nothing pinned. agy is the one
  // catalog whose pickable ids are family names, so its "default" is only
  // knowable by asking (`gemini-4-neon` vs. the tiered `gemini-4-neon-high`
  // actually in effect).
  function createLiveCatalog(key, url, settings = {}) {
    const ttl = (settings.keepCurrent ? 10 : 60) * 60 * 1000;
    let inflight = null;
    function read() {
      try {
        const raw = window.localStorage && window.localStorage.getItem(key);
        if (!raw) return null;
        const obj = JSON.parse(raw);
        const at = Number(obj && obj.at) || 0;
        const models = obj && Array.isArray(obj.models) ? obj.models : [];
        if (!at || (Date.now() - at) >= ttl || !models.length) return null;
        if (settings.keepCurrent && !obj.efforts) return null;
        return obj;
      } catch (_) { return null; }
    }
    async function load(options) {
      const force = !!(options && options.force);
      const cached = force ? null : read();
      if (cached) {
        if (settings.keepCurrent) window.MultiCCProviderCatalog?.readAgyEfforts(cached.efforts?.agy, settings.accountId);
        return cached.models;
      }
      if (!force && inflight) return inflight;
      inflight = (async () => {
        try {
          const requestUrl = force ? url + (url.includes('?') ? '&' : '?') + 'refresh=1' : url;
          const data = await window.fetch(requestUrl, { credentials: 'same-origin' }).then(r => (r && r.ok ? r.json() : null));
          const models = data && Array.isArray(data.models) ? data.models : [];
          // fallback / unauthenticated lists are served but never pinned for an hour
          if (models.length && (data.source === 'cli' || (settings.keepCurrent && ['ssh', 'relay'].includes(data.source)))) {
            const entry = { at: Date.now(), models };
            if (settings.keepCurrent) {
              entry.efforts = data.efforts || {};
              window.MultiCCProviderCatalog?.readAgyEfforts(entry.efforts.agy, settings.accountId);
            }
            if (settings.keepCurrent && data.current && typeof data.current === 'object') {
              entry.current = {
                model: String(data.current.model || ''),
                label: String(data.current.label || data.current.model || ''),
              };
            }
            try { window.localStorage.setItem(key, JSON.stringify(entry)); } catch (_) { /* quota */ }
          }
          return models;
        } catch (_) { return []; } finally { inflight = null; }
      })();
      return inflight;
    }
    return {
      load,
      readSync: () => { const c = read(); return c ? c.models : []; },
      currentSync: () => { const c = read(); return (c && c.current) || null; },
      snapshot: read,
    };
  }
  const commandcodeCatalog = createLiveCatalog('multicc.commandcode.models.v1', '/api/commandcode/models');
  const grokCatalog = createLiveCatalog('multicc.grok.models.v1', '/api/grok/models');
  const agyCatalog = createLiveCatalog('multicc.agy.models.v1', '/api/agy/models', { keepCurrent: true });

  // ── Codex account model list ───────────────────────────────────────────
  // 服务端按账号持久缓存一天，并检查 CLI 升级；浏览器只镜像结果，
  // 不按时间拦截请求，否则升级后会继续显示旧目录。
  const codexCatalogs = new Map();
  const codexModelsPromises = new Map();
  const codexCatalogKey = options => String((options && options.providerId) || 'codex-official');

  function normalizeCodexCatalog(data) {
    const models = [];
    const seen = new Set();
    for (const entry of (data && Array.isArray(data.models) ? data.models : [])) {
      if (!entry || typeof entry !== 'object') continue;
      const model = String(entry.model || '').trim();
      if (!model || model.length > 160 || seen.has(model)) continue;
      seen.add(model);
      const label = String(entry.label || model).trim().slice(0, 160) || model;
      models.push({ model, label, isDefault: entry.isDefault === true });
    }
    return {
      at: Date.now(),
      fetchedAt: data && data.fetchedAt || null,
      refreshing: !!(data && data.refreshing),
      models,
      source: String(data && data.source || 'fallback'),
      stale: data && data.stale === true,
      available: data && data.available === true && models.length > 0,
      cliVersion: String(data && data.cliVersion || '').slice(0, 40),
      diagnostic: data && data.diagnostic && typeof data.diagnostic === 'object'
        ? {
            code: String(data.diagnostic.code || '').slice(0, 60),
            message: String(data.diagnostic.message || '').slice(0, 300),
          }
        : { code: models.length ? 'ok' : 'unavailable', message: '' },
    };
  }

  function readCodexModelCatalogSync(options = {}) {
    return codexCatalogs.get(codexCatalogKey(options)) || null;
  }

  async function loadCodexModels(options = {}) {
    const key = codexCatalogKey(options);
    const force = options.force === true;
    const requestKey = key + (options.poll ? ':poll' : ':open') + (force ? ':force' : '');
    if (codexModelsPromises.has(requestKey)) return codexModelsPromises.get(requestKey);
    const promise = (async () => {
      const controller = typeof AbortController === 'function' ? new AbortController() : null;
      let timeout;
      try {
        const suffix = `?providerId=${encodeURIComponent(key)}${options.poll ? '&poll=1' : ''}${force ? '&refresh=1' : ''}`;
        const data = await Promise.race([
          window.fetch(`/api/codex/models${suffix}`, {
            credentials: 'same-origin', ...(controller ? { signal: controller.signal } : {}),
          }).then(response => {
            if (!response || !response.ok) throw new Error('model_catalog_unavailable');
            return response.json();
          }),
          new Promise((_, reject) => { timeout = setTimeout(() => {
            if (controller) controller.abort();
            reject(new Error('model_catalog_timeout'));
          }, force ? 22000 : 5000); }),
        ]);
        const catalog = normalizeCodexCatalog(data);
        codexCatalogs.set(key, catalog);
        return catalog;
      } catch (_) {
        return { ...(codexCatalogs.get(key) || normalizeCodexCatalog(null)), refreshing: false,
          diagnostic: { code: 'request_failed', message: '模型列表获取失败，请重新打开后重试。' } };
      } finally { clearTimeout(timeout); codexModelsPromises.delete(requestKey); }
    })();
    codexModelsPromises.set(requestKey, promise);
    return promise;
  }

  // 一次打开只启动一次刷新；后续有界轮询只查询进度，不再次触发刷新。
  // 返回取消函数：关闭弹框或切换线路后，旧响应不能重绘当前选择器。
  function watchCodexModels(options, onUpdate) {
    let cancelled = false;
    let timer = null;
    let remaining = 20;
    const deadline = Date.now() + 20000;
    async function read(poll) {
      const catalog = await loadCodexModels({ ...options, poll });
      if (cancelled) return;
      const timedOut = catalog.refreshing && (remaining === 0 || Date.now() >= deadline);
      onUpdate(timedOut ? { ...catalog, refreshing: false,
        diagnostic: { code: 'refresh_pending', message: '模型仍在后台加载，请稍后重新打开查看。' } } : catalog);
      if (catalog.refreshing && !timedOut && remaining-- > 0 && !cancelled) {
        timer = window.setTimeout(() => read(true), 1000);
      }
    }
    void read(false);
    return () => { cancelled = true; if (timer !== null) window.clearTimeout(timer); };
  }

  function syncCodexModelsIfDue(options = {}) {
    return loadCodexModels(options);
  }

  function codexModelOptions(options = {}) {
    const catalog = readCodexModelCatalogSync(options);
    return catalog ? catalog.models.slice() : [];
  }

  function codexModelLabel(model, options = {}) {
    const catalog = readCodexModelCatalogSync(options);
    const entry = catalog && catalog.models.find(item => item.model === model);
    return entry ? entry.label : model;
  }

  // ── Claude live model list ──────────────────────────────────────────────
  // GET /api/claude/models extracts the servable model ids from the installed
  // claude CLI's bundle (server-side cache 1 day) — the only local source that
  // tracks Anthropic's releases; a hardcoded table rots between CLI upgrades
  // (claude-opus-5 was missing from the App picker for weeks). Mirrored here
  // stale-while-revalidate: a list up to a week old still renders instantly,
  // but anything older than CLAUDE_MODELS_FRESH_MS is re-fetched on the next
  // picker open (the server re-extracts as soon as the CLI bundle changes). Entries are {model, label}; the route reports
  // source:'fallback' when the CLI is unreadable, and that variant is never
  // persisted so the next picker open retries.
  const CLAUDE_MODELS_KEY = 'multicc.claude.models.v1';
  const CLAUDE_MODELS_FRESH_MS = 60 * 60 * 1000;
  const CLAUDE_MODELS_KEEP_MS = 7 * 24 * 60 * 60 * 1000;
  let claudeModelsPromise = null;
  let claudeRequestId = 0;
  let claudePageModels = null; // Last result when it could not or should not be persisted.
  let claudeCacheMemo = null; // { raw, models, at } keyed on the localStorage blob

  // Memoized sync read: modelShortName() consults this on every model render,
  // so the JSON must not be re-parsed per call. Returns [] on a miss/stale.
  function readClaudeModelsSync() {
    if (claudePageModels) return claudePageModels;
    let raw = null;
    try { raw = window.localStorage && window.localStorage.getItem(CLAUDE_MODELS_KEY); } catch (_) { return []; }
    if (!raw) return [];
    if (claudeCacheMemo && claudeCacheMemo.raw === raw) {
      return (Date.now() - claudeCacheMemo.at) < CLAUDE_MODELS_KEEP_MS ? claudeCacheMemo.models : [];
    }
    let models = [];
    let at = 0;
    try {
      const obj = JSON.parse(raw);
      at = Number(obj && obj.at) || 0;
      const list = obj && Array.isArray(obj.models) ? obj.models : [];
      if (at && list.length) models = list;
    } catch (_) { /* corrupted cache — treat as a miss */ }
    claudeCacheMemo = { raw, models, at };
    return (Date.now() - at) < CLAUDE_MODELS_KEEP_MS ? models : [];
  }

  function writeClaudeCache(models) {
    claudeCacheMemo = null; // drop the memo before the blob it keyed on changes
    try {
      if (window.localStorage) {
        window.localStorage.setItem(CLAUDE_MODELS_KEY, JSON.stringify({ at: Date.now(), models }));
        claudePageModels = null;
      }
    } catch (_) { /* ignore quota / disabled storage */ }
  }

  // `force` = the picker's 刷新模型 button: skip the stale-while-revalidate
  // shortcut and ask the server to re-extract the CLI bundle's model table.
  async function loadClaudeModels(options) {
    const force = !!(options && options.force);
    const cached = readClaudeModelsSync();
    if (!force && claudeModelsPromise) return claudeModelsPromise;
    if (!force && !claudePageModels && cached.length
      && Date.now() - claudeCacheMemo.at < CLAUDE_MODELS_FRESH_MS) return cached;
    const requestId = ++claudeRequestId;
    claudeModelsPromise = (async () => {
      try {
        const url = force ? '/api/claude/models?refresh=1' : '/api/claude/models';
        const data = await window.fetch(url, { credentials: 'same-origin' })
          .then(r => (r && r.ok ? r.json() : null));
        const models = data && Array.isArray(data.models) ? data.models : [];
        if (requestId !== claudeRequestId) return readClaudeModelsSync();
        // Only persist the CLI-derived list: caching the offline fallback for a
        // day would hide the models once the CLI is readable again.
        if (!models.length) return force ? [] : cached;
        claudePageModels = models;
        if (data.source !== 'fallback') writeClaudeCache(models);
        return models;
      } catch (_) {
        return force ? [] : cached;
      } finally {
        if (requestId === claudeRequestId) claudeModelsPromise = null;
      }
    })();
    return claudeModelsPromise;
  }

  window.CLAUDE_MODEL_OPTIONS = CLAUDE_MODEL_OPTIONS;
  window.ALIAS_TIERS = ALIAS_TIERS;
  window.modelShortName = modelShortName;
  window.aliasTiersFromMap = aliasTiersFromMap;
  window.formatAliasTierLabel = formatAliasTierLabel;
  window.loadOpenCodeModels = loadOpenCodeModels;
  window.loadQoderModels = loadQoderModels;
  window.readQoderModelsSync = readQoderModelsSync;
  window.loadCodebuddyModels = loadCodebuddyModels;
  window.loadCommandcodeModels = commandcodeCatalog.load;
  window.loadGrokModels = grokCatalog.load;
  window.loadAgyModels = agyCatalog.load;
  window.readAgyCurrentSync = agyCatalog.currentSync;
  const agyAccounts = new Map();
  const agyLoading = new Set();
  window.runConfigModelLabel = (cli, model, effort, accountId, defaultLabel, onReady) => {
    if (cli !== 'agy') return model || defaultLabel;
    if (accountId && !agyAccounts.has(accountId)) {
      const url = '/api/agy/models?accountId=' + encodeURIComponent(accountId);
      agyAccounts.set(accountId, createLiveCatalog('multicc.agy.models.v1.' + accountId, url, { keepCurrent: true, accountId }));
    }
    const catalog = accountId ? agyAccounts.get(accountId) : agyCatalog;
    const cached = catalog.snapshot();
    if (!cached && !agyLoading.has(catalog)) {
      agyLoading.add(catalog);
      catalog.load().then(() => {
        agyLoading.delete(catalog);
        if (catalog.snapshot()) onReady?.();
      });
    }
    if (!model) return cached?.current?.label ? defaultLabel + ' · ' + cached.current.label : defaultLabel;
    const providers = window.MultiCCProviderCatalog;
    const spec = providers?.agyAccountEfforts(accountId);
    return providers?.agyModelLabel(model, effort, spec?.concreteModels ? spec : (cached?.efforts?.agy ?? spec)) || model;
  };
  let agyAccountsSnapshot = null;
  let agyAccountsInflight = null;
  let agyAccountsLoadedAt = 0;
  const agyAccountsWaiters = new Set();
  function normalizeAgyAccountsPayload(data) {
    if (!data || !Array.isArray(data.accounts)) return null;
    return {
      accounts: data.accounts.filter(item => item && /^[a-f0-9]{16}$/.test(String(item.id || ''))),
      active: data.active ? String(data.active).trim() : null,
      local: data.local && typeof data.local === 'object' ? data.local : null,
    };
  }
  function formatAgyAccountName(account) {
    if (!account) return '';
    const id = String(account.id || '').trim();
    const label = String(account.label || '').trim();
    if (label && label !== id) return label;
    const email = String(account.email || '').trim();
    if (email) return email;
    return id ? `账号 ${id.slice(0, 6)}` : '';
  }
  function resolveAgyAccountFromSnapshot(snap, accountId) {
    const pinned = String(accountId || '').trim();
    if (!snap) return pinned ? `账号 ${pinned.slice(0, 6)}` : '';
    const list = snap.accounts || [];
    if (pinned) {
      const hit = list.find(item => item.id === pinned);
      return hit ? formatAgyAccountName(hit) : `账号 ${pinned.slice(0, 6)}`;
    }
    if (snap.active) {
      const active = list.find(item => item.id === snap.active);
      if (active) return formatAgyAccountName(active);
      return `账号 ${snap.active.slice(0, 6)}`;
    }
    const localEmail = snap.local && snap.local.loggedIn && String(snap.local.email || '').trim();
    if (localEmail) return localEmail;
    if (list.length > 0) return '本机默认';
    return '';
  }
  window.updateAgyAccountsCache = (payload) => {
    const normalized = normalizeAgyAccountsPayload(payload);
    if (!normalized) return;
    agyAccountsSnapshot = normalized;
    agyAccountsLoadedAt = Date.now();
  };
  window.runConfigAgyAccountLabel = (accountId, onReady) => {
    const stale = !agyAccountsSnapshot || (Date.now() - agyAccountsLoadedAt) > 60 * 1000;
    if (stale && typeof onReady === 'function') agyAccountsWaiters.add(onReady);
    if (stale && !agyAccountsInflight && typeof window.fetch === 'function') {
      agyAccountsInflight = window.fetch('/api/agy/accounts', { credentials: 'same-origin' })
        .then(r => (r && r.ok ? r.json() : null))
        .then(data => {
          const normalized = normalizeAgyAccountsPayload(data);
          if (normalized) {
            agyAccountsSnapshot = normalized;
            agyAccountsLoadedAt = Date.now();
            const callbacks = [...agyAccountsWaiters];
            agyAccountsWaiters.clear();
            for (const fn of callbacks) {
              try { fn(); } catch (_) {}
            }
          }
        })
        .catch(() => {})
        .finally(() => {
          agyAccountsWaiters.clear();
          agyAccountsInflight = null;
        });
    }
    return resolveAgyAccountFromSnapshot(agyAccountsSnapshot, accountId);
  };
  window.agyDefaultModelSuffix = (cli, onReady) => window.runConfigModelLabel(cli, '', '', null, '', onReady);
  window.readCodebuddyModelsSync = readCodebuddyModelsSync;
  window.loadCodexModels = loadCodexModels;
  window.watchCodexModels = watchCodexModels;
  window.readCodexModelCatalogSync = readCodexModelCatalogSync;
  window.codexModelOptions = codexModelOptions;
  window.syncCodexModelsIfDue = syncCodexModelsIfDue;
  window.codexModelLabel = codexModelLabel;
  window.loadClaudeModels = loadClaudeModels;
  window.readClaudeModelsSync = readClaudeModelsSync;
})();

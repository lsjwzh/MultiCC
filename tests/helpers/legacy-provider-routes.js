// Frozen from src/routes/providers.js before the Rust front-door migration of the providers cluster.
'use strict';

const { safeCode, sanitizePublicText } = require('./frozen-file-batch19/public-safety');
const { STALE_MS_DEFAULT } = require('./legacy-provider-limit-cache-entry');
const { providerLimitBar } = require('../../src/native/runtime').getQuotaBarView();

const DEFAULT_PROVIDER_IDS = Object.freeze({ claude: null, codex: null });
const MAX_PROBE_CANDIDATES = 20;
const MAX_PROBE_CANDIDATE_LENGTH = 200;
const { runSpeedtestRequest, createRoutingTest } = require('./legacy-provider-misc-routes');
const { isOfficialCodexOAuthProvider } = require('./frozen-bc29761b/codex/official-relay');
const { officialAccountIdFromProvider } = require('./frozen-bc29761b/official-accounts');
const { detachProviderReferences } = require('./legacy-provider-force-detach');
const { isValidIp } = require('./frozen-e960f6eb/providers/egress-ip');
const { reassignProviderSessions } = require('./frozen-batch34/provider-reassign');
const { parseCredential, relayRouteFromBaseUrl } = require('../../src/native/binding').relayShares;
const { nativeVendorOf } = require('./frozen-catalog-inputs/native-vendor');
const { CLAUDE_MODELS_FALLBACK } = require('./legacy-claude-models-route');
// Public catalog at e960f6eb, including the response order of the CLI and model maps.
const baselineEfforts = require('./frozen-e960f6eb/providers/catalog-efforts.json');

// The Node route predates CLI relay sharing. Its independent encoder follows
// the v3 wire format shipped in 47b7e219, before the e960f6eb migration base.
const CODE_PREFIX = 'mcrelay1.';

// Public model metadata only: the importer must start on a model the source
// actually serves (Codex Official has no model in config.toml).
function relayModelsOf(summary) {
  const source = summary || {};
  const models = [...new Set([
    source.model,
    ...(Array.isArray(source.modelOptions) ? source.modelOptions : []),
  ].map(value => String(value || '').trim())
    .filter(value => value && value.length <= 256))];
  // A Claude official account stores no canonical model id, so its share code
  // would carry no models at all and the importer would probe a hardcoded,
  // possibly retired default. Hand over the CLI-known current set instead.
  if (!models.length && source.isOfficial === true && source.appType === 'claude') {
    return CLAUDE_MODELS_FALLBACK.map(entry => entry.model).slice(0, 100);
  }
  return models.slice(0, 100);
}

function encodeRelayShareCode({ name, appType, baseUrl, models, relayShareId, authToken, mode }) {
  const list = Array.isArray(models) ? models : [];
  return CODE_PREFIX + Buffer.from(JSON.stringify({
    v: 3,
    kind: 'multicc-relay',
    name,
    appType,
    baseUrl,
    ...(list[0] ? { model: list[0], models: list } : {}),
    relayShareId,
    authToken,
    mode: appType === 'agy' || mode === 'cli' ? 'cli' : 'proxy',
  }), 'utf8').toString('base64url');
}

// A borrowed Claude line carries no canonical ANTHROPIC_MODEL: its share code
// only names a relay endpoint, so the provider summary is alias-only with an
// empty model list until the lender's catalog sync lands. The old speed test
// fell straight through to WIRE_DEFAULT_MODEL — a hardcoded id that outlives
// its upstream — so every borrowed Claude line probed a retired model and got
// `404 model: claude-sonnet-4-5`. Prefer what the provider actually serves:
// explicit env, then its relay catalog, then the CLI-known current models.
function wireModelId(value) {
  const model = String(value || '').trim();
  // `claude-opus-5[1m]` is a CLI context suffix; the wire only accepts the id.
  return model.replace(/\[[^\]]*\]$/, '').trim();
}

function preferredSpeedtestModel(values) {
  const models = (Array.isArray(values) ? values : [])
    .map(wireModelId)
    .filter(Boolean);
  if (!models.length) return '';
  const unique = [...new Set(models)];
  return unique.find(model => /haiku/i.test(model)) || unique[0];
}

function claudeSpeedtestModel(env, summary) {
  const explicit = [
    env.ANTHROPIC_MODEL,
    env.ANTHROPIC_DEFAULT_HAIKU_MODEL,
    env.ANTHROPIC_DEFAULT_SONNET_MODEL,
    summary && summary.model,
  ].map(value => (typeof value === 'string' ? value.trim() : '')).find(Boolean);
  if (explicit) return explicit;
  const fromCatalog = preferredSpeedtestModel(summary && summary.modelOptions);
  if (fromCatalog) return fromCatalog;
  if (relayRouteFromBaseUrl(env.ANTHROPIC_BASE_URL)) {
    // The bootstrap catalog a relay importer can read; cheap, current, and
    // accepts the retired 4-5 ids this fallback replaces.
    return preferredSpeedtestModel(CLAUDE_MODELS_FALLBACK.map(entry => entry.model));
  }
  return '';
}

// req.body.egressIpAllowlist arrives as an array (or is absent — leave the
// stored value untouched on PATCH, that's the `undefined` case) or `null`/`[]`
// to clear it. Anything containing a non-IP string is a config mistake, not a
// provider mismatch, so it is rejected here rather than silently dropped.
function parseEgressIpAllowlist(body) {
  const value = body.egressIpAllowlist;
  if (value === undefined) return undefined;
  if (value === null) return [];
  if (!Array.isArray(value)) throw new Error('egressIpAllowlist must be an array of IP addresses');
  const list = value.map(v => String(v).trim()).filter(Boolean);
  const invalid = list.find(ip => !isValidIp(ip));
  if (invalid) throw new Error(`egressIpAllowlist contains an invalid IP address: ${invalid}`);
  return list;
}

// Dedicated egress binding (official accounts only): `{pluginId, profileId}`.
// Absent leaves the stored binding untouched (PATCH), `null` clears it. Shape
// validation lives in providers/core.js — the last stop before disk — so this
// only normalizes the JSON envelope.
function parseEgressBinding(body) {
  const value = body.egressBinding;
  if (value === undefined || value === null) return value;
  if (typeof value !== 'object' || Array.isArray(value)) {
    throw new Error('egressBinding must be an object with pluginId and profileId');
  }
  return { pluginId: value.pluginId, profileId: value.profileId };
}

function publicError(error, fallback) {
  return sanitizePublicText(error && error.message, fallback);
}

function publicText(value, fallback) {
  return sanitizePublicText(typeof value === 'string' ? value : '', fallback);
}

function importErrorDto(error) {
  const dto = { error: publicError(error, 'provider import failed') };
  if (error && error.code) dto.code = safeCode(String(error.code), 'PROVIDER_IMPORT_FAILED');
  if (error && error.reason) dto.reason = publicText(error.reason, 'provider import failed');
  return dto;
}

function sanitizeProbeResult(result) {
  if (!result || typeof result !== 'object' || Array.isArray(result)) return result;
  const safe = { ...result };
  if (Object.prototype.hasOwnProperty.call(safe, 'error')) {
    safe.error = publicText(safe.error, 'provider probe failed');
  }
  if (Array.isArray(safe.tested)) {
    safe.tested = safe.tested.map((entry) => {
      if (!entry || typeof entry !== 'object' || Array.isArray(entry)) return entry;
      const item = { ...entry };
      if (Object.prototype.hasOwnProperty.call(item, 'error')) {
        item.error = publicText(item.error, 'provider probe failed');
      }
      if (Object.prototype.hasOwnProperty.call(item, 'reason')) {
        item.reason = publicText(item.reason, 'provider probe failed');
      }
      if (Object.prototype.hasOwnProperty.call(item, 'sample')) {
        item.sample = publicText(item.sample, 'provider probe output hidden');
      }
      return item;
    });
  }
  return safe;
}

function normalizeProbeCandidates(value) {
  if (value === undefined || value === null) return { ok: true, value: undefined };
  if (!Array.isArray(value)) {
    return { ok: false, status: 400, error: 'probe candidates must be an array' };
  }
  if (value.length > MAX_PROBE_CANDIDATES) {
    return { ok: false, status: 413, error: 'too many probe candidates' };
  }
  const candidates = [];
  for (const item of value) {
    if (typeof item !== 'string') {
      return { ok: false, status: 400, error: 'invalid probe candidate' };
    }
    const candidate = item.trim();
    if (!candidate || candidate.length > MAX_PROBE_CANDIDATE_LENGTH) {
      return { ok: false, status: 400, error: 'invalid probe candidate' };
    }
    if (!candidates.includes(candidate)) candidates.push(candidate);
  }
  return { ok: true, value: candidates };
}

function assertProviderRouteDeps(deps) {
  if (!deps || typeof deps !== 'object') throw new TypeError('provider route dependencies are required');
  const requiredFunctions = [
    'atomicWriteJson',
    'findProviderReferences',
    'getAuxConfig',
    'getClaudeOfficialViaProxy',
    'getPort',
  ];
  for (const name of requiredFunctions) {
    if (typeof deps[name] !== 'function') throw new TypeError(`provider route dependency missing: ${name}`);
  }
  if (!deps.fs || typeof deps.fs.readFileSync !== 'function') {
    throw new TypeError('provider route dependency missing: fs.readFileSync');
  }
  if (!deps.providers || !deps.providerRouterRuntime || !deps.persistedSessions
      || !deps.providerRelayShares
      || typeof deps.providerRelayShares.create !== 'function'
      || typeof deps.providerRelayShares.list !== 'function'
      || typeof deps.providerRelayShares.getCredential !== 'function'
      || typeof deps.providerRelayShares.revoke !== 'function'
      || typeof deps.providerRelayShares.revokeProvider !== 'function') {
    throw new TypeError('provider route runtime dependencies are required');
  }
  if (!deps.http || typeof deps.http.request !== 'function'
      || !deps.https || typeof deps.https.request !== 'function') {
    throw new TypeError('provider route HTTP dependencies are required');
  }
  if (!deps.providerDefaultsFile || !deps.claudeCmd) {
    throw new TypeError('provider route host values are required');
  }
  return deps;
}

function assertAppMethod(app, method) {
  if (!app || typeof app[method] !== 'function') {
    throw new TypeError(`Express app.${method} is required`);
  }
}

function createProviderRoutes(rawDeps) {
  const deps = assertProviderRouteDeps(rawDeps);
  const now = typeof deps.now === 'function' ? deps.now : Date.now;
  const URLCtor = deps.URL || URL;
  const setTimeoutFn = deps.setTimeout || setTimeout;
  const clearTimeoutFn = deps.clearTimeout || clearTimeout;
  const log = deps.logger || console;
  const providerDefaults = { ...DEFAULT_PROVIDER_IDS };

  // 子任务默认线路的归一化只由 Rust 决定。
  const subagentNative = () => typeof deps.getNative === 'function'
    ? deps.getNative()
    : require('../../src/native/runtime').getNative();
  function normalizeStoredSubagent(value) {
    const native = subagentNative();
    try {
      const parsed = JSON.parse(native.normalizeSubagentDefaults(JSON.stringify({ stored: value })));
      if (!parsed || typeof parsed !== 'object') return undefined;
      return { claude: parsed.claude ?? null, codex: parsed.codex ?? null };
    } catch (_) { return undefined; }
  }

  try {
    const stored = JSON.parse(deps.fs.readFileSync(deps.providerDefaultsFile, 'utf8'));
    providerDefaults.claude = stored.claude || null;
    providerDefaults.codex = stored.codex || null;
    // Only users who already used the feature see the key; everybody else keeps
    // the exact response shapes existing clients and tests deepEqual.
    if (Object.prototype.hasOwnProperty.call(stored, 'subagent')) {
      const normalized = normalizeStoredSubagent(stored.subagent);
      providerDefaults.subagent = normalized === undefined ? stored.subagent : normalized;
    }
  } catch (_) {
    // Missing or invalid legacy defaults keep the established null defaults.
  }

  if (typeof deps.providers.normalizeOfficialProviderId === 'function') {
    for (const cli of ['claude', 'codex']) providerDefaults[cli] = deps.providers.normalizeOfficialProviderId(cli, providerDefaults[cli]);
  }

  // Throws so callers that must answer "saved or not" (the subagent-defaults
  // sync) can defer every session mutation until the file write succeeded.
  function persistProviderDefaults(value = providerDefaults) {
    deps.atomicWriteJson(deps.providerDefaultsFile, value);
  }

  function saveProviderDefaults() {
    try {
      persistProviderDefaults();
    } catch (error) {
      log.error('[multicc] save provider-defaults failed:', publicError(error, 'save failed'));
      return false;
    }
    return true;
  }

  function validProviderId(cli, id) {
    const appType = deps.providers.appTypeForCli(cli);
    if (typeof deps.providers.normalizeOfficialProviderId === 'function') {
      id = deps.providers.normalizeOfficialProviderId(cli === 'codex-exp' ? 'codex' : cli === 'claude-exp' ? 'claude' : cli, id);
    }
    if (id == null || id === '') return { ok: true, value: null };
    // A vendor-native Auto line has no provider record; the lane itself owns the
    // account, so only the lane check applies.
    const nativeVendor = nativeVendorOf(id);
    if (nativeVendor !== null) {
      return cli === nativeVendor.cli ? { ok: true, value: String(id) } : { ok: false };
    }
    // Qoder CN remains vendor-managed. OpenCode and ZCode both support the two
    // MultiCC pools, so their provider ids are looked up globally and then
    // constrained by the provider's declared protocol compatibility.
    const appTypes = typeof deps.providers.appTypesForCli === 'function'
      ? deps.providers.appTypesForCli(cli)
      : (appType ? [appType] : []);
    if (!appTypes.length) return { ok: false };
    const globalPoolCli = appTypes.length > 1;
    const summary = deps.providerRouterRuntime.getProviderSummary(
      globalPoolCli ? undefined : appType,
      String(id),
    );
    if (!summary || !deps.providers.providerSupportsCli(summary, cli)) return { ok: false };
    return { ok: true, value: String(id) };
  }

  function mountCatalogRoutes(app) {
    assertAppMethod(app, 'get');

    // MultiCC owns this store. CC-Switch is consulted only as a read-only
    // import source by the explicit import endpoint mounted below.
    app.get('/api/providers', async (req, res) => {
      const appType = (req.query.appType || '').trim();
      const cli = (req.query.cli || '').trim();
      // Model pickers on both Web and App already read this endpoint.  Make
      // that existing read the automatic refresh trigger for imported relay
      // catalogs; the runtime is TTL-bound/in-flight-deduped, and any remote
      // failure keeps the durable last-known-good snapshot intact.
      if (deps.relayModelCatalogRuntime
          && typeof deps.relayModelCatalogRuntime.refreshDue === 'function') {
        try {
          await deps.relayModelCatalogRuntime.refreshDue({ appType, cli });
        } catch (_) { /* a catalog refresh must never hide the Provider list */ }
      }
      const ccSwitchStatus = deps.providers.getCcSwitchStatus();
      const subscriptions = require('../../src/native/binding').accountSubscriptionCache;
      await subscriptions.ready().catch(() => {});
      const providers = subscriptions.project(deps.providers.listProviders(
        appType === 'claude' || appType === 'codex' ? appType : undefined,
      )).filter(provider => !cli || deps.providers.providerSupportsCli(provider, cli));
      // 选择器先返回内存快照；后台刷新由 Rust 按账号应用一天 TTL/CLI 版本。
      if (deps.codexAccountModelCatalogRuntime && req.query.poll !== '1') {
        for (const provider of providers.filter(p => p.appType === 'codex' && p.isOfficial)) {
          try {
            Promise.resolve(deps.codexAccountModelCatalogRuntime.refreshProvider(provider.id)).catch(() => {});
          } catch (_) { /* 刷新不能阻塞列表 */ }
        }
      }
      const nowMs = now();
      const staleAfterMs = deps.limitCacheStaleMs || STALE_MS_DEFAULT;
      // Attach the persistent last-known-good limit summary (if any) to each
      // provider, and prune entries whose provider identity vanished (deleted /
      // renamed). `limit` is a safe projection — the cache never stores
      // credentials, and only summary/format fields are exposed here.
      let limits = null;
      const cache = deps.providerLimitCache;
      const recorder = deps.limitRecorder;
      if (cache) {
        try {
          if (recorder) cache.prune(recorder.liveKeys());
          limits = {};
          for (const provider of providers) {
            const entry = cache.get(provider.appType, provider.id);
            limits[`${provider.appType}:${provider.id}`] = entry ? {
              kind: entry.kind,
              status: entry.status,
              summary: entry.summary,
              // Keep the legacy summary for older clients; current clients
              // resolve the canonical bar's time tokens just like chat does.
              summaryText: entry.summaryText,
              bar: providerLimitBar({ ...entry,
                stale: !!(entry.fetchedAt != null && nowMs - entry.fetchedAt > staleAfterMs) }, nowMs),
              fetchedAt: entry.fetchedAt,
              updatedAt: entry.updatedAt,
              lastError: entry.lastError,
              lastErrorAt: entry.lastErrorAt,
              stale: !!(entry.fetchedAt != null && nowMs - entry.fetchedAt > staleAfterMs),
            } : null;
          }
        } catch (_) { /* cache must never break the catalog */ }
      }
      const providersWithLimits = limits
        ? providers.map(provider => ({ ...provider, limit: limits[`${provider.appType}:${provider.id}`] || null }))
        : providers;
      res.json({
        available: true,
        ccSwitchAvailable: ccSwitchStatus.available,
        ccSwitchStatus,
        providers: providersWithLimits.map(provider => {
          if (!provider.virtual) return provider;
          try { return { ...provider, virtualStatus: require('../../src/native/binding').virtualProvider.status(provider, deps.providers.listProviders()) }; }
          catch (_) { return { ...provider, virtualStatus: { availableCount: 0, error: '请更新 Rust 模块并手动重启服务' } }; }
        }),
        defaults: providerDefaults,
        stats: deps.providers.getProviderUsageStats().stats,
        // Old clients ignore extra top-level fields; new clients use this to
        // decide whether a provider's `limit` counts as fresh without duplicating
        // the staleness constant in two codebases.
        limitCacheStaleMs: cache ? staleAfterMs : null,
        efforts: baselineEfforts,
      });
    });

    app.get('/api/providers/stats', (req, res) => {
      try {
        res.json(deps.providers.getProviderUsageStats());
      } catch (error) {
        res.status(500).json({ error: publicError(error, 'provider stats failed') });
      }
    });
  }

  function mountManagementRoutes(app) {
    for (const method of ['get', 'post', 'patch', 'delete', 'put']) assertAppMethod(app, method);
    // 子任务默认线路 + 一键同步：公开路由由 Rust 前门独占（native/gateway/），这里只剩
    // 前门回调的宿主端口：会话表/provider 事实、默认值落盘与逐会话 PATCH。
    require('./frozen-batch32/subagent-defaults-host').mountSubagentDefaultsHostRoute(app, {
      providerDefaults,
      sessions: deps.persistedSessions,
      validProviderId,
      providers: deps.providers,
      applySessionPatch: deps.applySessionPatch,
      previewSessionPatch: deps.previewSessionPatch,
      persistDefaults: persistProviderDefaults,
      ...(typeof deps.isLocalRequest === 'function' ? { isLocal: deps.isLocalRequest } : {}),
    });

    app.post('/api/providers/import', (req, res) => {
      try {
        res.json({ ok: true, ...deps.providers.importFromCcSwitch() });
      } catch (error) {
        res.status(400).json(importErrorDto(error));
      }
    });

    app.post('/api/providers', (req, res) => {
      try {
        const egressIpAllowlist = parseEgressIpAllowlist(req.body);
        const egressBinding = parseEgressBinding(req.body);
        const result = deps.providers.createProvider({
          appType: (req.body.appType || '').trim(),
          name: req.body.name,
          baseUrl: (req.body.baseUrl || '').trim(),
          authToken: (req.body.authToken || '').trim(),
          model: (req.body.model || '').trim(),
          models: req.body.models,
          ...(req.body.apiFormat !== undefined ? { apiFormat: req.body.apiFormat } : {}),
          settingsConfig: req.body.settingsConfig,
          ...(req.body.virtual !== undefined ? { virtual: req.body.virtual } : {}),
          aliasMap: req.body.aliasMap,
          ...(egressIpAllowlist !== undefined ? { egressIpAllowlist } : {}),
          ...(egressBinding !== undefined ? { egressBinding } : {}),
        });
        res.json({ ok: true, ...result });
      } catch (error) {
        res.status(400).json({ error: publicError(error, 'provider create failed') });
      }
    });

    app.patch('/api/providers/:appType/:id', (req, res) => {
      try {
        const egressIpAllowlist = parseEgressIpAllowlist(req.body);
        const egressBinding = parseEgressBinding(req.body);
        deps.providers.updateProvider(req.params.appType, req.params.id, {
          name: req.body.name,
          baseUrl: req.body.baseUrl,
          authToken: req.body.authToken,
          model: req.body.model,
          models: req.body.models,
          ...(req.body.apiFormat !== undefined ? { apiFormat: req.body.apiFormat } : {}),
          settingsConfig: req.body.settingsConfig,
          ...(req.body.virtual !== undefined ? { virtual: req.body.virtual } : {}),
          aliasMap: req.body.aliasMap,
          ...(egressIpAllowlist !== undefined ? { egressIpAllowlist } : {}),
          ...(egressBinding !== undefined ? { egressBinding } : {}),
        });
        res.json({ ok: true });
      } catch (error) {
        res.status(400).json({ error: publicError(error, 'provider update failed') });
      }
    });

    app.delete('/api/providers/:appType/:id', async (req, res, next) => {
      try {
        const references = deps.findProviderReferences({
          appType: req.params.appType,
          providerId: req.params.id,
          sessions: deps.persistedSessions,
          defaults: providerDefaults,
          aux: deps.getAuxConfig(),
        });
        const force = ['1', 'true'].includes(String(req.query.force || '').toLowerCase());
        const forceable = typeof deps.applySessionPatch === 'function' && typeof deps.clearAuxProvider === 'function';
        if (references.length && !(force && forceable)) {
          return res.status(409).json({
            error: 'provider is still referenced',
            code: 'PROVIDER_IN_USE',
            references,
            forceable,
          });
        }
        let detached = [];
        if (references.length) {
          const result = detachProviderReferences({
            providerId: req.params.id,
            references,
            sessions: deps.persistedSessions,
            applySessionPatch: deps.applySessionPatch,
            clearDefault: (cli) => { if (providerDefaults[cli] === req.params.id) { providerDefaults[cli] = null; saveProviderDefaults(); } },
            clearAuxProvider: deps.clearAuxProvider,
          });
          if (result.failed.length) {
            return res.status(409).json({
              error: 'provider references could not all be detached',
              code: 'PROVIDER_DETACH_FAILED',
              references: result.failed,
              detached: result.detached,
              forceable: false,
            });
          }
          detached = result.detached;
          log.warn?.(`[multicc] force-deleting provider ${req.params.appType}/${req.params.id}: detached ${detached.length} reference(s)`);
        }
        const ok = deps.providers.deleteProvider(req.params.appType, req.params.id);
        if (ok) await deps.providerRelayShares.revokeProvider(req.params.appType, req.params.id);
        res.json(references.length ? { ok, forced: true, detached } : { ok });
      } catch (error) {
        res.status(400).json({ error: publicError(error, 'provider delete failed') });
      }
    });

    app.post('/api/providers/:appType/:id/probe', async (req, res) => {
      try {
        const provider = deps.providers.getProvider(req.params.appType, req.params.id);
        if (!provider) return res.status(404).json({ error: 'provider not found' });
        const candidates = normalizeProbeCandidates(req.body && req.body.candidates);
        if (!candidates.ok) return res.status(candidates.status).json({ error: candidates.error });
        // The probe used to spawn the CLI with the provider's raw env — i.e.
        // straight at the vendor endpoint, with the vendor credential in a
        // throwaway child process, measuring a path production traffic never
        // takes. Materialize the same loopback route a real turn gets; the
        // probe then measures the hop multicc actually uses (null = nothing to
        // probe, the entry has no upstream base URL).
        const routeEnv = deps.providers.claudeProbeRouteEnv(
          req.params.appType,
          req.params.id,
          deps.getPort(),
        );
        const result = routeEnv
          ? await deps.providers.probeRelayModels(routeEnv, candidates.value, deps.claudeCmd)
          : { tested: [], accepted: [], error: 'no base url' };
        res.json(sanitizeProbeResult(result));
      } catch (error) {
        res.status(400).json({ error: publicError(error, 'provider probe failed') });
      }
    });

    app.post('/api/providers/:appType/:id/speedtest', async (req, res) => {
      const startedAt = now();
      const elapsed = () => now() - startedAt;
      try {
        const provider = deps.providers.getProvider(req.params.appType, req.params.id);
        if (!provider) return res.status(404).json({ ok: false, ms: elapsed(), error: 'provider not found' });
        const config = typeof provider.settingsConfig === 'string'
          ? JSON.parse(provider.settingsConfig)
          : (provider.settingsConfig || {});
        const env = (config && config.env) || {};

        const officialCodex = isOfficialCodexOAuthProvider(provider);
        // Both codex shapes now measure the SAME route a real turn takes: a
        // loopback POST to the host-owned codex proxy, which resolves the
        // account credential (official) or the provider's stored key
        // (third-party) and dials the vendor itself. The endpoint and the
        // credential therefore never enter this process's request headers. The
        // old third-party path dialed the vendor directly — a path production
        // traffic never takes, so the number it reported could disagree with
        // what turns actually do.
        const runCodexHostSpeedtest = ({ model }) => runSpeedtestRequest({
          client: deps.http,
          requestOptions: {
            hostname: '127.0.0.1', port: deps.getPort(),
            path: `/codex-proxy/${encodeURIComponent(req.params.id)}/responses`,
            method: 'POST',
            headers: { 'Content-Type': 'application/json', Accept: 'text/event-stream' },
          },
          body: JSON.stringify({
            model, instructions: 'Reply with only OK.',
            input: [{ role: 'user', content: [{ type: 'input_text', text: 'hi' }] }],
            stream: true, store: false,
          }),
          model, res, elapsed, setTimeoutFn, clearTimeoutFn,
          streamProtocol: 'responses',
        });

        if (officialCodex) {
          const summary = deps.providerRouterRuntime.getProviderSummary('codex', req.params.id) || {};
          const model = summary.model || (summary.modelOptions || [])[0];
          if (!model) return res.json({ ok: false, ms: elapsed(), error: '官方模型目录为空，请先登录 Codex 并刷新模型列表' });
          await runCodexHostSpeedtest({ model });
          return;
        }

        if (req.params.appType === 'codex') {
          // Capability pre-check only — the target's own url/apiKey are no
          // longer used here (the hop owns them). canDirect is false for an
          // OAuth-subscription codex entry that is not the official provider,
          // which has no HTTP credential for the hop to forward.
          const target = deps.providers.resolveCodexDirectHttp(req.params.id);
          if (!target.canDirect) {
            return res.json({
              ok: false,
              ms: elapsed(),
              error: publicText(target.reason, 'OAuth 订阅型 provider 不支持测速'),
            });
          }
          const model = (target.modelOptions && target.modelOptions[0])
            || target.model
            || 'gpt-4o-mini';
          await runCodexHostSpeedtest({ model });
          return;
        }

        const hasKey = Boolean(env.ANTHROPIC_API_KEY || env.ANTHROPIC_AUTH_TOKEN);
        const isOfficial = req.params.id === 'claude-official' || !!officialAccountIdFromProvider(provider);
        const canDirect = (env.ANTHROPIC_BASE_URL && hasKey) || isOfficial;
        if (!canDirect) {
          return res.json({
            ok: false,
            ms: elapsed(),
            error: '缺少 API Key 或 Base URL',
          });
        }

        const speedtestSummary = deps.providerRouterRuntime.getProviderSummary(
          'claude',
          req.params.id,
        ) || {};
        const model = claudeSpeedtestModel(env, speedtestSummary)
          || deps.providers.WIRE_DEFAULT_MODEL;
        const isOfficialOAuth = isOfficial && !hasKey;
        const body = JSON.stringify({
          model,
          max_tokens: 1,
          ...(isOfficialOAuth
            ? { system: [{ type: 'text', text: 'You are Claude Code, Anthropic\'s official CLI for Claude.' }] }
            : {}),
          messages: [{ role: 'user', content: 'hi' }],
        });

        await runSpeedtestRequest({
          client: deps.http,
          requestOptions: {
            hostname: '127.0.0.1',
            port: deps.getPort(),
            path: `/claude-proxy/${encodeURIComponent(req.params.id)}/speedtest/v1/messages?beta=true`,
            method: 'POST',
            headers: {
              'Content-Type': 'application/json',
              Authorization: 'multicc-speedtest',
              'anthropic-version': '2023-06-01',
              'x-api-key': 'multicc-speedtest',
              ...(isOfficialOAuth ? { 'x-app': 'cli' } : {}),
            },
          },
          body,
          model,
          res,
          elapsed,
          setTimeoutFn,
          clearTimeoutFn,
        });
      } catch (error) {
        res.json({ ok: false, ms: elapsed(), error: publicError(error, 'provider speedtest failed') });
      }
    });

    // Batch reassignment of every session bound to this provider
    // (「批量迁移会话…」). Listing/planning/simulation live in
    // src/provider-reassign.js; this route only resolves the two provider
    // records and hands the per-session move to the ordinary session PATCH, so
    // a bulk move behaves exactly like N manual switches in the AI dialog.
    // Body: { targetProviderId?, dryRun? }. Omit targetProviderId (dry-run only)
    // to get the bound-session list plus the compatible targets for the UI.
    app.post('/api/providers/:appType/:id/reassign-sessions', (req, res) => {
      const appType = String(req.params.appType || '').trim();
      if (appType !== 'claude' && appType !== 'codex') {
        return res.status(400).json({ error: 'invalid app type' });
      }
      const sourceProvider = deps.providers.getProvider(appType, req.params.id);
      if (!sourceProvider) return res.status(404).json({ error: 'provider not found' });
      const body = (req.body && typeof req.body === 'object') ? req.body : {};
      const rawTarget = body.targetProviderId;
      const targetProviderId = rawTarget == null || rawTarget === '' ? null : String(rawTarget).trim();
      const dryRun = body.dryRun === true || body.dryRun === '1' || body.dryRun === 'true';
      if (targetProviderId === req.params.id) {
        return res.status(400).json({ error: 'target provider must differ from the source' });
      }
      if (!targetProviderId && !dryRun) {
        return res.status(400).json({ error: 'targetProviderId is required' });
      }
      let targetProvider = null;
      if (targetProviderId) {
        // Provider ids are globally unique, so the target may live in the other
        // pool (an OpenCode/ZCode session can move across pools).
        targetProvider = deps.providers.getProvider(undefined, targetProviderId);
        if (!targetProvider) return res.status(404).json({ error: 'target provider not found' });
      }
      if (typeof deps.applySessionPatch !== 'function') {
        return res.status(409).json({ error: 'session patch runtime unavailable' });
      }
      try {
        res.json(reassignProviderSessions({
          appType,
          providerId: req.params.id,
          sourceProvider,
          targetProviderId,
          targetProvider,
          dryRun,
          sessions: deps.persistedSessions,
          references: deps.findProviderReferences({
            appType,
            providerId: req.params.id,
            sessions: deps.persistedSessions,
            defaults: providerDefaults,
            aux: deps.getAuxConfig(),
          }),
          listProviders: () => deps.providers.listProviders(),
          validProviderId,
          applySessionPatch: deps.applySessionPatch,
          previewSessionPatch: deps.previewSessionPatch,
        }));
      } catch (error) {
        res.status(400).json({ error: publicError(error, 'provider reassignment failed') });
      }
    });

    // Each exported relay receives its own provider-scoped credential. The
    // share code discloses it once; durable inventory stores only its hash and
    // usage counters. No server-wide credential can open provider relays.
    app.post('/api/providers/:appType/:id/relay-share', async (req, res, next) => {
      const provider = deps.providers.getProvider(req.params.appType, req.params.id);
      if (!provider) return res.status(404).json({ error: 'provider not found' });
      let parsed = null;
      try { parsed = new URLCtor(String((req.body && req.body.publicBaseUrl) || '').trim()); } catch (_) {}
      if (!parsed || (parsed.protocol !== 'http:' && parsed.protocol !== 'https:')) {
        return res.status(400).json({ error: 'publicBaseUrl must be an http(s) URL' });
      }
      const base = parsed.origin;
      const relayBaseUrl = req.params.appType === 'agy'
        ? `${base}/agy-proxy/${encodeURIComponent(req.params.id)}`
        : req.params.appType === 'codex'
        ? `${base}/codex-proxy/${encodeURIComponent(req.params.id)}`
        : `${base}/claude-proxy/${encodeURIComponent(req.params.id)}/remote`;
      const summary = deps.providerRouterRuntime.getProviderSummary(
        req.params.appType,
        req.params.id,
      ) || {};
      const relayModels = relayModelsOf(summary);
      const requestedMode = req.body && req.body.mode;
      const mode = req.params.appType === 'agy' ? 'cli'
        : (typeof requestedMode === 'string' ? requestedMode.trim() : 'proxy');
      if (mode !== 'proxy' && mode !== 'cli') {
        return res.status(400).json({ error: 'mode must be "proxy" or "cli"' });
      }
      const relayName = `${provider.name || req.params.id} · 远程共享`;
      try {
        const created = await deps.providerRelayShares.create({
          appType: req.params.appType,
          providerId: req.params.id,
          providerName: provider.name || req.params.id,
          publicBaseUrl: base,
          relayBaseUrl,
          mode,
          token: req.body && req.body.token,
          label: req.body && req.body.label,
        });
        const code = encodeRelayShareCode({
          name: relayName,
          appType: req.params.appType,
          baseUrl: relayBaseUrl,
          models: relayModels,
          relayShareId: created.share.id,
          authToken: created.credential,
          mode,
        });
        res.json({ ok: true, code, baseUrl: relayBaseUrl, share: created.share });
      } catch (error) {
        if (error && error.code === 'RELAY_TOKEN_INVALID') {
          return res.status(400).json({
            error: '共享凭据必须为 8–128 位无空格 ASCII 字符',
            code: 'RELAY_TOKEN_INVALID',
          });
        }
        return res.status(400).json({ error: publicError(error, 'relay share create failed') });
      }
    });

    // Explicit refresh seam for diagnostics/administration.  Normal clients do
    // not need to call it: GET /api/providers performs the same sync when due.
    app.post('/api/providers/:appType/:id/relay-models/sync', async (req, res) => {
      if (!deps.providers.getProvider(req.params.appType, req.params.id)) {
        return res.status(404).json({ ok: false, reason: 'not_found' });
      }
      const runtime = deps.relayModelCatalogRuntime;
      if (!runtime || typeof runtime.syncProvider !== 'function') {
        return res.status(503).json({ ok: false, reason: 'relay_model_sync_unavailable' });
      }
      const result = await runtime.syncProvider(req.params.appType, req.params.id, { force: true });
      if (!result.ok && result.reason === 'not_relay') return res.status(400).json(result);
      if (!result.ok) return res.status(502).json(result);
      return res.json(result);
    });

    app.get('/api/provider-relay-shares', async (req, res, next) => {
      try { res.json({
        shares: await deps.providerRelayShares.list({
          appType: req.query.appType,
          providerId: req.query.providerId,
        }),
      }); } catch (error) { next(error); }
    });

    app.delete('/api/provider-relay-shares/:id', async (req, res, next) => {
      try {
        const share = await deps.providerRelayShares.revoke(req.params.id);
        if (!share) return res.status(404).json({ error: 'relay share not found' });
        return res.json({ ok: true, share });
      } catch (error) {
        return res.status(500).json({ error: publicError(error, 'relay share revoke failed') });
      }
    });

    // Re-copy a recorded share. The credential comes back from the sealed copy
    // kept at creation time, so the owner never has to mint a new code (and
    // re-distribute it) just to hand the same link to one more person. Revoked
    // shares and ones created before sealing existed answer 410 / 409.
    app.get('/api/provider-relay-shares/:id/code', async (req, res, next) => {
      try {
        const found = await deps.providerRelayShares.getCredential(req.params.id);
        if (!found.ok) {
          if (found.code === 'not_found') return res.status(404).json({ error: 'relay share not found', code: found.code });
          if (found.code === 'revoked') return res.status(410).json({ error: '这条分享已撤销，无法再复制', code: found.code });
          return res.status(409).json({ error: '这条分享创建于旧版本，凭据未留存，无法再复制；请新建一条', code: found.code });
        }
        const { share } = found;
        const provider = deps.providers.getProvider(share.appType, share.providerId);
        if (!provider) return res.status(404).json({ error: 'provider not found' });
        const summary = deps.providerRouterRuntime.getProviderSummary(share.appType, share.providerId) || {};
        const code = encodeRelayShareCode({
          name: `${provider.name || share.providerId} · 远程共享`,
          appType: share.appType,
          baseUrl: share.relayBaseUrl,
          models: relayModelsOf(summary),
          relayShareId: share.id,
          authToken: found.credential,
          mode: typeof share.mode === 'string' ? share.mode.trim() : undefined,
        });
        return res.json({ ok: true, code, baseUrl: share.relayBaseUrl, share });
      } catch (error) {
        return res.status(500).json({ error: publicError(error, 'relay share copy failed') });
      }
    });

    // Re-copy the original import info of a provider that was itself imported
    // through a share code (its base URL points at another instance's relay
    // endpoint). Works for any provider that holds a relay credential, so an
    // importer can pass the same line on without going back to the lender.
    app.get('/api/providers/:appType/:id/relay-import-code', (req, res) => {
      const provider = deps.providers.getProvider(req.params.appType, req.params.id);
      if (!provider) return res.status(404).json({ error: 'provider not found' });
      const summary = deps.providerRouterRuntime.getProviderSummary(req.params.appType, req.params.id) || {};
      const route = relayRouteFromBaseUrl(summary.baseUrl);
      const token = typeof deps.providers.getRelayImportToken === 'function'
        ? deps.providers.getRelayImportToken(req.params.appType, req.params.id) : '';
      const credential = parseCredential(token);
      if (!route || route.appType !== req.params.appType || !credential) {
        return res.status(400).json({ error: '这不是通过分享码导入的借道线路', code: 'not_relay_import' });
      }
      const code = encodeRelayShareCode({
        name: provider.name || summary.name || req.params.id,
        appType: req.params.appType,
        baseUrl: route.url,
        models: relayModelsOf(summary),
        relayShareId: credential.id,
        authToken: token,
        mode: summary.cliRelay === true ? 'cli' : 'proxy',
      });
      return res.json({ ok: true, code, baseUrl: route.url });
    });

    app.get('/api/provider-defaults', (req, res) => res.json(providerDefaults));
    app.put('/api/provider-defaults', (req, res) => {
      const nextDefaults = { ...providerDefaults };
      for (const cli of ['claude', 'codex']) {
        if (req.body[cli] !== undefined) {
          const value = validProviderId(cli, req.body[cli]);
          if (!value.ok) return res.status(400).json({ error: `invalid ${cli} provider id` });
          nextDefaults[cli] = value.value;
        }
      }
      Object.assign(providerDefaults, nextDefaults);
      saveProviderDefaults();
      res.json({ ok: true, defaults: providerDefaults });
    });

    // Lives here rather than in server.js (at its line budget): the Auto
    // Provider editor's "测试一下" for difficulty routing.
    (deps.autoProviderRoutingTest || createRoutingTest()).mount(app);
  }

  return Object.freeze({
    providerDefaults,
    validProviderId,
    mountCatalogRoutes,
    mountManagementRoutes,
  });
}

function mountProviderRoutes(app, deps) {
  const routes = createProviderRoutes(deps);
  routes.mountCatalogRoutes(app);
  routes.mountManagementRoutes(app);
  return routes;
}

module.exports = {
  DEFAULT_PROVIDER_IDS,
  assertProviderRouteDeps,
  createProviderRoutes,
  importErrorDto,
  mountProviderRoutes,
  publicError,
  sanitizeProbeResult,
};

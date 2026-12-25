'use strict';

// Client-side guard for per-provider quota protection in the Provider editor.
//
// Quota guard is configured individually per provider (both official accounts
// and custom providers) inside the provider settings dialog rather than as a
// single global card on the Provider page.

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const ROOT = path.join(__dirname, '..');
const SOURCE = fs.readFileSync(path.join(ROOT, 'public', 'air-provider.js'), 'utf8');
const CATALOG_SOURCE = fs.readFileSync(path.join(ROOT, 'public', 'provider-catalog.js'), 'utf8');

test('global quota-guard card and settings endpoint calls are removed from the Provider page', () => {
  assert.doesNotMatch(SOURCE, /air-quota-guard-card/);
  assert.doesNotMatch(SOURCE, /\/api\/settings\/quota-guard/);
  assert.doesNotMatch(SOURCE, /quotaGuardCard\(/);
});

test('local terminal switcher covers Claude, Codex, AGY, OpenCode, ZCode, Kimi and supports local proxy mode', () => {
  const localCliSource = fs.readFileSync(path.join(ROOT, 'public', 'air-provider-local-cli.js'), 'utf8');
  const html = fs.readFileSync(path.join(ROOT, 'public', 'air.html'), 'utf8');
  assert.ok(
    html.indexOf('src="air-provider-local-cli.js"') > 0
      && html.indexOf('src="air-provider-local-cli.js"') < html.indexOf('src="air-provider.js"'),
    'air.html loads air-provider-local-cli.js before air-provider.js',
  );
  assert.match(localCliSource, /panel\.id = 'air-local-cli-panel'/);
  for (const cli of ['claude', 'codex', 'agy', 'opencode', 'zcode', 'kimi']) {
    assert.match(localCliSource, new RegExp(`'${cli}'`), `local CLI switcher references ${cli}`);
  }
  assert.match(localCliSource, /viaLocalProxy: true/);
  assert.match(localCliSource, /air-provider-apply/);
  const zh = JSON.parse(fs.readFileSync(path.join(ROOT, 'app', 'assets', 'i18n', 'zh.json'), 'utf8'));
  const en = JSON.parse(fs.readFileSync(path.join(ROOT, 'app', 'assets', 'i18n', 'en.json'), 'utf8'));
  const combined = `${SOURCE}\n${localCliSource}`;
  const keys = [...new Set(combined.match(/airLocalCli[A-Za-z]+/g))];
  assert.ok(keys.length >= 14, `expected Local CLI keys, saw ${keys.join(', ')}`);
  for (const key of keys) {
    assert.ok(zh[key], `zh.json is missing ${key}`);
    assert.ok(en[key], `en.json is missing ${key}`);
  }
});

test('unified add-provider hub consolidates accounts, API keys, import, virtual, and ZCode/Kimi', () => {
  const admin = fs.readFileSync(path.join(ROOT, 'public', 'air-admin.js'), 'utf8');
  const renderProviderBody = admin.slice(admin.indexOf('function renderProvider(context)'), admin.indexOf('function renderSecrets(context)'));
  assert.doesNotMatch(renderProviderBody, /airAdminAdvancedAccounts|toggleAdvanced/, 'top header drops redundant More Connections button');
  assert.match(SOURCE, /id="air-provider-hub-import"/, 'import lives inside the Add Provider hub');
  assert.match(SOURCE, /data-provider-import-code/, 'share code import lives inside the Add Provider hub');
  assert.match(SOURCE, /id="air-provider-import"/, 'cc-switch sync lives inside the Add Provider hub');
  assert.match(SOURCE, /data-provider-virtual/, 'virtual provider creation lives inside the Add Provider hub');
  assert.match(SOURCE, /data-provider-native/, 'ZCode / Kimi standalone connection lives inside the Add Provider hub');
  assert.match(SOURCE, /renderNative\(nativeFields, context\)/, 'ZCode / Kimi renders inside the unified dialog');
});

test('Global Smart badge opens an editor reusing run-config smart/JEV/exclude controls without clobbering user presets', () => {
  assert.match(SOURCE, /id = 'air-global-smart-trigger'/);
  assert.match(SOURCE, /id = 'air-global-smart-edit'/);
  assert.match(SOURCE, /dialog\.id = 'air-global-smart-dialog'/);
  assert.match(SOURCE, /controls\.createSmartSection\(/, 'reuses shared smart routing section');
  assert.match(SOURCE, /controls\.createJevPanel\(/, 'reuses shared JEV connection panel');
  assert.match(SOURCE, /controls\.createSmartExcludeList\(/, 'reuses shared exclude list control');
  assert.match(SOURCE, /controls\.collectPrimarySmartLines\(/, 'reuses shared primary line collector');
  assert.match(SOURCE, /controls\.createOfficialOverrideStore\(/, 'reuses shared official override cache store');
  assert.match(SOURCE, /GLOBAL_SMART_EVALUATORS = Object\.freeze\(\['aux', 'jev', 'local'\]\)/, 'supports aux, jev, and local evaluators');
  assert.match(SOURCE, /context\.api\('\/api\/run-config\/presets'\)/);
  assert.match(SOURCE, /context\.api\('\/api\/run-config\/presets', \{\s*presets: \[next, \.\.\.userPresets\],\s*\}, 'PUT'\)/);
  const zh = JSON.parse(fs.readFileSync(path.join(ROOT, 'app', 'assets', 'i18n', 'zh.json'), 'utf8'));
  const en = JSON.parse(fs.readFileSync(path.join(ROOT, 'app', 'assets', 'i18n', 'en.json'), 'utf8'));
  const keys = [...new Set(SOURCE.match(/airGlobalSmart[A-Za-z]+/g))];
  assert.ok(keys.length >= 10, `expected Global Smart keys, saw ${keys.join(', ')}`);
  for (const key of keys) {
    assert.ok(zh[key], `zh.json is missing ${key}`);
    assert.ok(en[key], `en.json is missing ${key}`);
  }
});

test('per-provider quota guard controls live inside the provider editor dialog', () => {
  assert.match(SOURCE, /<details id="air-provider-quota-guard">/);
  assert.match(SOURCE, /name="quotaGuardEnabled"/);
  for (const field of ['quotaGuardFiveHour', 'quotaGuardWeekly', 'quotaGuardMonthly']) {
    assert.match(SOURCE, new RegExp(`name="${field}" min="1" max="100"`));
  }
  assert.match(SOURCE, /body = \{ egressIpAllowlist, quotaGuard \};/);
  assert.match(SOURCE, /egressIpAllowlist,\s*\n\s*quotaGuard,/);
});

test('provider cards surface per-provider quota guard tags and catalog preserves quotaGuard', () => {
  assert.match(SOURCE, /airProviderQuotaGuardTag/);
  assert.match(SOURCE, /airProviderQuotaGuardOffTag/);
  assert.match(CATALOG_SOURCE, /quotaGuard: normalizeQuotaGuard\(value\.quotaGuard\)/);
});

test('every quota guard i18n key used by air-provider.js exists in both catalogs', () => {
  const zh = JSON.parse(fs.readFileSync(path.join(ROOT, 'app', 'assets', 'i18n', 'zh.json'), 'utf8'));
  const en = JSON.parse(fs.readFileSync(path.join(ROOT, 'app', 'assets', 'i18n', 'en.json'), 'utf8'));
  const keys = [
    ...new Set([
      ...(SOURCE.match(/airQuotaGuard[A-Za-z]+/g) || []),
      ...(SOURCE.match(/airProviderQuotaGuard[A-Za-z]+/g) || []),
    ]),
  ];
  assert.ok(keys.length >= 8, `expected per-provider quota guard keys, saw ${keys.join(', ')}`);
  for (const key of keys) {
    assert.ok(zh[key], `zh.json is missing ${key}`);
    assert.ok(en[key], `en.json is missing ${key}`);
  }
});

test('provider page organizes routes, terminal sync, and usage into 3 scene tabs with Simple/Expert view toggle', () => {
  const localCliSource = fs.readFileSync(path.join(ROOT, 'public', 'air-provider-local-cli.js'), 'utf8');
  assert.match(SOURCE, /dataset\.scenePanel = 'accounts'/);
  assert.match(SOURCE, /dataset\.scenePanel = 'terminal'/);
  assert.match(SOURCE, /dataset\.scenePanel = 'usage'/);
  assert.match(localCliSource, /viewToggle\.id = 'air-provider-view-toggle'/);
  assert.match(SOURCE, /is-expert-view/);
  assert.match(SOURCE, /air-provider-card-details/, 'specs, subscription, and reset cards stay inside collapsible card details without dropping data');
  const controlsSource = fs.readFileSync(path.join(ROOT, 'public', 'run-config-controls.js'), 'utf8');
  assert.match(controlsSource, /rc-smart-advanced/, 'shared createSmartSection layers advanced evaluation controls in a collapsible fold for both Global Smart and Auto-Pick');
  assert.match(SOURCE, /smartSection\.advancedBody \|\| smartSection\.smartBox/, 'Global Smart mounts JEV inside the shared advanced fold');
  assert.match(localCliSource, /air-provider-share-panel/, 'usage & sharing scene preserves share records and share-code import');
  assert.match(SOURCE, /const renderedUsage = page\.querySelector\('\.air-usage'\)/, 'existing full MultiCCAirUsage panel mounts inside the usage scene');

  assert.match(localCliSource, /air-local-cli-explainer/);
  assert.match(localCliSource, /airLocalCliExplainerTitle/);
  assert.match(localCliSource, /airLocalCliHintNative/);

  const zh = JSON.parse(fs.readFileSync(path.join(ROOT, 'app', 'assets', 'i18n', 'zh.json'), 'utf8'));
  const en = JSON.parse(fs.readFileSync(path.join(ROOT, 'app', 'assets', 'i18n', 'en.json'), 'utf8'));
  const newKeys = [
    'airProviderDefaultsQuestion',
    'airProviderSceneAccounts',
    'airProviderSceneTerminal',
    'airProviderSceneUsage',
    'airProviderViewSimple',
    'airProviderViewExpert',
    'airProviderFilterAll',
    'airProviderFilterAccount',
    'airProviderFilterApiKey',
    'airProviderFilterVirtual',
    'airProviderFilterAgy',
    'airProviderCardSpecsSummary',
    'airProviderCardSpecsAccountSummary',
    'airGlobalSmartAdvancedSummary',
    'airLocalCliExplainerTitle',
  ];
  for (const key of newKeys) {
    assert.ok(zh[key], `zh.json is missing ${key}`);
    assert.ok(en[key], `en.json is missing ${key}`);
  }
});

test('the module still evaluates cleanly', () => {
  const context = vm.createContext({
    t: key => key,
    window: {
      t: key => key,
      document: { getElementById: () => null, body: { append() {} }, querySelectorAll: () => [] },
      location: { search: '' },
      setInterval: () => 0,
    },
    URLSearchParams,
  });
  vm.runInContext(SOURCE, context, { filename: 'air-provider.js' });
  assert.equal(typeof context.window.MultiCCAirProvider.render, 'function');
  assert.equal(typeof context.window.MultiCCAirProvider.refresh, 'function');
});

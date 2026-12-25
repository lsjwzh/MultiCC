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

test('Global Smart badge opens an editor backed by /api/run-config/presets without clobbering user presets', () => {
  assert.match(SOURCE, /id = 'air-global-smart-trigger'/);
  assert.match(SOURCE, /id = 'air-global-smart-edit'/);
  assert.match(SOURCE, /dialog\.id = 'air-global-smart-dialog'/);
  for (const pref of ['quality', 'balanced', 'quota_saver']) {
    assert.match(SOURCE, new RegExp(`data-smart-pref="${pref}"`));
  }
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

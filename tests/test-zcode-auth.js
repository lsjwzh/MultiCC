'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { EventEmitter } = require('node:events');
const { execFileSync } = require('node:child_process');
const { mountZcodeAuthRoutes } = require('../src/native/binding').cliAuthRoutes;

const BINDING = require.resolve('../src/native/binding');

function runWithHome(home, source) {
  const stdout = execFileSync(process.execPath, ['-e', source], {
    encoding: 'utf8',
    env: { ...process.env, HOME: home, MULTICC_TEST_BINDING: BINDING },
  });
  return JSON.parse(stdout);
}

test('native auth recognizes custom ZCode provider kinds without assuming Z.ai/BigModel', t => {
  const home = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-zcode-auth-'));
  t.after(() => fs.rmSync(home, { recursive: true, force: true }));
  const dir = path.join(home, '.zcode', 'cli');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(path.join(dir, 'config.json'), JSON.stringify({
    model: 'custom/gpt-test',
    provider: {
      custom: {
        kind: 'openai-compatible',
        options: { baseURL: 'https://chat.example/v1', apiKey: 'secret' },
        models: { 'gpt-test': { id: 'gpt-test' } },
      },
    },
  }));

  const status = runWithHome(home, `
    const auth = require(process.env.MULTICC_TEST_BINDING).zcodeAuth;
    process.stdout.write(JSON.stringify(auth.getZcodeAuthStatus()));
  `);
  assert.deepEqual(status, {
    configured: true,
    provider: 'custom',
    hasKey: true,
    source: 'cli_config',
    kind: 'openai-compatible',
    baseURL: 'https://chat.example/v1',
    model: 'custom/gpt-test',
  });
});

test('turn admission never auto-copies a desktop key into the native CLI config', t => {
  const home = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-zcode-auth-no-sync-'));
  t.after(() => fs.rmSync(home, { recursive: true, force: true }));
  const desktopDir = path.join(home, '.zcode', 'v2');
  fs.mkdirSync(desktopDir, { recursive: true });
  fs.writeFileSync(path.join(desktopDir, 'config.json'), JSON.stringify({
    provider: {
      'builtin:zai': {
        options: { baseURL: 'https://api.z.ai/api/anthropic', apiKey: 'desktop-secret' },
      },
    },
  }));

  const result = runWithHome(home, `
    const fs = require('node:fs');
    const auth = require(process.env.MULTICC_TEST_BINDING).zcodeAuth;
    const native = auth.ensureZcodeAuth({ cli: 'zcode', provider: null });
    const routed = auth.ensureZcodeAuth({ cli: 'zcode', provider: 'multicc-provider' });
    process.stdout.write(JSON.stringify({
      native,
      routed,
      cliConfigCreated: fs.existsSync(auth.CLI_CONFIG_PATH),
    }));
  `);
  assert.equal(result.native.ok, false);
  assert.equal(result.native.code, 'configuration_required');
  assert.deepEqual(result.routed, {
    ok: true,
    provider: 'multicc-provider',
    source: 'multicc_provider',
  });
  assert.equal(result.cliConfigCreated, false);
});

test('native model catalog offers glm-5.3 on both zai and bigmodel without changing the glm-5.2 default', t => {
  const home = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-zcode-auth-models-'));
  t.after(() => fs.rmSync(home, { recursive: true, force: true }));

  const result = runWithHome(home, `
    const assert = require('node:assert/strict');
    const auth = require(process.env.MULTICC_TEST_BINDING).zcodeAuth;
    const expected = ['glm-5.3', 'glm-5.2', 'glm-5-turbo'];
    for (const providerId of ['zai', 'bigmodel']) {
      for (const model of expected) {
        assert.equal(auth.PROVIDER_MODELS[providerId][model].id, model);
      }
    }
    // Writing a key seeds the native config with the full catalog and keeps
    // the provider-prefixed glm-5.2 default (no silent migration to 5.3).
    for (const providerId of ['zai', 'bigmodel']) {
      auth.setZcodeApiKey(providerId, 'test-key');
      const config = auth.readCliConfig();
      assert.equal(config.model, providerId + '/glm-5.2');
      const models = config.provider[providerId].models;
      assert.deepEqual(Object.keys(models), expected);
      assert.equal(models['glm-5.3'].id, 'glm-5.3');
    }
    process.stdout.write(JSON.stringify({ ok: true }));
  `);
  assert.equal(result.ok, true);
});

function routeHarness(zcodeAuth) {
  const handlers = new Map();
  const app = {};
  for (const method of ['get', 'post', 'put']) {
    app[method] = (route, handler) => handlers.set(`${method.toUpperCase()} ${route}`, handler);
  }
  mountZcodeAuthRoutes(app, { zcodeAuth });
  return {
    invoke(method, route, body = {}) {
      return new Promise((resolve, reject) => {
        const handler = handlers.get(`${method} ${route}`);
        const res = {
          statusCode: 200,
          status(code) { this.statusCode = code; return this; },
          json(payload) { resolve({ status: this.statusCode, body: payload }); },
        };
        try {
          const pending = handler({ body }, res);
          if (pending && typeof pending.catch === 'function') pending.catch(reject);
        } catch (error) {
          reject(error);
        }
      });
    },
  };
}

test('auth HTTP DTOs exclude credential material, paths, URLs, and raw login errors', async () => {
  const child = new EventEmitter();
  child.kill = () => {};
  const secret = 'secret-auth-value';
  const localPath = '/Users/private/.zcode/cli/config.json';
  const h = routeHarness({
    getZcodeAuthStatus: () => ({
      configured: true,
      provider: 'custom',
      hasKey: true,
      source: 'cli_config',
      kind: 'openai-compatible',
      model: 'custom/model',
      baseURL: `https://user:${secret}@example.test/v1?token=${secret}`,
      cliConfigPath: localPath,
    }),
    detectDesktopApiKeys: () => ({
      zai: { apiKey: secret, baseURL: `https://example.test/?key=${secret}` },
    }),
    isZcodeLoginAvailable: () => true,
    spawnZcodeLogin: () => {
      queueMicrotask(() => child.emit('error', new Error(`${localPath}?token=${secret}`)));
      return child;
    },
    ensureZcodeAuth: () => ({
      ok: false,
      code: 'configuration_required',
      message: `${localPath}?token=${secret}`,
    }),
  });

  const status = await h.invoke('GET', '/api/zcode/auth');
  assert.deepEqual(status.body, {
    configured: true,
    provider: 'custom',
    hasKey: true,
    source: 'cli_config',
    kind: 'openai-compatible',
    model: 'custom/model',
    loginAvailable: true,
    desktopProviders: [{ id: 'zai', hasKey: true }],
  });
  const check = await h.invoke('GET', '/api/zcode/auth/check');
  assert.equal(JSON.stringify(check).includes(secret), false);
  assert.equal(JSON.stringify(check).includes(localPath), false);

  const login = await h.invoke('POST', '/api/zcode/auth/login');
  assert.deepEqual(login, {
    status: 500,
    body: {
      ok: false,
      code: 'spawn_error',
      message: '无法启动 ZCode 官方登录流程。',
    },
  });
});

test('engine 0.16.9 personal provider_config.json satisfies the native gate and receives manual keys', t => {
  const home = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-zcode-auth-v2-'));
  t.after(() => fs.rmSync(home, { recursive: true, force: true }));
  const v2 = path.join(home, '.zcode', 'v2');
  fs.mkdirSync(v2, { recursive: true });
  const other = { providerId: 'mine', enabled: false, config: { group: 'standard-personal', access: { type: 'api-key', apiKey: 'x' } } };
  fs.writeFileSync(path.join(v2, 'provider_config.json'), JSON.stringify({
    schemaVersion: 1,
    config: {
      providerConfigRules: { providerRules: [other, {
        providerId: 'bigmodel-api', templateId: 'bigmodel-api',
        config: { group: 'standard-personal', access: { type: 'api-key', apiKey: 'desktop-key' } },
      }] },
      modelConfigRules: { providerModelRules: [], manualProviderModelRules: [] },
    },
  }));

  const status = runWithHome(home, `
    const auth = require(process.env.MULTICC_TEST_BINDING).zcodeAuth;
    process.stdout.write(JSON.stringify(auth.getZcodeAuthStatus()));
  `);
  assert.equal(status.configured, true);
  assert.equal(status.provider, 'bigmodel-api', 'disabled rules are skipped');
  assert.equal(status.source, 'provider_config');

  runWithHome(home, `
    const auth = require(process.env.MULTICC_TEST_BINDING).zcodeAuth;
    process.stdout.write(JSON.stringify(auth.setZcodeApiKey('zai', 'new-key')));
  `);
  const written = JSON.parse(fs.readFileSync(path.join(v2, 'provider_config.json'), 'utf8'));
  const rules = written.config.providerConfigRules.providerRules;
  assert.deepEqual(rules[0], {
    providerId: 'zai-api', templateId: 'zai-api',
    config: { group: 'standard-personal', access: { type: 'api-key', apiKey: 'new-key' } },
  });
  assert.deepEqual(rules.slice(1).map(rule => rule.providerId), ['mine', 'bigmodel-api'], 'other rules preserved');
  assert.deepEqual(written.config.modelConfigRules, { providerModelRules: [], manualProviderModelRules: [] });

  runWithHome(home, `
    const auth = require(process.env.MULTICC_TEST_BINDING).zcodeAuth;
    process.stdout.write(JSON.stringify(auth.setZcodeApiKey('bigmodel', 'relay-key', { baseURL: 'https://relay.example/api/anthropic' })));
  `);
  const relayed = JSON.parse(fs.readFileSync(path.join(v2, 'provider_config.json'), 'utf8')).config.providerConfigRules.providerRules;
  assert.deepEqual(relayed[0], {
    providerId: 'bigmodel-api', templateId: 'bigmodel-api',
    config: {
      group: 'standard-personal',
      access: { type: 'api-key', apiKey: 'relay-key' },
      api: { type: 'anthropic-messages', baseUrl: 'https://relay.example/api/anthropic' },
    },
  }, 'custom baseURL is carried into the template rule');
  assert.deepEqual(relayed.slice(1).map(rule => rule.providerId), ['zai-api', 'mine']);
});

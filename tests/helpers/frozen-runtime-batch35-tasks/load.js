'use strict';
// The ten baseline sources remain byte-for-byte frozen. This independent loader
// routes their mutual imports to the baseline, without registering old paths in
// require.cache or substituting candidate orchestration/query implementations.
const fs = require('node:fs');
const path = require('node:path');
const crypto = require('node:crypto');
const Module = require('node:module');
const manifest = require('./manifest.json');
const root = path.resolve(__dirname, '../../..');
const targets = new Map(manifest.files.map(row => [row.path, row]));
// Older oracle bytes also stay frozen; only their dependency resolution changes.
// Cross-batch dependencies can be supplied through the absolute-source-keyed
// overrides map (for example src/routes/task-goal.js after the chat batch).
const compatibility = new Map([["tests/helpers/legacy-session-admin-runtime.js", { sha256: "3843e4e731eaa9c181d63ef0b0ae410557d74e096305bb5e42e856b96a98572a" }]]);
compatibility.set('tests/helpers/legacy-task-shell-routes.js', { sha256: '1663faa52c2c56ac89664ab44ee7a6a94a390966da34537a85b4b91768e48e59' });
function createLoader(overrides = {}) {
  const cache = new Map();
  function load(source) {
    const entry = targets.get(source) || compatibility.get(source);
    if (!entry) throw new Error(`unknown frozen source: ${source}`);
    if (cache.has(source)) return cache.get(source).exports;
    const bytes = fs.readFileSync(path.join(targets.has(source) ? __dirname : root, source));
    if (crypto.createHash('sha256').update(bytes).digest('hex') !== entry.sha256) {
      throw new Error(`frozen source changed: ${source}`);
    }
    const original = path.join(root, source), fallback = Module.createRequire(original);
    const instance = new Module(original, module);
    instance.filename = original;
    instance.paths = Module._nodeModulePaths(path.dirname(original));
    cache.set(source, instance);
    instance.require = request => {
      if (request.startsWith('.')) {
        const target = path.relative(root, path.resolve(path.dirname(original), request.replace(/\.js$/, '') + '.js'));
        if (targets.has(target)) return load(target);
        if (Object.hasOwn(overrides, target)) return overrides[target];
      }
      return fallback(request);
    };
    try { instance._compile(bytes.toString('utf8'), original); }
    catch (error) { cache.delete(source); throw error; }
    return instance.exports;
  }
  return load;
}
module.exports = { createLoader, load: createLoader() };

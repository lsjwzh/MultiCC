'use strict';
// The oracle files are byte-for-byte snapshots. Resolve dependencies here,
// without editing them or teaching production code about retired modules.
const fs = require('node:fs');
const path = require('node:path');
const Module = require('node:module');
const root = path.resolve(__dirname, '../..');
const frozen = path.join(__dirname, 'frozen-batch35-quota');
const manifest = require('./frozen-batch35-quota/manifest.json');
const byPath = new Map(manifest.targets.map(t => [path.join(root, t.path), t]));
function createFrozenQuotaLoader({ binding = require('../../src/native/binding'), overrides = {} } = {}) {
  const cache = new Map();
  function load(file) {
    if (cache.has(file)) return cache.get(file).exports;
    const entry = byPath.get(file);
    const source = entry ? path.join(frozen, entry.path) : file;
    const mod = new Module(file, module);
    mod.filename = file;
    mod.paths = Module._nodeModulePaths(path.dirname(file));
    cache.set(file, mod);
    const original = Module.createRequire(file);
    mod.require = request => {
      if (Object.hasOwn(overrides, request)) return overrides[request];
      const local = request.startsWith('.') || path.isAbsolute(request);
      let resolved = local ? path.resolve(path.dirname(file), request) : request;
      if (local && !path.extname(resolved)) resolved += '.js';
      if (resolved === path.join(root, 'src/native/binding.js')) return binding;
      if (Object.hasOwn(overrides, resolved)) return overrides[resolved];
      if (byPath.has(resolved)) return load(resolved);
      return original(request);
    };
    mod._compile(fs.readFileSync(source, 'utf8'), file);
    return mod.exports;
  }
  return {
    get(key) { const entry = manifest.targets.find(t => t.key === key); if (!entry) throw new Error('unknown frozen quota module: ' + key); return load(path.join(root, entry.path)); },
    loadFile(file) { return load(path.resolve(root, file)); },
  };
}
module.exports = { createFrozenQuotaLoader, manifest };

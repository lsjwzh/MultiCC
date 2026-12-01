'use strict';
// Preserve the exact baseline bytes and resolve their old CommonJS dependencies.
// Only the ten migrated modules are intercepted; already-native kernels retain
// their original binding. The new router and CLI implementations are never used as the oracle.
const fs = require('node:fs');
const path = require('node:path');
const Module = require('node:module');
const manifest = require('./manifest.json');
const root = path.resolve(__dirname, '../../..');
const cache = new Map();
function load(name) {
  const source = Object.keys(manifest.apis).find(key => manifest.apis[key] === name) || name;
  if (!Object.hasOwn(manifest.sources, source)) throw new Error(`unknown frozen source: ${source}`);
  if (cache.has(source)) return cache.get(source).exports;
  const original = path.join(root, source), fallback = Module.createRequire(original);
  const instance = new Module(original, module);
  instance.filename = original;
  instance.paths = Module._nodeModulePaths(path.dirname(original));
  cache.set(source, instance);
  instance.require = request => {
    if (request.startsWith('.')) {
      const stem = path.resolve(path.dirname(original), request.replace(/\.js$/, ''));
      for (const candidate of [stem + '.js', path.join(stem, 'index.js')]) {
        const target = path.relative(root, candidate);
        if (Object.hasOwn(manifest.sources, target)) return load(target);
        if (target === 'src/sqlite/driver.js') return require('../frozen-batch33/sqlite-driver');
        if (target === 'src/routes/cli-switch-host.js') return require('../frozen-batch35-platform/load').loadFile(require.resolve('../frozen-batch34/cli-switch-host'));
        if (target === 'src/cli/tools-host.js') return require('../frozen-batch35-platform/load').loadFile(require.resolve('../frozen-batch34/tools-host'));
      }
    }
    return fallback(request);
  };
  try { instance._compile(fs.readFileSync(path.join(__dirname, source), 'utf8'), original); }
  catch (error) { cache.delete(source); throw error; }
  return instance.exports;
}
module.exports = { load };

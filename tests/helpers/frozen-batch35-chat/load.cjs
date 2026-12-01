'use strict';
// Test-only oracle: original bytes, independent module cache, production-relative ports.
const fs = require('node:fs');
const path = require('node:path');
const Module = require('node:module');
const root = path.resolve(__dirname, '../../..');
const targets = new Set(require('./manifest.json').targets.map(t => path.join(root, t.path)));
module.exports = function createOracle() {
  const cache = new Map();
  function load(relative) {
    const original = path.resolve(root, relative);
    if (cache.has(original)) return cache.get(original).exports;
    const module = new Module(original);
    module.filename = original;
    module.paths = Module._nodeModulePaths(path.dirname(original));
    const resolve = Module.createRequire(original);
    module.require = request => {
      const candidate = request.startsWith('.') ? path.resolve(path.dirname(original), request) : '';
      const selected = targets.has(candidate) ? candidate : targets.has(candidate + '.js') ? candidate + '.js' : null;
      if (selected) return load(path.relative(root, selected));
      const helper = candidate.startsWith(path.join(root, 'tests/helpers/'))
        ? resolve.resolve(request) : null;
      return helper ? load(path.relative(root, helper)) : resolve(request);
    };
    cache.set(original, module);
    try {
      const filename = targets.has(original) ? path.join(__dirname, path.relative(root, original)) : original;
      if (path.extname(filename) === '.json') {
        module.exports = JSON.parse(fs.readFileSync(filename, 'utf8').replace(/^\uFEFF/, ''));
      } else if (path.extname(filename) === '.node') {
        module.exports = resolve(filename);
      } else {
        module._compile(fs.readFileSync(filename, 'utf8'), original);
      }
      module.loaded = true;
    } catch (error) {
      cache.delete(original);
      throw error;
    }
    return module.exports;
  }
  return load;
};

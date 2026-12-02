'use strict';
// Compile unchanged oracle bytes; redirect only retired local dependencies.
const fs = require('node:fs');
const path = require('node:path');
const Module = require('node:module');
const root = path.resolve(__dirname, '../../..');
const originals = [
  'src/cli/cli-upstream-version.js', 'src/doctor/environment.js', 'src/routes/share.js',
  'src/routes/session-git-host.js', 'src/network/egress-fetch.js', 'src/codex-auth/official-oauth.js',
  'src/server-restart.js', 'src/update-runner.js', 'src/windows-standalone-update.js', 'src/pricing/price-table.js',
];
function createLoader(overrides = {}) {
  const cache = new Map();
  function compile(sourcePath, filename) {
    if (cache.has(filename)) return cache.get(filename).exports;
    const req = Module.createRequire(filename);
    const mod = new Module(filename, module);
    mod.filename = filename;
    mod.paths = Module._nodeModulePaths(path.dirname(filename));
    mod.require = spec => {
      if (Object.hasOwn(overrides, spec)) return overrides[spec];
      if (spec.startsWith('.') || path.isAbsolute(spec)) {
        const absolute = path.resolve(path.dirname(filename), spec);
        const relative = path.relative(root, absolute).replace(/\.js$/, '') + '.js';
        if (originals.includes(relative)) return load(relative);
        const resolved = req.resolve(spec);
        if (resolved.startsWith(path.join(root, 'tests/helpers') + path.sep) && /\.(?:js|cjs)$/.test(resolved)) {
          return compile(resolved, resolved);
        }
      }
      return req(spec);
    };
    cache.set(filename, mod);
    try { mod._compile(fs.readFileSync(sourcePath, 'utf8'), filename); }
    catch (error) { cache.delete(filename); throw error; }
    return mod.exports;
  }
  function load(relative) {
    if (!originals.includes(relative)) throw new Error('unknown frozen module: ' + relative);
    return compile(path.join(__dirname, path.basename(relative)), path.join(root, relative));
  }
  function loadFile(filename) {
    filename = path.resolve(filename);
    return compile(filename, filename);
  }
  return { load, loadFile };
}
module.exports = { ...createLoader(), createLoader };

'use strict';

const assert = require('node:assert/strict');
const { createHash } = require('node:crypto');
const fs = require('node:fs');
const Module = require('node:module');
const path = require('node:path');

const root = path.resolve(__dirname, '../..');
const baseline = {
  state: ['frozen-cli-switch-state.cjs', 'd30c77e4061d5b48908b1cc6a43278920ebf6fa2'],
  context: ['frozen-file-batch8/context-snapshot.js', '9a9eef50ab0541b14405f4326d461e6fde689dd9'],
  switchRoutes: ['legacy-cli-switch-routes.js', '1ec933a7b62ffe4e63af9e5acc99ff6fb5c32aaf'],
  eventRoutes: ['legacy-event-routes.js', '9bd2c2ada78d967b232237f0c2c691addc8e8e07'],
};
const loaded = new Map();

function load(name, stateOverride) {
  if (!stateOverride && loaded.has(name)) return loaded.get(name);
  const [file, blob] = baseline[name];
  const saved = path.join(__dirname, file);
  const bytes = fs.readFileSync(saved);
  assert.equal(createHash('sha1').update('blob ' + bytes.length + '\0').update(bytes).digest('hex'), blob);
  const filename = name === 'state' ? path.join(root, 'src/cli-switch.js') : saved;
  const fallback = Module.createRequire(filename);
  const instance = new Module(filename, module);
  instance.filename = filename;
  instance.paths = Module._nodeModulePaths(path.dirname(filename));
  // The historical state bridge calls the existing native kernels through its
  // original relative binding. Route and context oracles retain their own source.
  instance.require = id => {
    if (id.endsWith('/src/cli-switch')) return stateOverride || load('state');
    if (id.startsWith('.') && path.resolve(path.dirname(filename), id.replace(/\.js$/, '') + '.js') === path.join(__dirname, 'frozen-batch34/tools-host.js')) {
      return require('./frozen-batch35-platform/load').loadFile(fallback.resolve(id));
    }
    return fallback(id);
  };
  instance._compile(bytes.toString('utf8'), filename);
  if (!stateOverride) loaded.set(name, instance.exports);
  return instance.exports;
}

module.exports = { load };

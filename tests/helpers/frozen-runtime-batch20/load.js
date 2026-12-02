'use strict';
// Preserve the exact baseline bytes and resolve their old CommonJS dependencies.
// Only the ten migrated modules are intercepted; already-native kernels retain
// their original binding. Candidate eventPushPorts APIs are never the oracle.
const fs = require('node:fs');
const path = require('node:path');
const Module = require('node:module');
const manifest = require('./manifest.json');
const root = path.resolve(__dirname, '../../..');
const cache = new Map();
// Batch 20 sources read `createFcmTransport` from the top level of the live
// binding; the platform-ports bundle now exposes it under `fcmTransport`.
// Keep the frozen bytes intact and resolve that one name from the bundle.
let bindingView = null;
function binding(fallback) {
  if (!bindingView) {
    const live = fallback('../native/binding');
    bindingView = new Proxy(live, { get(target, key) {
      if (key === 'createFcmTransport' && !(key in target)) return target.fcmTransport.createFcmTransport;
      return target[key];
    } });
  }
  return bindingView;
}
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
      const target = path.relative(root, path.resolve(path.dirname(original), request.replace(/\.js$/, '') + '.js'));
      if (Object.hasOwn(manifest.sources, target)) return load(target);
    }
    if (request === '../native/binding') return binding(fallback);
    return fallback(request);
  };
  try { instance._compile(fs.readFileSync(path.join(__dirname, source), 'utf8'), original); }
  catch (error) { cache.delete(source); throw error; }
  return instance.exports;
}
module.exports = { load };

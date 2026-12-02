'use strict';
// Compile unchanged baseline bytes with an explicit dependency boundary. The
// oracle never imports production binding, the addon or a replacement port.
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const crypto = require('node:crypto');
const manifest = require('./manifest.json');
const root = path.resolve(__dirname, '../../..');
const moduleDir = path.join(root, 'src/native');
function fixture(overrides = {}) {
  const cache = new Map(), dependencies = overrides.dependencies || {};
  const binding = overrides.binding || {};
  const native = new Proxy(overrides.native || {}, { get(target, key) {
    if (key in target) return target[key];
    if (typeof key === 'string' && /Api$/.test(key)) return (...args) => args.length === 1 ? args[0] : args;
    return undefined;
  } });
  const hostProcess = overrides.process || process;
  function lookup(name) {
    if (Object.hasOwn(dependencies, name)) return dependencies[name];
    if (name === '../native/binding') return binding;
    if (name === './cpr-stream-ports') return load('cpr-stream-ports.js');
    if (name.startsWith('node:')) return require(name);
    throw new Error('Frozen B36 dependency not allowed: ' + name);
  }
  lookup.resolve = name => {
    if (Object.hasOwn(overrides.resolutions || {}, name)) return overrides.resolutions[name];
    if (name === './detached-client-entry') return path.join(moduleDir, 'detached-client-entry.js');
    throw new Error('Frozen B36 resolution not allowed: ' + name);
  };
  function load(name) {
    if (cache.has(name)) return cache.get(name).exports;
    const entry = manifest.files.find(item => item.file === name);
    if (!entry) throw new Error('Unknown baseline: ' + name);
    const bytes = fs.readFileSync(path.join(__dirname, name));
    if (crypto.createHash('sha256').update(bytes).digest('hex') !== entry.sha256) throw new Error('Changed baseline: ' + name);
    const module = { exports: {} }; cache.set(name, module);
    const execute = vm.compileFunction(bytes.toString('utf8'), ['exports', 'require', 'module', '__filename', '__dirname', 'process'], { filename: path.join(root, entry.source) });
    execute(module.exports, lookup, module, path.join(root, entry.source), moduleDir, hostProcess);
    return module.exports;
  }
  function oracle(key) {
    const registered = new Map(); const expose = (key, factory) => registered.set(key, factory);
    binding.getNative = () => native;
    if (key === 'apkDistribution') return load('apk-https.js');
    if (key === 'cdpdPorts') return load('cdpd-ports.js')();
    if (key === 'opsProcess') return load('ops-process-ports.js');
    if (key === 'doctorPost') return load('doctor-http-ports.js');
    if (key === 'sessionHibernation') return load('hibernation-host.js')(native);
    if (key === 'routerToolRuntime') return load('router-runtime-ports.js')(native, binding.secretAudit);
    if (key === 'secretTools') return load('router-io.js').secretTools(native, binding.secretAudit);
    if (key === 'routerToolHost') return load('router-io.js').routerToolHost(native, binding);
    if (key === 'cprStreamPorts') return load('cpr-stream-ports.js');
    const voice = load('voice-ports.js');
    voice.installVoiceServicePorts(binding, expose, () => native); voice.installVoicePorts(binding, expose, () => native);
    if (!registered.has(key)) load('provider-cli-ports.js').installProviderCliPorts(binding, expose);
    if (!registered.has(key)) throw new Error('Unknown baseline facade: ' + key);
    return registered.get(key)();
  }
  function current(key) {
    if (!overrides.addon) throw new Error('Explicit current addon required');
    return overrides.addon.runtimeBridgePortsApi({ native, binding, process: hostProcess, require: lookup, resolve: lookup.resolve, moduleDir }).make(key);
  }
  return { oracle, current, native, binding, load, lookup };
}
module.exports = { fixture, manifest, root };

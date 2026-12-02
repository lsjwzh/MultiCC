'use strict';

// Node owns execFile callback/Buffer/web-stream and process handles for injected
// SDK compatibility. Rust owns installation policy, retries, locking and commit.
// Remove these ports when native IO supports the same injected transport and
// process contracts; no production dependency on the frozen installer exists.
const path = require('node:path');
function commandPromise(command, args, options = {}) {
  return new Promise((resolve, reject) => {
    require('node:child_process').execFile(command, args, {
      timeout: options.timeout || 300000,
      maxBuffer: options.maxBuffer || 4 * 1024 * 1024,
      ...options,
    }, (error, stdout, stderr) => {
      if (error) {
        error.stdout = stdout;
        error.stderr = stderr;
        reject(error);
      } else resolve({ stdout: stdout || '', stderr: stderr || '' });
    });
  });
}
function installVoicePorts(binding, exposeHostApi, getNative) {
  // Node HTTP/Buffer preserve Express streams, socket identity and backpressure.
  // Remove these ports when native transports provide the same host contracts.
  exposeHostApi('voiceGatewayProxy', () => getNative().voiceProxyHostApi({
    addon: getNative(), http: require('node:http'), Buffer,
  }));
  // Keep injected ChildProcess/EventEmitter, sockets, proxy fetch and path
  // semantics in Node. Rust owns every supervisor decision and continuation.
  // Remove these primitive ports once native transports support those contracts.
  exposeHostApi('qwenAudioSupervisor', () => getNative().qwenAudioSupervisorApi({
    crypto: require('node:crypto'), net: require('node:net'), path, process,
    spawn: require('node:child_process').spawn,
    outboundFetch: binding.outbound.outboundFetch,
    getChildProxyEnv: binding.outbound.getChildProxyEnv,
    domain: binding.voiceGatewayDomain,
    ensurePrivateDir: binding.runtimeSecurity.ensurePrivateDir,
    frontendPromptDir: path.join(__dirname, '../voice/frontend-prompt'),
  }));
  exposeHostApi('qwenAudioInstaller', () => getNative().qwenAudioInstallerApi({
    fs: require('node:fs'), path, process,
    commandPromise, archiveDigest: getNative().qwenAudioArchiveDigest,
    outboundFetch: binding.outbound.outboundFetch,
    getChildProxyEnv: binding.outbound.getChildProxyEnv,
    ensurePrivateDir: binding.runtimeSecurity.ensurePrivateDir,
    atomicWriteJson: binding.runtimeSecurity.atomicWriteJson,
  }));
  // Express, sherpa and web API objects remain host ports; Rust owns STT policy.
  // Remove these ports once equivalent native upload/SDK contracts are available.
  exposeHostApi('voiceRoutes', () => getNative().voiceRoutesApi({
    addon: getNative(),
    mountVoiceHostRoute: binding.voiceSettingsHost.mountVoiceHostRoute,
  }));
  exposeHostApi('voiceHost', () => getNative().voiceHostApi({
    get voice() { return binding.voiceConfig; },
    get asrLocal() { return binding.asrLocal; },
    get runtimeEnv() { return process.env; },
    acpAgentPath: path.join(__dirname, '../voice/multicc-acp-agent.mjs'),
    mountVoiceRoutes: binding.voiceRoutes.mountVoiceRoutes,
    installer: binding.qwenAudioInstaller.createQwenAudioInstaller,
    supervisor: binding.qwenAudioSupervisor.createQwenAudioSupervisor,
    asrInstaller: binding.asrModelInstaller.createAsrModelInstaller,
    gateway: binding.voiceGatewayHost.createVoiceGatewayHost,
    registry: binding.voiceLaunchRegistry.createVoiceLaunchRegistry,
    resolveCommander: binding.taskBoardCore.resolveDirectoryCommander,
    router: binding.voiceRouter.createVoiceRouterProvisioner,
    runtime: binding.voiceRuntimeHost.createVoiceRuntimeHost,
    webProxy: binding.voiceGatewayProxy.createVoiceGatewayWebProxy,
    wireUpgrade: binding.voiceGatewayProxy.wireUpgrade,
    globalId: binding.voiceGatewayDomain.GLOBAL_VOICE_GATEWAY_ID,
    legacyProjection: binding.voiceGatewayDomain.legacyGatewayProjection,
  }));
}
// Registration remains at the original loader location; getters remain lazy.
function installVoiceServicePorts(binding, exposeHostApi, getNative) {
  exposeHostApi('voiceCorrector', () => {
    const native = getNative();
    return native.voiceCorrectorApi({
      windows: native.HotwordWindows, loadPinyin: () => require('pinyin-pro').pinyin,
    });
  });
  exposeHostApi('voiceMiner', () => {
    const native = getNative();
    return native.voiceMinerApi({ corrector: binding.voiceCorrector, list: native.voiceHotwordList });
  });
  exposeHostApi('voiceLearner', () => {
    const native = getNative();
    return native.voiceLearnerApi({
      miner: binding.voiceMiner, scan: native.voiceWordsScan, fs: require('node:fs'),
      atomicWriteJson: binding.runtimeSecurity.atomicWriteJson, basename: require('node:path').basename,
    });
  });
  // Voice policy/state/protocols live in Rust. These ports only carry Node IO
  // and sherpa's optional native SDK; they never load a retired implementation.
  exposeHostApi('asrLocal', () => getNative().asrLocalApi({
    env: process.env, fs: require('node:fs'), path: require('node:path'),
    homedir: () => require('node:os').homedir(), spawn: require('node:child_process').spawn,
    loadSherpa: () => require('sherpa-onnx-node'),
    correctWithHotwords: binding.voiceCorrector.correctWithHotwords,
    voiceConfig: () => binding.voiceConfig,
  }));
  exposeHostApi('voiceAsr', () => getNative().voiceAsrApi({
    env: process.env, WebSocket: require('ws'),
    outboundAgent: binding.outbound.outboundAgent, asrLocal: binding.asrLocal,
  }));
  exposeHostApi('ttsService', () => getNative().ttsServiceApi({
    env: process.env, WebSocket: require('ws'), https: require('node:https'),
    spawn: require('node:child_process').spawn,
    outboundAgent: binding.outbound.outboundAgent,
    getChildProxyEnv: binding.outbound.getChildProxyEnv, policy: binding.outbound.policy,
  }));
  exposeHostApi('voiceConfig', () => getNative().voiceConfigApi({
    env: process.env, fs: require('node:fs'), atomicWriteJson: binding.runtimeSecurity.atomicWriteJson,
    paths: binding.appPaths.createPaths({ dataDir: process.env.MULTICC_DATA_DIR }),
    learner: binding.voiceLearner, corrector: binding.voiceCorrector,
  }));

  exposeHostApi('voiceLaunchRegistry', () => getNative().voiceLaunchRegistryApi({
    isVoiceRouterRecord: binding.voiceRouter.isVoiceRouterRecord,
  }));
  exposeHostApi('voiceGatewayDomain', () => getNative().voiceGatewayDomainApi({
    resolveDirectoryCommander: binding.taskBoardCore.resolveDirectoryCommander,
  }));
  exposeHostApi('voiceGatewayHost', () => getNative().voiceGatewayHostApi({
    domain: binding.voiceGatewayDomain,
    isLocalRequest: binding.requestLocality.isLocalRequest,
    acpAgentPath: path.join(__dirname, '..', 'voice', 'multicc-acp-agent.mjs'),
  }));
  exposeHostApi('voiceRuntimeHost', () => getNative().voiceRuntimeHostApi({
    isLocalRequest: binding.requestLocality.isLocalRequest,
  }));
  exposeHostApi('asrModelInstaller', () => {
    const { Transform, Readable } = require('node:stream');
    const { pipeline } = require('node:stream/promises');
    return getNative().asrModelInstallerApi({
      async writeBody(body, part, append, onChunk, controller, idleTimeout) {
        const guard = setTimeout(() => controller.abort(), idleTimeout);
        guard.unref?.();
        try {
          const source = Readable.fromWeb(body);
          const counter = new Transform({
            transform(chunk, _encoding, next) {
              try { onChunk(chunk.length); guard.refresh(); }
              catch (err) { next(err); return; }
              next(null, chunk);
            },
          });
          const output = require('node:fs').createWriteStream(part, { flags: append ? 'a' : 'w' });
          await pipeline(source, counter, output, { signal: controller.signal });
        } finally { clearTimeout(guard); }
      },
    });
  });
  exposeHostApi('voiceSettingsHost', () => getNative().voiceSettingsHostApi({
    isLocalRequest: binding.requestLocality.isLocalRequest,
  }));
  exposeHostApi('voiceRouter', () => getNative().voiceRouterApi(getNative(),
    ({ records, mutate, runtimeRoot, cli, now } = {}) => ({ records, mutate, runtimeRoot, cli, now }),
    (records, mutate, root, cli, now = () => new Date().toISOString()) => {
    const cwd = path.join(String(root || process.cwd()), 'voice-router');
    return { mutate, cwd, cli, now: () => now(), lookup: id => records.get(id),
      draftGet: (draft, id) => draft.get(id), draftSet: (draft, id, record) => draft.set(id, record),
      mkdir: () => require('node:fs').mkdirSync(cwd, { recursive: true }) };
  }));

}
module.exports = { installVoicePorts, installVoiceServicePorts };

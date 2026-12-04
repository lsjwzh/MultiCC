'use strict';

// Shared by the standalone archive and Electron extraResources. Only native
// executables and their data enter the packaged backend tree.
const fs = require('node:fs');
const path = require('node:path');
const { spawnSync } = require('node:child_process');
const { targetFor, verify } = require('./build-rust-kernels');
const { sourcePaths } = require('./rust-source-cache');
const { stagePluginBinaries } = require('./stage-plugin-binaries');

const COMPANIONS = ['multicc-gateway', 'multicc-writer', 'restart-supervisor', 'multicc-cdpd', 'multicc-remote'];
const FRONTEND_PLUGIN_FILES = ['plugin.json', 'ui', 'public', 'bin'];
const NODE_NAME = /^(node(?:\.exe|js)?|npm(?:\.cmd)?|npx(?:\.cmd)?|node_modules|corepack|package-lock\.json|npm-shrinkwrap\.json|node\.dll|libnode\.(?:so(?:\..*)?|dylib))$/i;
const SCRIPT = /\.(?:js|mjs|cjs|ts|cts|mts|jsx|tsx)$/i;

function executableName(name, platform) {
  return platform === 'win32' ? `${name}.exe` : name;
}

function nativeResources({ repoRoot, resourcesDir, platform, arch, logger = console }) {
  targetFor(platform, arch);
  const target = `${platform}-${arch}`;
  const local = path.join(repoRoot, 'native/prebuilt');
  const cached = sourcePaths(repoRoot).prebuiltDir;
  const prebuilt = path.join(process.env.MULTICC_RUST_PREBUILT_DIR
    || (fs.existsSync(path.join(cached, target, executableName('multicc-standalone', platform))) ? cached : local), target);
  const out = path.join(resourcesDir, 'app-server');
  const binaries = path.join(out, 'native/prebuilt', `${platform}-${arch}`);
  fs.rmSync(resourcesDir, { recursive: true, force: true });
  fs.mkdirSync(binaries, { recursive: true });
  const copyBinary = (name, directory) => {
    const file = executableName(name, platform);
    const source = path.join(prebuilt, file);
    if (!fs.existsSync(source)) throw new Error(`missing target executable ${source}`);
    verify(source, platform, arch);
    const dest = path.join(directory, file);
    fs.copyFileSync(source, dest);
    if (platform !== 'win32') fs.chmodSync(dest, 0o755);
  };
  for (const name of COMPANIONS) copyBinary(name, binaries);
  if (platform === 'win32') copyBinary('multicc-desktop-agent', binaries);
  // Bundled skill CLIs (e.g. skills/multicc-artifact/scripts/artifact) locate the
  // companion gateway relatively at app-server/bin/multicc-gateway.
  const appBin = path.join(out, 'bin');
  fs.mkdirSync(appBin, { recursive: true });
  copyBinary('multicc-gateway', appBin);
  copyBinary('multicc-standalone', resourcesDir);

  fs.cpSync(path.join(repoRoot, 'public'), path.join(out, 'public'), {
    recursive: true,
    filter: file => !/^multicc\.apk(?:\..*)?$/.test(path.basename(file)),
  });
  const plugins = path.join(repoRoot, 'plugins');
  const tracked = spawnSync('git', ['ls-files', '-z', '--', 'plugins'], { cwd: repoRoot, encoding: 'utf8' });
  const pluginIds = tracked.status === 0
    ? new Set(tracked.stdout.split('\0').map(file => file.split('/')[1]).filter(Boolean))
    : null; // Docker uses a source archive with neither git metadata nor local plugins.
  for (const entry of fs.readdirSync(plugins, { withFileTypes: true })) {
    const source = path.join(plugins, entry.name);
    if (!entry.isDirectory() || (pluginIds && !pluginIds.has(entry.name))
      || !fs.existsSync(path.join(source, 'plugin.json'))) continue;
    const target = path.join(out, 'plugins', entry.name);
    fs.mkdirSync(target, { recursive: true });
    for (const name of FRONTEND_PLUGIN_FILES) {
      if (!fs.existsSync(path.join(source, name))) continue;
      const asset = path.join(source, name);
      fs.cpSync(asset, path.join(target, name), {
        recursive: true,
        filter: file => name !== 'bin' || file === asset
          || path.relative(asset, file).split(path.sep)[0] === `${platform}-${arch}`,
      });
    }
  }
  stagePluginBinaries({ repoRoot, out, npmEnv: { npm_config_arch: arch, npm_config_platform: platform }, logger });
  for (const rel of [
    'install-git.sh', 'scripts/install-terminal-deps.sh', 'scripts/setup-local-asr.sh',
    'scripts/install-agent.sh', 'scripts/install-powerd.sh', 'scripts/multicc-powerd.sh',
    'scripts/macos-agent', 'scripts/linux-agent', 'scripts/windows-agent',
  ]) {
    const source = path.join(repoRoot, rel);
    if (!fs.existsSync(source)) continue;
    fs.mkdirSync(path.dirname(path.join(out, rel)), { recursive: true });
    fs.cpSync(source, path.join(out, rel), { recursive: true,
      filter: file => !SCRIPT.test(file) && !/^(?:target|build|node_modules)$/.test(path.basename(file)),
    });
  }
  const skills = path.join(repoRoot, 'skills');
  for (const entry of fs.readdirSync(skills, { withFileTypes: true })) {
    if (!entry.isDirectory() || entry.name === 'multicc-browser') continue;
    fs.cpSync(path.join(skills, entry.name), path.join(out, 'skills', entry.name), { recursive: true });
  }
  // multicc-browser currently contains a separate JavaScript browser daemon.
  // Its existing user installation is left in place during a package upgrade.
  fs.copyFileSync(path.join(repoRoot, 'src/windows-standalone-update.ps1'),
    path.join(out, 'scripts/windows-standalone-update.ps1'));
  const version = JSON.parse(fs.readFileSync(path.join(repoRoot, 'package.json'), 'utf8')).version;
  fs.writeFileSync(path.join(out, 'multicc-release.json'), JSON.stringify({ version }) + '\n');
  return { out, version, rootVersion: version, versionMatch: true, install: false };
}

function auditNativeResources(resourcesDir) {
  function walk(dir, browser = false) {
    for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
      const file = path.join(dir, entry.name);
      const relative = path.relative(resourcesDir, file).split(path.sep).join('/');
      const allowed = browser || relative === 'app-server/public'
        || /^app-server\/plugins\/[^/]+\/(?:ui|public)$/.test(relative);
      if (NODE_NAME.test(entry.name) || /\.node$/i.test(entry.name)
        || (!allowed && (SCRIPT.test(entry.name) || entry.name === 'package.json'))) {
        throw new Error(`unexpected Node or server-side script in packaged Resources: ${relative}`);
      }
      if (entry.isSymbolicLink()) {
        const target = path.relative(resourcesDir, fs.realpathSync(file));
        if (target === '..' || target.startsWith(`..${path.sep}`) || path.isAbsolute(target)) {
          throw new Error(`external link in packaged Resources: ${relative}`);
        }
      } else if (entry.isDirectory()) walk(file, allowed);
      else if (!entry.isFile()) throw new Error(`unexpected special file in packaged Resources: ${relative}`);
    }
  }
  walk(resourcesDir);
}

function verifyNativeResources({ resourcesDir, platform, arch, execute = false, timeoutMs = 60_000 }) {
  const dir = path.join(resourcesDir, 'app-server/native/prebuilt', `${platform}-${arch}`);
  const companions = platform === 'win32' ? [...COMPANIONS, 'multicc-desktop-agent'] : COMPANIONS;
  const binaries = [...companions.map(name => path.join(dir, executableName(name, platform))),
    path.join(resourcesDir, executableName('multicc-standalone', platform))];
  for (const file of binaries) {
    verify(file, platform, arch);
    if (platform !== 'win32') fs.accessSync(file, fs.constants.X_OK);
  }
  for (const rel of ['app-server/public/chat.html', 'app-server/public/air.html', 'app-server/multicc-release.json']) {
    fs.accessSync(path.join(resourcesDir, rel), fs.constants.R_OK);
  }
  auditNativeResources(resourcesDir);
  if (execute) {
    const result = spawnSync(binaries[0], ['--version'], { encoding: 'utf8', timeout: timeoutMs });
    if (result.error || result.status !== 0 || !result.stdout.startsWith('multicc-gateway ')) {
      throw new Error(`packaged gateway version probe failed: ${result.error?.message || result.stderr || result.status}`);
    }
  }
  return { dependencies: [], executed: execute };
}

module.exports = { auditNativeResources, executableName, nativeResources, verifyNativeResources };

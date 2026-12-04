'use strict';
// Foreground source-checkout launcher for the pure-Rust multicc-gateway binary.
const path = require('path');
const fs = require('fs');
const { spawn, spawnSync } = require('child_process');
const { ensureSourceRust } = require('./ensure-source-rust');

const root = path.resolve(__dirname, '..');
const windows = process.platform === 'win32';
const binName = windows ? 'multicc-gateway.exe' : 'multicc-gateway';

function newestMtimeMs(entry) {
  let stat;
  try {
    stat = fs.statSync(entry);
  } catch (_) {
    return 0;
  }
  if (!stat.isDirectory()) return stat.mtimeMs;
  let newest = stat.mtimeMs;
  let items;
  try {
    items = fs.readdirSync(entry, { withFileTypes: true });
  } catch (_) {
    return newest;
  }
  for (const item of items) {
    if (item.name === 'target' || item.name === 'prebuilt' || item.name === '.git' || item.name === 'node_modules') {
      continue;
    }
    const child = newestMtimeMs(path.join(entry, item.name));
    if (child > newest) newest = child;
  }
  return newest;
}

function isReleaseFresh(releaseBin) {
  let binStat;
  try {
    binStat = fs.statSync(releaseBin);
  } catch (_) {
    return false;
  }
  const nativeDir = path.join(root, 'native');
  const inputs = [
    path.join(nativeDir, 'Cargo.toml'),
    path.join(nativeDir, 'Cargo.lock'),
    ...['core', 'gateway', 'cpr', 'remote', 'cdpd', 'desktop-agent', 'writer-launcher'].map(
      name => path.join(nativeDir, name)
    ),
  ];
  for (const input of inputs) {
    if (newestMtimeMs(input) > binStat.mtimeMs) return false;
  }
  return true;
}

function resolveGateway() {
  if (process.env.MULTICC_GATEWAY_BIN && fs.existsSync(process.env.MULTICC_GATEWAY_BIN)) {
    return path.resolve(process.env.MULTICC_GATEWAY_BIN);
  }
  const releaseBin = path.join(root, 'native', 'target', 'release', binName);
  const manifestPath = path.join(root, 'native', 'Cargo.toml');
  if (fs.existsSync(manifestPath)) {
    if (isReleaseFresh(releaseBin)) return releaseBin;
    console.error('[start-gateway] multicc-gateway binary is missing or older than Rust sources; rebuilding release...');
    const build = spawnSync(
      'cargo',
      ['build', '--locked', '--release', '--manifest-path', manifestPath, '--target-dir', path.join(root, 'native', 'target')],
      { cwd: root, stdio: ['ignore', 2, 2] }
    );
    if (build.error || build.status !== 0 || !fs.existsSync(releaseBin)) {
      throw new Error(`failed to build ${releaseBin}: ${build.error ? build.error.message : `exit ${build.status}`}`);
    }
    return releaseBin;
  }
  if (fs.existsSync(releaseBin)) return releaseBin;
  const targetDir = path.join(root, 'native', 'prebuilt', `${process.platform}-${process.arch}`, binName);
  if (fs.existsSync(targetDir)) return targetDir;
  const built = ensureSourceRust({ repoRoot: root });
  return path.join(path.dirname(built), binName);
}

let child;
const daemonManaged = process.env.MULTICC_SOURCE_DAEMON === '1';
const pidFile = path.join(root, '.multicc.pid');

function start() {
  let gateway;
  try {
    gateway = resolveGateway();
  } catch (error) {
    console.error(error.message);
    process.exit(1);
  }
  const env = { ...process.env, MULTICC_SOURCE_ROOT: root, MULTICC_SOURCE_FOREGROUND: '1' };
  delete env.MULTICC_SOURCE_DAEMON;
  const dataRoot = path.resolve(root, env.MULTICC_DATA_DIR || root);
  try {
    env.MULTICC_RESTART_GENERATION = fs.readFileSync(path.join(dataRoot, '.restart-generation'), 'utf8').trim();
    env.MULTICC_RESTART_EXACT_PORT = '1';
  } catch (_) {
    delete env.MULTICC_RESTART_GENERATION;
    delete env.MULTICC_RESTART_EXACT_PORT;
  }
  child = spawn(gateway, ['serve', '--cwd', root, '--no-node', '--stdin-lifeline'], {
    stdio: ['pipe', 'inherit', 'inherit'],
    env,
    detached: !windows,
  });
  if (daemonManaged) {
    child.once('spawn', () => {
      try { fs.writeFileSync(pidFile, String(child.pid) + '\n'); }
      catch (error) { console.error(`cannot update ${pidFile}: ${error.message}`); }
    });
  }
  child.on('error', (error) => {
    console.error(`cannot start ${gateway}: ${error.message}`);
    process.exit(1);
  });
  child.on('exit', (code, signal) => {
    if (daemonManaged) {
      try { if (Number(fs.readFileSync(pidFile, 'utf8')) === child.pid) fs.unlinkSync(pidFile); } catch (_) {}
    }
    process.exit(code ?? (signal ? 128 + (require('os').constants.signals[signal] || 0) : 1));
  });
}

for (const signal of ['SIGINT', 'SIGTERM']) {
  process.on(signal, () => {
    if (child && !windows) child.kill(signal);
  });
}

start();

'use strict';
// Foreground source-checkout launcher for the pure-Rust multicc-gateway binary.
const path = require('path');
const fs = require('fs');
const { spawn } = require('child_process');
const { ensureSourceRust } = require('./ensure-source-rust');

const root = path.resolve(__dirname, '..');
const windows = process.platform === 'win32';
const binName = windows ? 'multicc-gateway.exe' : 'multicc-gateway';

function resolveGateway() {
  if (process.env.MULTICC_GATEWAY_BIN && fs.existsSync(process.env.MULTICC_GATEWAY_BIN)) {
    return path.resolve(process.env.MULTICC_GATEWAY_BIN);
  }
  const releaseBin = path.join(root, 'native', 'target', 'release', binName);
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

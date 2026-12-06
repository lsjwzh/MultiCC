'use strict';

// Resolve where the desktop shell finds the server, where it keeps user data,
// and what environment the backend child runs with. No electron import —
// main.js passes primitives (isPackaged/resourcesPath/userData) in, so this
// module stays testable under plain Node.
//
// Layout (packaged):
//   <resourcesPath>/app-server/   Rust backend executable and web assets (read-only)
//   <resourcesPath>/runtime/      optional runtime for Node-based session CLIs
//   <resourcesPath>/launcher/     standalone launcher + CLI (same as a package)
//   <userData>/data/              MULTICC_DATA_DIR — all server state
//   <userData>/data/memories      MULTICC_MEMORY_ROOT
//   <userData>/multicc.env        MULTICC_ENV_FILE — writable .env copy
//   <userData>/logs/              supervisor + server run logs
// Dev mode keeps every one of those under .desktop-dev-data/ in the checkout
// (or $MULTICC_DESKTOP_DATA) so a developer's CLI-server state is untouched.

const fs = require('fs');
const path = require('path');
const { execFileSync } = require('child_process');

const DEV_DATA_DIRNAME = '.desktop-dev-data';
// Default local host used when the server binds loopback or a wildcard address.
// Network bind policy itself is resolved by the Rust gateway (network_policy.rs),
// matching source/server mode: loopback without ACCESS_TOKEN, automatic IPv4 LAN
// when ACCESS_TOKEN is configured (unless opted out), or explicit HOST/ALLOW_REMOTE.
const DESKTOP_LOOPBACK_HOST = '127.0.0.1';

function envEnabled(value) {
  return /^(1|true|yes|on)$/i.test(String(value || '').trim());
}

function connectHostForBindHost(bindHost) {
  const trimmed = String(bindHost || '').trim();
  if (!trimmed || trimmed === '0.0.0.0' || trimmed === '127.0.0.1' || trimmed.toLowerCase() === 'localhost') {
    return DESKTOP_LOOPBACK_HOST;
  }
  if (trimmed === '::' || trimmed === '::1') return '[::1]';
  if (trimmed.includes(':')) return `[${trimmed.replace(/^\[|\]$/g, '')}]`;
  return trimmed;
}

// Mirror native/core/src/network_policy.rs so the desktop shell probes the same
// bind host the gateway will bind and loads a reachable local origin.
function resolveListenerHosts({ baseEnv = {}, dotenv = {} } = {}) {
  const merged = { ...baseEnv };
  for (const [key, value] of Object.entries(dotenv || {})) {
    if (merged[key] === undefined || merged[key] === '') merged[key] = value;
  }
  const configuredHost = [merged.HOST, merged.MULTICC_HOST]
    .map(value => String(value || '').trim())
    .find(Boolean) || '';
  const accessToken = String(merged.ACCESS_TOKEN || '');
  const remoteSetting = String(merged.MULTICC_ALLOW_REMOTE || '').trim();
  const autoLan = !configuredHost && !remoteSetting && accessToken.trim().length >= 6;
  const allowRemote = remoteSetting ? envEnabled(remoteSetting) : autoLan;
  const bindHost = configuredHost || (allowRemote ? '0.0.0.0' : DESKTOP_LOOPBACK_HOST);
  return { bindHost, connectHost: connectHostForBindHost(bindHost) };
}

// Where a staged standalone tree keeps its runtime — the same layout
// scripts/standalone-bundle.js writes and the launcher resolves, including
// Windows' missing bin/ level.
function runtimeNodeIn(resourcesPath, platform = process.platform) {
  return platform === 'win32'
    ? path.join(resourcesPath, 'runtime', 'node.exe')
    : path.join(resourcesPath, 'runtime', 'bin', 'node');
}

function resolveDesktopEnv({
  isPackaged,
  resourcesPath,
  userData,
  repoRoot = path.resolve(__dirname, '..', '..'),
} = {}) {
  if (typeof isPackaged !== 'boolean') throw new TypeError('[desktop-env] isPackaged (boolean) is required');
  if (!userData) throw new TypeError('[desktop-env] userData path is required');

  if (isPackaged) {
    if (!resourcesPath) throw new TypeError('[desktop-env] resourcesPath is required when packaged');
    const serverDir = path.join(resourcesPath, 'app-server');
    const dataRoot = path.join(userData, 'data');
    return {
      mode: 'packaged',
      serverDir,
      dataRoot,
      memoryRoot: path.join(dataRoot, 'memories'),
      envFile: path.join(userData, 'multicc.env'),
      logsDir: path.join(userData, 'logs'),
      runtimeInfoFile: path.join(userData, 'desktop-runtime.json'),
    };
  }

  const dataRoot = process.env.MULTICC_DESKTOP_DATA
    ? path.resolve(process.env.MULTICC_DESKTOP_DATA)
    : path.join(repoRoot, DEV_DATA_DIRNAME);
  return {
    mode: 'development',
    serverDir: repoRoot,
    dataRoot,
    memoryRoot: path.join(dataRoot, 'memories'),
    envFile: path.join(dataRoot, 'multicc.env'),
    logsDir: path.join(dataRoot, 'logs'),
    runtimeInfoFile: path.join(dataRoot, 'desktop-runtime.json'),
  };
}

// Use the target-specific executable staged with the backend.
function gatewayBinary({ serverDir, env = process.env, platform = process.platform, arch = process.arch }) {
  if (env.MULTICC_GATEWAY_BIN) return path.resolve(env.MULTICC_GATEWAY_BIN);
  const name = platform === 'win32' ? 'multicc-gateway.exe' : 'multicc-gateway';
  const dir = path.join(env.MULTICC_RUST_PREBUILT_DIR || path.join(serverDir, 'native', 'prebuilt'), `${platform}-${arch}`);
  return path.join(dir, name);
}

// Rust owns the listener. Closing the supervisor's stdin pipe tells it to
// shut down, including when the desktop process exits unexpectedly.
function gatewayLaunch({
  serverDir,
  packaged = false,
  env = process.env,
  platform,
  arch,
  exists = fs.existsSync,
}) {
  const command = gatewayBinary({ serverDir, env: packaged ? {} : env, platform, arch });
  if (!exists(command)) {
    const error = new Error(`Rust backend executable not found: ${command}`);
    error.code = 'GATEWAY_MISSING';
    throw error;
  }
  return { command, args: ['serve', '--cwd', serverDir, '--stdin-lifeline'] };
}

// Same tolerant KEY=VALUE parsing as src/host-env.js readEnvFile: one assignment
// per line, comments and blanks ignored, no interpolation. Self-contained here
// so desktop/lib never requires into the server package (which moves to
// extraResources when packaged).
function parseEnvFile(content) {
  const vars = {};
  String(content || '').split('\n').forEach(line => {
    const m = line.match(/^\s*([^#=]+?)\s*=\s*(.*?)\s*$/);
    if (m) vars[m[1]] = m[2];
  });
  return vars;
}

function readEnvValues(envFile) {
  try { return parseEnvFile(fs.readFileSync(envFile, 'utf8')); }
  catch (_) { return {}; }
}

function readRestartPort(dataRoot) {
  try {
    const generation = fs.readFileSync(path.join(dataRoot, '.restart-generation'), 'utf8').trim();
    const marker = fs.readFileSync(path.join(dataRoot, '.restart-port'), 'utf8').trim();
    const match = marker.match(/^([a-zA-Z0-9_-]+):([0-9]{1,5})$/);
    const port = match && Number(match[2]);
    return match && match[1] === generation && port >= 1 && port <= 65535 ? port : null;
  } catch (_) { return null; }
}

// Build the backend environment from the shell environment and optional dotenv
// defaults. Apply the selected listener and per-user paths last. `desktopShell`
// lets the backend hand bundle updates back to Electron.
function buildChildEnv({ port, desktopEnv, baseEnv = {}, dotenv = {}, runtimeNode, desktopShell = false }) {
  if (!Number.isInteger(port) || port <= 0) throw new TypeError('[desktop-env] port is required');
  if (!desktopEnv || !desktopEnv.dataRoot) throw new TypeError('[desktop-env] desktopEnv is required');
  const env = { ...baseEnv };
  for (const [key, value] of Object.entries(dotenv)) {
    if (env[key] === undefined || env[key] === '') env[key] = value;
  }
  env.PORT = String(port);
  env.MULTICC_DATA_DIR = desktopEnv.dataRoot;
  if (desktopEnv.mode === 'packaged') {
    // Child tools should resolve executables from this installation.
    env.MULTICC_RUST_PREBUILT_DIR = path.join(desktopEnv.serverDir, 'native', 'prebuilt');
    delete env.MULTICC_RUST_ADDON;
  }
  // The detached restart supervisor publishes one generation before the old
  // gateway exits. Re-read it on each spawn, including crash-loop retries.
  try { env.MULTICC_RESTART_GENERATION = fs.readFileSync(path.join(desktopEnv.dataRoot, '.restart-generation'), 'utf8').trim(); env.MULTICC_RESTART_EXACT_PORT = '1'; }
  catch (_) { delete env.MULTICC_RESTART_GENERATION; delete env.MULTICC_RESTART_EXACT_PORT; }
  env.MULTICC_MEMORY_ROOT = desktopEnv.memoryRoot;
  env.MULTICC_ENV_FILE = desktopEnv.envFile;
  env.MULTICC_DESKTOP = '1';
  // Always written explicitly: the marker describes the process tree, never
  // whatever the launching environment happened to carry.
  if (desktopShell) {
    env.MULTICC_DESKTOP_SHELL = '1';
    // The renderer and the health probe both use the port picked by Electron.
    env.MULTICC_RESTART_EXACT_PORT = '1';
  } else delete env.MULTICC_DESKTOP_SHELL;
  delete env.ELECTRON_RUN_AS_NODE;
  delete env.MULTICC_STANDALONE_DETACHED;
  return env;
}

// Put a directory first on the child's PATH. Windows spells the variable
// `Path`, and a child that ends up with both spellings gets whichever the OS
// picks, so find the existing key instead of adding a second one.
function prependPathEntry(env, dir) {
  const key = Object.keys(env).find(name => name.toLowerCase() === 'path') || 'PATH';
  const parts = String(env[key] || '').split(path.delimiter).filter(Boolean);
  if (parts[0] !== dir) parts.unshift(dir);
  env[key] = parts.join(path.delimiter);
  return env;
}

// ── macOS Gatekeeper/TCC safeguards ────────────────────────────────────────
// A bundle that still carries the "downloaded from the internet" flag and is
// run where it landed is executed by Gatekeeper from a random read-only
// AppTranslocation path. Nothing about that works quietly: permissions the user
// grants are recorded against a path that changes on the next launch, so they
// can never stick, and file access fails in ways that read like bugs. Both
// entry points share this module, which is why the detection lives here.
const APP_TRANSLOCATION_RE = /\/AppTranslocation\//;

function isAppTranslocated(target) {
  return APP_TRANSLOCATION_RE.test(String(target || ''));
}

// Returns the message to print, or null when the process runs from a normal
// location. `target` is any path inside the running bundle (__dirname works).
function translocationGuidance(target) {
  if (!isAppTranslocated(target)) return null;
  const bundle = /^(.*\.app)\/Contents\//.exec(String(target));
  const dir = bundle ? bundle[1].replace(/\/[^/]*\.app$/, '') : String(target);
  return [
    '[multicc] 警告：程序正从 macOS 的随机只读副本里运行（AppTranslocation）。',
    '  原因：这个目录还带着「从网络下载」的隔离标记，Gatekeeper 就从临时路径运行它。',
    '  后果：磁盘权限授权会记在那个每次启动都会变的临时路径上，等于授权不上（git 也会报 Operation not permitted）。',
    '  处理：把整个目录移出「下载」目录，并去掉隔离标记——',
    `    xattr -dr com.apple.quarantine "${dir}"`,
    '  然后重新启动 MultiCC。',
  ].join('\n');
}

// Strip the quarantine flag from a freshly unpacked bundle. Safe to call on any
// platform (no-op off darwin) and never fatal: an unreadable xattr is not a
// reason to refuse an installation.
function dequarantine(dir, { platform = process.platform, logger = null } = {}) {
  if (platform !== 'darwin') return false;
  try {
    execFileSync('xattr', ['-dr', 'com.apple.quarantine', dir], { stdio: 'ignore' });
    return true;
  } catch (error) {
    if (logger && logger.log) logger.log(`[multicc] could not clear the download flag (${error.message})`);
    return false;
  }
}

function ensureWritableDirs(desktopEnv) {
  for (const dir of [desktopEnv.dataRoot, desktopEnv.memoryRoot, desktopEnv.logsDir,
    path.dirname(desktopEnv.envFile), path.dirname(desktopEnv.runtimeInfoFile)]) {
    fs.mkdirSync(dir, { recursive: true });
  }
}

module.exports = {
  APP_TRANSLOCATION_RE,
  DEV_DATA_DIRNAME,
  DESKTOP_LOOPBACK_HOST,
  connectHostForBindHost,
  resolveListenerHosts,
  resolveDesktopEnv,
  gatewayBinary,
  gatewayLaunch,
  parseEnvFile,
  readEnvValues,
  buildChildEnv,
  readRestartPort,
  ensureWritableDirs,
  prependPathEntry,
  runtimeNodeIn,
  isAppTranslocated,
  translocationGuidance,
  dequarantine,
};

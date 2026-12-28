#!/usr/bin/env node
'use strict';
const fs = require('node:fs');
const path = require('node:path');
const { spawnSync } = require('node:child_process');
const { nativeBinaryArch, nativeBinaryPlatform } = require('./native-arch');
const { sourcePaths, sourceFingerprint, probeAddon, provenancePath, writeProvenance } = require('./rust-source-cache');

// 源码构建时单独编译远控进程：远控编不出来只让「🖥 屏幕」不可用，
// 不能连累服务启动。workspace 里还没有 remote 时跳过它。
const REMOTE_CRATE = 'multicc-remote';
// CDP 网关（三平台同一份实现）。编不出来只让「一次审批」退化成直连，不影响启动。
const CDPD_CRATE = 'multicc-cdpd';
// Rust 前门（native/gateway）：占公开端口并看护 node。三个平台的所有启动入口都经它启动。
// 所有平台必需；构建或协议探针失败时停止启动。
const GATEWAY_CRATE = 'multicc-gateway';
const RESTART_BIN = 'restart-supervisor';
const STANDALONE_BIN = 'multicc-standalone';
const WRITER_BIN = 'multicc-writer';
const DESKTOP_AGENT_CRATE = 'multicc-desktop-agent';

function targetFor(platform, arch) {
  const targets = { 'darwin-arm64': 'aarch64-apple-darwin', 'darwin-x64': 'x86_64-apple-darwin',
    'linux-x64': 'x86_64-unknown-linux-gnu', 'linux-arm64': 'aarch64-unknown-linux-gnu',
    'win32-x64': 'x86_64-pc-windows-msvc', 'win32-arm64': 'aarch64-pc-windows-msvc' };
  const target = targets[`${platform}-${arch}`];
  if (!target) throw new Error('不支持的 Rust 构建目标');
  return target;
}

function remoteBinaryName(platform) {
  return platform === 'win32' ? 'multicc-remote.exe' : 'multicc-remote';
}

// 远控二进制只认原生模块同目录那一个（Node 端查找顺序见
// docs/remote-screen-process.md §1），所以路径一律由模块路径推导。
function remoteBinaryPath(addonPath, platform = process.platform) {
  return path.join(path.dirname(addonPath), remoteBinaryName(platform));
}

function workspaceMembers(repoRoot) {
  try {
    const body = fs.readFileSync(path.join(repoRoot, 'native/Cargo.toml'), 'utf8');
    const members = body.match(/^\s*members\s*=\s*\[([^\]]*)\]/m);
    return members ? [...members[1].matchAll(/"([^"]+)"/g)].map(match => match[1]) : [];
  } catch (_) {
    return [];
  }
}

function hasRemoteCrate(repoRoot) {
  return workspaceMembers(repoRoot).includes('remote');
}

function hasCdpdCrate(repoRoot) {
  return workspaceMembers(repoRoot).includes('cdpd');
}

function hasGatewayCrate(repoRoot) {
  return workspaceMembers(repoRoot).includes('gateway');
}

function cdpdBinaryName(platform) {
  return platform === 'win32' ? 'multicc-cdpd.exe' : 'multicc-cdpd';
}

function gatewayBinaryName(platform) {
  return platform === 'win32' ? 'multicc-gateway.exe' : 'multicc-gateway';
}

function restartBinaryName(platform) {
  return platform === 'win32' ? `${RESTART_BIN}.exe` : RESTART_BIN;
}

// --version 打印一行 `multicc-cdpd <协议版本> <crate 版本>`。调用方只和同协议的网关
// 说话，编出一个对不上的二进制等于没编。这里必须与 native/cdpd/src/lib.rs 的 PROTOCOL_VERSION 一致。
// 3：Chrome 授权框改由 MultiCC Agent 点击；2 的常驻进程还会自己调 osascript，网关启动时换掉。
const CDPD_PROTOCOL = 3;
const CDPD_VERSION_PREFIX = `${CDPD_CRATE} ${CDPD_PROTOCOL} `;

function probeCdpdVersion(file, { run = spawnSync } = {}) {
  const result = run(file, ['--version'], { encoding: 'utf8', timeout: 15_000 });
  const output = `${result.stdout || ''}`.trim();
  const ok = !result.error && result.status === 0 && output.startsWith(CDPD_VERSION_PREFIX);
  return { ok, output, status: result.status, error: result.error };
}

// --version 打印一行 `multicc-gateway 15 <crate 版本>`；协议号必须和
// native/gateway/src/lib.rs、src/native/binding.js 的 GATEWAY_PROTOCOL 一致。
// 2：加了 --stdin-lifeline，Node 以 0 退出时前门随之退出（docs/gateway.md §7）。
// 3：L7 前门（hyper/axum，按连接独占上游 HTTP 连接）。
// 4：认证控制通道与 Rust 前门登录、交换、WS 票据端点。
// 5：service 配置、HTTP 与 WS 代理进入前门，删除 Node 对应宿主。
const GATEWAY_PROTOCOL = 15;
const GATEWAY_VERSION_PREFIX = `${GATEWAY_CRATE} ${GATEWAY_PROTOCOL} `;

function probeGatewayVersion(file, { run = spawnSync } = {}) {
  const result = run(file, ['--version'], { encoding: 'utf8', timeout: 15_000 });
  const output = `${result.stdout || ''}`.trim();
  const ok = !result.error && result.status === 0 && output.startsWith(GATEWAY_VERSION_PREFIX);
  return { ok, output, status: result.status, error: result.error };
}

function verify(file, platform, arch) {
  if (nativeBinaryArch(file) !== arch || nativeBinaryPlatform(file) !== platform) {
    throw new Error(`Rust 模块的平台或架构不匹配：需要 ${platform}-${arch}`);
  }
}

function executable(file) {
  try {
    if (process.platform === 'win32') return fs.statSync(file).isFile();
    return (fs.statSync(file).mode & 0o111) === 0o111;
  } catch (_) {
    return false;
  }
}

// --version 打印一行 `multicc-remote 1 <crate 版本>`；`1` 是协议版本
// （docs/remote-screen-process.md §1）。Node 端靠这一行确认二进制能跑。
function probeRemoteVersion(file, { run = spawnSync } = {}) {
  const result = run(file, ['--version'], { encoding: 'utf8', timeout: 15_000 });
  const output = `${result.stdout || ''}`.trim();
  const ok = !result.error && result.status === 0 && output.startsWith(`${REMOTE_CRATE} 1 `);
  return { ok, output, status: result.status, error: result.error };
}

function copyStaged(source, file, { executable: wantsExecutable, suffix = '.tmp' }) {
  fs.mkdirSync(path.dirname(file), { recursive: true });
  // 原生模块的临时文件必须留着 .node 后缀：probe 用 require() 加载它，
  // 未知后缀会被当成 JS 解析，而不是 dlopen。
  const temporary = `${file}.${process.pid}${suffix}`;
  try {
    fs.copyFileSync(source, temporary);
    // copyFileSync 不保留权限位：可执行文件在打包/解包链路上必须自己 chmod，
    // 否则会重演 gradlew 100644 → exit 126 的老坑。
    if (wantsExecutable && process.platform !== 'win32') fs.chmodSync(temporary, 0o755);
    return temporary;
  } catch (error) {
    fs.rmSync(temporary, { force: true });
    throw error;
  }
}

// The first load of a freshly copied library includes the OS loader and the full
// interface probe. Cache hits continue to use the shorter startup deadline.
function probeStagedAddon(file) {
  return probeAddon(file, process.execPath, 45_000);
}

function normalizeProfile(value) {
  const normalized = String(value || 'release').trim().toLowerCase();
  if (normalized === 'dev' || normalized === 'release') return normalized;
  throw new Error(`不支持的 Rust 构建配置：${value}（仅支持 dev 或 release）`);
}

function build({ platform = process.platform, arch = process.arch,
  out = process.env.MULTICC_RUST_PREBUILT_DIR,
  targetDir = process.env.CARGO_TARGET_DIR,
  profile = process.env.MULTICC_RUST_PROFILE || 'release',
  requireRemote = process.env.MULTICC_REQUIRE_RUST_BUNDLE === '1',
  remoteOnly = false, cdpdOnly = false, gatewayOnly = false, distribution = false, repoRoot, run = spawnSync, probe = probeStagedAddon, logger = console } = {}) {
  const repo = path.resolve(repoRoot || path.resolve(__dirname, '..'));
  const target = targetFor(platform, arch);
  const buildProfile = normalizeProfile(profile);
  const profileDir = buildProfile === 'dev' ? 'debug' : 'release';
  const fingerprintEnv = { ...process.env, MULTICC_RUST_PROFILE: buildProfile };
  const fingerprint = sourceFingerprint(repo, fingerprintEnv);
  const defaults = !out || !targetDir ? sourcePaths(repo, fingerprintEnv) : null;
  out ||= defaults.prebuiltDir;
  targetDir ||= defaults.targetDir;
  const manifest = path.join(repo, 'native/Cargo.toml');
  const cargoEnv = { ...process.env, CARGO_TARGET_DIR: path.resolve(targetDir) };
  const cargo = (packages, bins = []) => {
    const args = ['build', '--locked'];
    if (buildProfile === 'release') args.push('--release');
    args.push('--manifest-path', manifest, '--target', target);
    for (const crate of packages) args.push('-p', crate);
    for (const bin of bins) args.push('--bin', bin);
    const result = run('cargo', args, { cwd: repo, stdio: 'inherit', env: cargoEnv });
    if (result.error || result.status !== 0) {
      throw new Error(`Rust 构建失败（${packages.join('、')}）；请检查 Rust 工具链、目标标准库和链接器`);
    }
  };
  const members = workspaceMembers(repo);
  const fullBuild = !remoteOnly && !cdpdOnly && !gatewayOnly;
  const buildAddon = !distribution && fullBuild && members.includes('addon');
  const buildRemote = !cdpdOnly && !gatewayOnly && members.includes('remote');
  const buildCdpd = !gatewayOnly && members.includes('cdpd');
  const buildGateway = !remoteOnly && !cdpdOnly && members.includes('gateway');
  const buildDesktopAgent = platform === 'win32' && fullBuild && members.includes('desktop-agent');
  const batchBuild = fullBuild && requireRemote && !buildAddon;
  if (batchBuild) {
    const packages = new Map();
    if (buildRemote) packages.set(REMOTE_CRATE, [REMOTE_CRATE]);
    if (buildCdpd) packages.set(CDPD_CRATE, [CDPD_CRATE]);
    if (buildGateway) {
      packages.set(GATEWAY_CRATE, distribution ? [GATEWAY_CRATE, STANDALONE_BIN] : [GATEWAY_CRATE]);
      packages.set('multicc-core', [RESTART_BIN]);
      if (distribution) packages.set('multicc-writer-launcher', [WRITER_BIN]);
    }
    if (buildDesktopAgent) packages.set(DESKTOP_AGENT_CRATE, [DESKTOP_AGENT_CRATE]);
    if (packages.size) cargo([...packages.keys()], [...packages.values()].flat());
  }
  const buildCrate = crate => {
    if (!batchBuild) cargo([crate]);
  };
  const produced = [];

  if (buildAddon) {
    buildCrate('multicc-addon');
    const library = platform === 'win32' ? 'multicc_addon.dll'
      : platform === 'darwin' ? 'libmulticc_addon.dylib' : 'libmulticc_addon.so';
    const source = path.resolve(targetDir, target, profileDir, library);
    verify(source, platform, arch);
    const file = path.resolve(out, `${platform}-${arch}`, 'multicc_core.node');
    const temporary = copyStaged(source, file, { executable: false, suffix: '.tmp.node' });
    try {
      if (platform === process.platform && arch === process.arch && !probe(temporary)) throw new Error('Rust 接口版本不匹配');
      fs.renameSync(temporary, file);
    } finally {
      fs.rmSync(temporary, { force: true });
    }
    produced.push({ kind: '模块', file });
    logger.log(`Rust 模块已构建：${file}`);
  }

  let remote = null;
  let remoteError = null;
  if (!buildRemote) {
    // 迁移进行中的正常状态：源码里还没有远控进程，什么都不缺。
    if (!cdpdOnly && !gatewayOnly) logger.log('native/remote 尚未加入 cargo workspace，跳过远控二进制 multicc-remote。');
  } else {
    const source = path.resolve(targetDir, target, profileDir, remoteBinaryName(platform));
    const file = path.resolve(out, `${platform}-${arch}`, remoteBinaryName(platform));
    try {
      buildCrate(REMOTE_CRATE);
      verify(source, platform, arch);
      const temporary = copyStaged(source, file, { executable: true });
      try {
        if (platform === process.platform && arch === process.arch) {
          const probed = probeRemoteVersion(temporary, { run });
          if (!probed.ok) {
            throw new Error(`--version 校验失败（期望以 "${REMOTE_CRATE} 1 " 开头，实际输出：${probed.output || `退出码 ${probed.status}`}）`);
          }
        }
        fs.renameSync(temporary, file);
      } finally {
        fs.rmSync(temporary, { force: true });
      }
      produced.push({ kind: '远控二进制', file });
      remote = file;
      logger.log(`远控二进制已构建：${file}`);
    } catch (error) {
      remoteError = error;
      if (requireRemote) throw new Error(`远控二进制构建失败：${error.message}`);
      logger.error(`警告：远控二进制 ${REMOTE_CRATE} 未构建，「🖥 屏幕」本次不可用：${error.message}`);
      logger.error('修复：安装可用的 Rust 工具链后重新执行 ./multicc start，或设置 MULTICC_REMOTE_BIN 指向已编译的 multicc-remote。');
    }
  }

  let cdpd = null;
  let cdpdError = null;
  if (!buildCdpd) {
    if (!gatewayOnly) logger.log('native/cdpd 尚未加入 cargo workspace，跳过 CDP 网关 multicc-cdpd。');
  } else {
    const name = platform === 'win32' ? 'multicc-cdpd.exe' : 'multicc-cdpd';
    const source = path.resolve(targetDir, target, profileDir, name);
    const file = path.resolve(out, `${platform}-${arch}`, name);
    try {
      buildCrate(CDPD_CRATE);
      verify(source, platform, arch);
      const temporary = copyStaged(source, file, { executable: true });
      try {
        if (platform === process.platform && arch === process.arch) {
          const result = run(temporary, ['--version'], { encoding: 'utf8', timeout: 15_000 });
          const output = `${result.stdout || ''}`.trim();
          if (result.status !== 0 || !output.startsWith(CDPD_VERSION_PREFIX)) {
            throw new Error(`--version 校验失败（期望以 "${CDPD_VERSION_PREFIX}" 开头，实际输出：${output || `退出码 ${result.status}`}）`);
          }
        }
        fs.renameSync(temporary, file);
      } finally {
        fs.rmSync(temporary, { force: true });
      }
      produced.push({ kind: 'CDP 网关', file });
      cdpd = file;
      logger.log(`CDP 网关已构建：${file}`);
    } catch (error) {
      // 网关编不出来只是退回「每条连接一次授权」，不能连累服务启动；但发布路径
      // 和远控一样必须报错，否则安装包会像 v2.12.0 那样悄悄缺件。
      cdpdError = error;
      if (requireRemote) throw new Error(`CDP 网关构建失败：${error.message}`);
      logger.error(`警告：CDP 网关 ${CDPD_CRATE} 未构建，浏览器授权会退化成每次连接一次：${error.message}`);
    }
  }

  // Rust 前门：占公开端口、看护 node，是所有平台唯一的启动方式（docs/gateway.md §8）。
  // 这里编不出来只告警：源码启动由 ensure-source-rust 单独重试、仍失败就拒绝启动；
  // 发布路径直接报错。
  let gateway = null;
  let gatewayError = null;
  if (!buildGateway) {
    if (!remoteOnly && !cdpdOnly) logger.log('native/gateway 尚未加入 cargo workspace，跳过 Rust 前门 multicc-gateway。');
  } else {
    const name = gatewayBinaryName(platform);
    const source = path.resolve(targetDir, target, profileDir, name);
    const file = path.resolve(out, `${platform}-${arch}`, name);
    try {
      buildCrate(GATEWAY_CRATE);
      buildCrate('multicc-core');
      if (distribution) {
        buildCrate('multicc-writer-launcher');
        const suffix = platform === 'win32' ? '.exe' : '';
        for (const bin of [STANDALONE_BIN, WRITER_BIN]) {
          const binary = `${bin}${suffix}`;
          const binarySource = path.resolve(targetDir, target, profileDir, binary);
          const binaryFile = path.resolve(out, `${platform}-${arch}`, binary);
          verify(binarySource, platform, arch);
          const temporary = copyStaged(binarySource, binaryFile, { executable: true });
          try { fs.renameSync(temporary, binaryFile); }
          finally { fs.rmSync(temporary, { force: true }); }
          produced.push({ kind: bin, file: binaryFile });
        }
      }
      const restartName = restartBinaryName(platform);
      const restartSource = path.resolve(targetDir, target, profileDir, restartName);
      const restartFile = path.resolve(out, `${platform}-${arch}`, restartName);
      verify(restartSource, platform, arch);
      const restartTemporary = copyStaged(restartSource, restartFile, { executable: true });
      try { fs.renameSync(restartTemporary, restartFile); }
      finally { fs.rmSync(restartTemporary, { force: true }); }
      produced.push({ kind: 'restart supervisor', file: restartFile });
      verify(source, platform, arch);
      const temporary = copyStaged(source, file, { executable: true });
      try {
        if (platform === process.platform && arch === process.arch) {
          const probed = probeGatewayVersion(temporary, { run });
          if (!probed.ok) {
            throw new Error(`--version 校验失败（期望以 "${GATEWAY_VERSION_PREFIX}" 开头，实际输出：${probed.output || `退出码 ${probed.status}`}）`);
          }
        }
        fs.renameSync(temporary, file);
      } finally {
        fs.rmSync(temporary, { force: true });
      }
      produced.push({ kind: 'Rust 前门', file });
      gateway = file;
      logger.log(`Rust 前门已构建：${file}`);
    } catch (error) {
      gatewayError = error;
      if (requireRemote) throw new Error(`Rust 前门构建失败：${error.message}`);
      logger.error(`警告：Rust 前门 ${GATEWAY_CRATE} 未构建：${error.message}`);
    }
  }

  // Windows desktop capture/input is a separate per-user process. Ship its
  // prebuilt binary so installation does not require a Rust toolchain.
  if (buildDesktopAgent) {
    const name = `${DESKTOP_AGENT_CRATE}.exe`;
    const source = path.resolve(targetDir, target, profileDir, name);
    const file = path.resolve(out, `${platform}-${arch}`, name);
    try {
      buildCrate(DESKTOP_AGENT_CRATE);
      verify(source, platform, arch);
      const temporary = copyStaged(source, file, { executable: true });
      try {
        if (platform === process.platform && arch === process.arch) {
          const result = run(temporary, ['--version'], { encoding: 'utf8', timeout: 15_000 });
          if (result.status !== 0 || !String(result.stdout || '').startsWith('multicc-desktop-agent ')) {
            throw new Error('Windows desktop agent failed its version check');
          }
        }
        fs.renameSync(temporary, file);
      } finally {
        fs.rmSync(temporary, { force: true });
      }
      produced.push({ kind: 'Windows desktop agent', file });
      logger.log(`Windows desktop agent built: ${file}`);
    } catch (error) {
      if (requireRemote) throw error;
      logger.error(`Windows desktop agent unavailable: ${error.message}`);
    }
  }

  // Record the source these files were built from (see rust-source-cache.js). An
  // edit during the build leaves no record, so nothing can vouch for mixed output.
  // 两个产物一起记账：任何一个没有来源记录，都当成不是当前源码编的。
  const stable = sourceFingerprint(repo, fingerprintEnv) === fingerprint;
  for (const { file } of produced) {
    if (stable) writeProvenance(file, fingerprint);
    else fs.rmSync(provenancePath(file), { force: true });
  }
  const addon = produced.find(item => item.kind === '模块');
  return { addon: addon ? addon.file : null, remote, remoteError, cdpd, cdpdError, gateway, gatewayError };
}

function parseArgs(argv, env = process.env) {
  const options = {
    requireRemote: env.MULTICC_REQUIRE_RUST_BUNDLE === '1',
    profile: normalizeProfile(env.MULTICC_RUST_PROFILE || 'release'),
  };
  for (let i = 0; i < argv.length; i += 1) {
    const flag = argv[i];
    if (flag === '--remote-only') { options.remoteOnly = true; continue; }
    if (flag === '--cdpd-only') { options.cdpdOnly = true; continue; }
    if (flag === '--distribution') { options.distribution = true; options.requireRemote = true; continue; }
    if (flag === '--gateway-only') { options.gatewayOnly = true; continue; }
    if (flag === '--require-remote') { options.requireRemote = true; continue; }
    if (flag === '--dev') { options.profile = 'dev'; continue; }
    const key = { '--out': 'out', '--platform': 'platform', '--arch': 'arch', '--target-dir': 'targetDir', '--profile': 'profile' }[flag];
    if (!key || !argv[i + 1]) {
      throw new Error('参数：--out 目录 --platform 平台 --arch 架构 --target-dir 编译缓存目录 [--profile dev|release] [--dev] [--remote-only] [--cdpd-only] [--gateway-only] [--distribution] [--require-remote]');
    }
    const value = argv[++i];
    options[key] = key === 'profile' ? normalizeProfile(value) : value;
  }
  return options;
}

if (require.main === module) {
  try {
    build(parseArgs(process.argv.slice(2)));
  } catch (error) { console.error(error.message); process.exitCode = 1; }
}
module.exports = {
  REMOTE_CRATE, CDPD_CRATE, CDPD_PROTOCOL, GATEWAY_CRATE, GATEWAY_PROTOCOL,
  build, executable, hasRemoteCrate, hasCdpdCrate, hasGatewayCrate, normalizeProfile, parseArgs, probeRemoteVersion,
  probeCdpdVersion, probeGatewayVersion, cdpdBinaryName, gatewayBinaryName, restartBinaryName, remoteBinaryName,
  remoteBinaryPath, targetFor, verify, workspaceMembers,
};

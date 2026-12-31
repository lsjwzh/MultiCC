#!/usr/bin/env node
'use strict';

// Assemble the standalone archive from target binaries staged by
// build-rust-kernels.js --distribution. Linux and macOS use tar.gz, Windows
// uses zip. The desktop shell shares the app-server Resources tree.
const crypto = require('crypto');
const fs = require('fs');
const os = require('os');
const path = require('path');
const { spawnSync } = require('child_process');

const { createZipArchive } = require('./zip-archive');
const { nativeResources, verifyNativeResources } = require('./standalone-native-resources');

const MACOS_FLOOR = '11.0';
const SUPPORTED_PLATFORMS = new Set(['darwin', 'linux', 'win32']);
const SUPPORTED_ARCHES = new Set(['x64', 'arm64']);
const BUNDLE_README = '使用说明.txt';

function parseArgs(argv) {
  const args = {
    platform: process.platform,
    arch: process.arch,
        out: null,
    repoRoot: null,
    install: true,
    runtime: true,
    verify: true,
    archive: true,
    agent: true,
    runtimeTarball: null,
    cacheDir: path.join(os.tmpdir(), 'multicc-standalone-cache'),
    help: false,
  };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === '--platform') args.platform = argv[++i];
    else if (arg === '--arch') args.arch = argv[++i];
    else if (arg === '--node-version') args.nodeVersion = argv[++i];
    else if (arg === '--out') args.out = argv[++i];
    else if (arg === '--repo-root') args.repoRoot = argv[++i];
    else if (arg === '--runtime-tarball') args.runtimeTarball = path.resolve(argv[++i]);
    else if (arg === '--cache-dir') args.cacheDir = argv[++i];
    else if (arg === '--install') args.install = true;
    else if (arg === '--no-install') args.install = false;
    else if (arg === '--runtime') args.runtime = true;
    else if (arg === '--no-runtime') args.runtime = false;
    else if (arg === '--verify') args.verify = true;
    else if (arg === '--no-verify') args.verify = false;
    else if (arg === '--archive') args.archive = true;
    else if (arg === '--no-archive') args.archive = false;
    else if (arg === '--no-agent') args.agent = false;
    else if (arg === '--help' || arg === '-h') args.help = true;
    else { console.error(`unknown argument: ${arg}`); process.exit(2); }
  }
  if (!SUPPORTED_PLATFORMS.has(args.platform)) {
    console.error(`unsupported --platform ${args.platform} (expected darwin|linux|win32)`);
    process.exit(2);
  }
  if (!SUPPORTED_ARCHES.has(args.arch)) {
    console.error(`unsupported --arch ${args.arch} (expected x64|arm64)`);
    process.exit(2);
  }
  return args;
}

function bundleName(version, platform, arch) {
  return `multicc-standalone-${version}-${platform}-${arch}`;
}

function sha256File(file) {
  return crypto.createHash('sha256').update(fs.readFileSync(file)).digest('hex');
}

function macosInfoPlist({ version, resourcesName }) {
  return `<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key>
  <string>MultiCC</string>
  <key>CFBundleDisplayName</key>
  <string>MultiCC</string>
  <key>CFBundleIdentifier</key>
  <string>io.github.lsjwzh.multicc.standalone</string>
  <key>CFBundleExecutable</key>
  <string>MultiCC</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>${version}</string>
  <key>CFBundleVersion</key>
  <string>${version}</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>LSMinimumSystemVersion</key>
  <string>${MACOS_FLOOR}</string>
  <key>NSHumanReadableCopyright</key>
  <string>MultiCC — MIT licensed</string>
  <key>NSDesktopFolderUsageDescription</key>
  <string>MultiCC 需要访问「桌面」才能把工作目录设在这里。</string>
  <key>NSDocumentsFolderUsageDescription</key>
  <string>MultiCC 需要访问「文档」才能把工作目录设在这里。</string>
  <key>NSDownloadsFolderUsageDescription</key>
  <string>MultiCC 需要访问「下载」才能把工作目录设在这里。</string>
  <key>NSRemovableVolumesUsageDescription</key>
  <string>MultiCC 需要访问外接磁盘才能把工作目录设在这里。</string>
  <key>NSNetworkVolumesUsageDescription</key>
  <string>MultiCC 需要访问网络磁盘才能把工作目录设在这里。</string>
  <key>ResourcesDirName</key>
  <string>${resourcesName}</string>
</dict>
</plist>
`;
}

// Keep wrapper path resolution inside POSIX sh so restricted PATH launchers
// do not need a second executable just to locate Resources.
const LOCATE_WRAPPER = `case "$0" in
  */*) HERE=\${0%/*} ;;
  *) HERE=. ;;
esac
HERE="$(CDPATH= cd -- "$HERE" && pwd -P)"`;

function macosLauncherScript() {
  return `#!/bin/sh
# MultiCC standalone entry point. LaunchServices runs this file directly (no
# Terminal window appears); it hands over to the packaged Rust launcher.
set -e
${LOCATE_WRAPPER}
RESOURCES="$(CDPATH= cd -- "$HERE/../Resources" && pwd -P)"
exec "$RESOURCES/multicc-standalone" __app "$@"
`;
}

// The `multicc` command every wrapper below funnels into. Keeping the path
// resolution here (and only here) means the .command/.cmd/double-click entries
// cannot drift from what the CLI itself expects.
function macosCommandScript({ subcommand }) {
  return `#!/bin/sh
# Double-click wrapper: multicc ${subcommand}. Keep this file next to MultiCC.app.
set -e
${LOCATE_WRAPPER}
exec "$HERE/multicc" ${subcommand} "$@"
`;
}

function posixScript({ subcommand }) {
  return `#!/bin/sh
# MultiCC standalone: multicc ${subcommand}. Keep this file next to Resources/.
set -e
${LOCATE_WRAPPER}
exec "$HERE/multicc" ${subcommand} "$@"
`;
}

// cmd.exe walks a batch file by byte offset, assuming CRLF line endings. In an
// LF-only .cmd that offset drifts one byte per line until the parser resumes
// mid-token: on v2.0.5 the Windows smoke test died with `'m' is not recognized
// as an internal or external command`, which is line 2's `rem` split into
// `re` + `m`. Every .cmd the builder writes goes through here, so the line
// endings can never depend on the host that produced the bundle.
function windowsScript(content) {
  return content.replace(/\r?\n/g, '\r\n');
}

function windowsCommandScript({ subcommand }) {
  return `@echo off
rem MultiCC standalone: multicc ${subcommand}. Keep this file next to Resources\\.
setlocal DisableDelayedExpansion
"%~dp0Resources\\multicc-standalone.exe" ${subcommand} %*
exit /b %errorlevel%
`;
}

// The user-facing command of the bundle. On macOS it has to reach through
// MultiCC.app/Contents/Resources; elsewhere Resources/ is a sibling.
function multiccWrapper({ platform }) {
  const rel = platform === 'darwin' ? 'MultiCC.app/Contents/Resources' : 'Resources';
  return `#!/bin/sh
set -e
${LOCATE_WRAPPER}
exec "$HERE/${rel}/multicc-standalone" "$@"
`;
}

function multiccWrapperWindows() {
  return `@echo off
setlocal DisableDelayedExpansion
"%~dp0Resources\\multicc-standalone.exe" %*
exit /b %errorlevel%
`;
}

function bundleReadme({ version, platform, macosFloor }) {
  const mac = platform === 'darwin';
  const cmd = mac ? './multicc' : platform === 'win32' ? 'multicc.cmd' : './multicc';
  const lines = [
    `MultiCC 单文件版（standalone）${version}`,
    `${platform} / 内置 Rust 后端。运行 MultiCC 的工作区功能需要 Git。`,
    '',
    '## 最快的用法',
    '',
    mac
      ? '双击 `MultiCC.app`。就这样 —— 浏览器会自动打开界面（默认 http://127.0.0.1:3000，端口被占用时会自动往后找）。\n'
        + '首次打开若提示「无法验证开发者」：右键点图标 → 打开 → 再点「打开」。'
      : platform === 'win32'
        ? '双击 `Start-MultiCC.cmd`。就这样 —— 浏览器会自动打开界面。'
        : '运行 `./start-multicc.sh`（或者先 `chmod +x multicc` 再 `./multicc start`）。',
    '',
    `想用命令行，就认准一个命令：${cmd}`,
    '',
    '## 命令一览',
    '',
    '```',
    `${cmd} start             启动（后台运行 + 自动开浏览器）`,
    `${cmd} start -f          前台启动（Ctrl-C 停止）`,
    `${cmd} stop              优雅停止`,
    `${cmd} restart           重启`,
    `${cmd} status            看运行状态和访问地址`,
    `${cmd} url               只打印访问地址`,
    `${cmd} open              打开界面`,
    `${cmd} log --follow      跟踪日志`,
    `${cmd} config list       看配置`,
    `${cmd} config set PORT 8123     改端口（下次 start 生效）`,
    `${cmd} update            升级到最新版（自动下载、校验、替换，数据不动）`,
    `${cmd} service install   装成登录自启（macOS launchd / Linux systemd / Windows Startup）`,
    `${cmd} version           看版本`,
    '```',
    '',
    '不等价的说法：`start` 已经把服务跑成后台进程，所以你不需要额外开终端窗口挂着。',
    '',
    '## 数据在哪',
    '',
    mac
      ? '- 会话、provider、聊天记录、记忆：`~/Library/Application Support/MultiCCStandalone/`'
      : '- 会话、provider、聊天记录、记忆：用户配置目录下的 `MultiCCStandalone/`',
    '- 日志：上面这个目录里的 `logs/`（`server.log`、`standalone.log`）',
    `- 升级时只替换程序本体（${mac ? '`MultiCC.app`' : '`Resources/`'}），数据目录不要动；\n`
    + `  \`${cmd} update\` 会自动做到这一点。`,
    '',
    '## 系统要求',
    mac
      ? `- macOS ${macosFloor} 及以上（Intel 与 Apple Silicon 均可）。`
      : '- 64 位 Linux / Windows 10 及以上。',
    '- 数据库由随包提供的 Rust 服务读写；用户无需安装 Rust、Cargo 或 SQLite。',
    '',
    '## 已知限制',
    '- 本地语音识别（sherpa-onnx）需要 macOS 15 及以上；更老系统上会自动回退到云端 ASR。',
    mac ? '- macOS 12 上的 Safari 不支持 Web Push；需要通知时请用 Chrome 打开。' : '',
    '',
    '## 端口与多实例',
    '- 服务只监听 127.0.0.1；同一个数据目录只允许一个实例，重复启动会复用已在运行的实例。',
    '',
  ].filter(line => line !== '');
  return `${lines.join('\n')}\n`;
}

function writeFileMode(file, content, mode) {
  fs.writeFileSync(file, content);
  if (mode) fs.chmodSync(file, mode);
}

function writePlatformShell({ bundleDir, resourcesDir, version, platform, logger = console }) {
  const macosFloor = MACOS_FLOOR;
  // The `multicc` command sits at the bundle root on every platform: it is the
  // documented surface (installer scripts, README, desktop shell all point here),
  // so its location must not depend on the OS.
  if (platform === 'win32') {
    writeFileMode(path.join(bundleDir, 'multicc.cmd'), windowsScript(multiccWrapperWindows()));
  } else {
    writeFileMode(path.join(bundleDir, 'multicc'), multiccWrapper({ platform }), 0o755);
  }
  if (platform === 'darwin') {
    const appDir = path.join(bundleDir, 'MultiCC.app');
    const contents = path.join(appDir, 'Contents');
    const macosDir = path.join(contents, 'MacOS');
    fs.mkdirSync(macosDir, { recursive: true });
    if (resourcesDir !== path.join(contents, 'Resources')) {
      throw new Error('macOS bundle resources must live at MultiCC.app/Contents/Resources');
    }
    writeFileMode(path.join(contents, 'Info.plist'), macosInfoPlist({ version, resourcesName: 'Resources' }));
    writeFileMode(path.join(contents, 'PkgInfo'), 'APPL????');
    writeFileMode(path.join(macosDir, 'MultiCC'), macosLauncherScript(), 0o755);
    writeFileMode(path.join(bundleDir, '启动 MultiCC.command'),
      macosCommandScript({ subcommand: 'start' }), 0o755);
    writeFileMode(path.join(bundleDir, '停止 MultiCC.command'),
      macosCommandScript({ subcommand: 'stop' }), 0o755);
    writeFileMode(path.join(bundleDir, '查看状态 MultiCC.command'),
      macosCommandScript({ subcommand: 'status' }), 0o755);
  } else if (platform === 'linux') {
    writeFileMode(path.join(bundleDir, 'start-multicc.sh'),
      posixScript({ subcommand: 'start' }), 0o755);
    writeFileMode(path.join(bundleDir, 'stop-multicc.sh'),
      posixScript({ subcommand: 'stop' }), 0o755);
    writeFileMode(path.join(bundleDir, 'status-multicc.sh'),
      posixScript({ subcommand: 'status' }), 0o755);
  } else {
    writeFileMode(path.join(bundleDir, 'Start-MultiCC.cmd'),
      windowsScript(windowsCommandScript({ subcommand: 'start' })));
    writeFileMode(path.join(bundleDir, 'Stop-MultiCC.cmd'),
      windowsScript(windowsCommandScript({ subcommand: 'stop' })));
    writeFileMode(path.join(bundleDir, 'Status-MultiCC.cmd'),
      windowsScript(windowsCommandScript({ subcommand: 'status' })));
  }
  writeFileMode(path.join(bundleDir, platform === 'darwin' ? BUNDLE_README : 'README.txt'),
    bundleReadme({ version, platform, macosFloor }));
  logger.log(`[standalone-bundle] ${platform} wrappers written`);
}

function prebuildMacosAgent({ serverDir, logger = console, hostPlatform = process.platform }) {
  if (hostPlatform !== 'darwin') {
    logger.log('[standalone-bundle] macOS agent prebuild skipped: needs a macOS build host');
    return { skipped: true };
  }
  const agentDir = path.join(serverDir, 'scripts', 'macos-agent');
  const outDir = path.join(agentDir, 'prebuilt');
  fs.mkdirSync(outDir, { recursive: true });
  // Staging directories can be reused by local builds. An unsigned build must
  // never ship a stale Agent from a previous signed build.
  const app = path.join(outDir, 'MultiCC Agent.app');
  const signatureMarker = path.join(outDir, 'release-signature-required');
  fs.rmSync(app, { recursive: true, force: true });
  fs.rmSync(signatureMarker, { force: true });
  const identity = process.env.MULTICC_AGENT_RELEASE_IDENTITY;
  if (!identity && process.env.MULTICC_AGENT_REQUIRE_RELEASE_SIGNATURE === '1') {
    throw new Error('macOS Agent release signing identity is required');
  }
  if (identity && !/^[A-F0-9]{40}$/.test(identity)) throw new Error('invalid Agent signing identity fingerprint');
  const binary = path.join(outDir, 'MultiCCAgent');
  const hash = crypto.createHash('sha256');
  for (const file of ['MultiCCAgent.swift', 'LidBrightnessBridge.h', 'LidBrightnessBridge.m', 'MultiCCAgentH264.swift', 'AgentPermissions.swift', 'MultiCCAgentRemoteInput.swift', 'MultiCCAgentVision.swift'])
    hash.update(fs.readFileSync(path.join(agentDir, file)));
  const sum = hash.digest('hex');
  const requirement = 'identifier "com.multicc.agent" and anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] exists and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and certificate leaf[subject.OU] = "ZLU7927WFP"';
  const cacheDir = process.env.MULTICC_PREBUILT_MACOS_AGENT_DIR
    ? path.resolve(process.env.MULTICC_PREBUILT_MACOS_AGENT_DIR)
    : null;
  if (cacheDir) {
    const cachedBin = path.join(cacheDir, 'MultiCCAgent');
    const cachedSum = path.join(cacheDir, 'source.sha256');
    const cachedApp = path.join(cacheDir, 'MultiCC Agent.app');
    const cachedMarker = path.join(cacheDir, 'release-signature-required');
    const sumMatches = fs.existsSync(cachedBin) && fs.existsSync(cachedSum)
      && fs.readFileSync(cachedSum, 'utf8').trim() === sum;
    if (sumMatches) {
      if (!identity) {
        fs.copyFileSync(cachedBin, binary);
        fs.chmodSync(binary, 0o755);
        fs.writeFileSync(path.join(outDir, 'source.sha256'), `${sum}\n`);
        logger.log(`[standalone-bundle] reused prebuilt macOS agent (universal, source ${sum.slice(0, 12)})`);
        return { skipped: false, reused: true, binary, sum };
      }
      const cachedResources = path.join(cachedApp, 'Contents', 'Resources');
      const cachedAppSum = path.join(cachedResources, 'source.sha256');
      const cachedSigner = path.join(cachedResources, 'signer');
      if (fs.existsSync(cachedApp) && fs.existsSync(cachedMarker)
        && fs.existsSync(cachedAppSum) && fs.readFileSync(cachedAppSum, 'utf8').trim() === sum
        && fs.existsSync(cachedSigner) && fs.readFileSync(cachedSigner, 'utf8').trim() === identity) {
        const verified = spawnSync('/usr/bin/codesign', ['--verify', '--strict', `-R=${requirement}`, cachedApp], { stdio: 'inherit' });
        if (verified.status === 0) {
          fs.copyFileSync(cachedBin, binary);
          fs.chmodSync(binary, 0o755);
          fs.writeFileSync(path.join(outDir, 'source.sha256'), `${sum}\n`);
          fs.cpSync(cachedApp, app, { recursive: true, verbatimSymlinks: true });
          fs.writeFileSync(signatureMarker, '1\n');
          logger.log(`[standalone-bundle] reused signed complete macOS Agent.app (source ${sum.slice(0, 12)})`);
          return { skipped: false, reused: true, binary, sum };
        }
      }
    }
  }
  const built = spawnSync('/bin/sh',
    [path.join(agentDir, 'build.sh'), binary, 'arm64', 'x86_64'], { stdio: 'inherit' });
  if (built.status !== 0) throw new Error(`macOS agent prebuild failed (exit ${built.status}); pass --no-agent to ship without it`);
  fs.writeFileSync(path.join(outDir, 'source.sha256'), `${sum}\n`);
  if (identity) {
    const contents = path.join(app, 'Contents');
    const resources = path.join(contents, 'Resources');
    const executable = path.join(contents, 'MacOS', 'MultiCCAgent');
    fs.rmSync(app, { recursive: true, force: true });
    fs.mkdirSync(path.dirname(executable), { recursive: true });
    fs.mkdirSync(resources, { recursive: true });
    fs.copyFileSync(binary, executable);
    fs.chmodSync(executable, 0o755);
    fs.copyFileSync(path.join(agentDir, 'AgentIcon.icns'), path.join(resources, 'AgentIcon.icns'));
    fs.writeFileSync(path.join(resources, 'source.sha256'), `${sum}\n`);
    fs.writeFileSync(path.join(resources, 'signer'), `${identity}\n`);
    fs.writeFileSync(path.join(contents, 'Info.plist'), `<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>com.multicc.agent</string>
<key>CFBundleName</key><string>MultiCC Agent</string>
<key>CFBundleExecutable</key><string>MultiCCAgent</string>
<key>CFBundleIconFile</key><string>AgentIcon.icns</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>1</string>
<key>LSUIElement</key><true/>
<key>LSMinimumSystemVersion</key><string>11.0</string>
</dict></plist>\n`);
    const sign = spawnSync('/usr/bin/codesign', ['--force', '--sign', identity, '--identifier', 'com.multicc.agent',
      '--options', 'runtime', '--timestamp', app], { stdio: 'inherit' });
    if (sign.status !== 0) throw new Error('macOS Agent signing failed');
    const verify = spawnSync('/usr/bin/codesign', ['--verify', '--strict', `-R=${requirement}`, app], { stdio: 'inherit' });
    if (verify.status !== 0) throw new Error('macOS Agent signature or release identity is invalid');
    fs.writeFileSync(signatureMarker, '1\n');
    logger.log('[standalone-bundle] signed complete macOS Agent.app');
  }
  if (cacheDir) {
    fs.mkdirSync(cacheDir, { recursive: true });
    fs.rmSync(path.join(cacheDir, 'MultiCC Agent.app'), { recursive: true, force: true });
    fs.rmSync(path.join(cacheDir, 'release-signature-required'), { force: true });
    fs.copyFileSync(binary, path.join(cacheDir, 'MultiCCAgent'));
    fs.chmodSync(path.join(cacheDir, 'MultiCCAgent'), 0o755);
    fs.writeFileSync(path.join(cacheDir, 'source.sha256'), `${sum}\n`);
    if (identity) {
      fs.cpSync(app, path.join(cacheDir, 'MultiCC Agent.app'), { recursive: true, verbatimSymlinks: true });
      fs.writeFileSync(path.join(cacheDir, 'release-signature-required'), '1\n');
    }
  }
  logger.log(`[standalone-bundle] macOS agent prebuilt (universal, source ${sum.slice(0, 12)})`);
  return { skipped: false, binary, sum };
}

// The Resources tree a MultiCC install is made of — server + production deps, a
// pinned Node runtime, the launcher, and (in the caller) the manifest. Two
// shipped forms wrap the very same tree: the standalone package adds a bundle
// root (wrappers + archive, see writePlatformShell/archiveBundle) and the
// Electron desktop app adds a shell. Staging lives here, once, so the two can
// never drift into "the dmg runs a different server than the tarball".
// The plugins this package ships, so an upgrade can tell them from ones someone
// installed by hand next to them (standalone-cli.js carryUserPlugins).
function bundledPlugins(resourcesDir) {
  const dir = path.join(resourcesDir, 'app-server', 'plugins');
  if (!fs.existsSync(dir)) return [];
  return fs.readdirSync(dir, { withFileTypes: true })
    .filter(entry => entry.isDirectory() && fs.existsSync(path.join(dir, entry.name, 'plugin.json')))
    .map(entry => entry.name)
    .sort();
}

function writeManifest({ resourcesDir, version, platform, arch, nodeVersion, nodeRuntime, install, backend }) {
  const manifest = {
    name: 'multicc-standalone',
    version,
    platform,
    arch,
    nodeVersion,
    nodeRuntime,
    backend,
    productionDependencies: install,
    builtAt: new Date().toISOString(),
    macosMinimum: platform === 'darwin' ? MACOS_FLOOR : null,
    builtinPlugins: bundledPlugins(resourcesDir),
  };
  fs.writeFileSync(path.join(resourcesDir, 'bundle-manifest.json'), `${JSON.stringify(manifest, null, 2)}\n`);
  return manifest;
}

function archiveBundle({ bundleDir, outDir, name, platform = process.platform, logger = console }) {
  // Windows gets a zip: that is what Explorer, PowerShell and every download
  // page expect, and it needs no extra tooling on the way in (scripts/
  // zip-archive.js writes it from Node, so a cross-arch Windows build behaves
  // the same on a macOS, Linux or Windows runner).
  const zip = platform === 'win32';
  const archive = path.join(outDir, `${name}${zip ? '.zip' : '.tar.gz'}`);
  if (zip) {
    createZipArchive({ rootDir: bundleDir, out: archive, logger });
  } else {
    fs.rmSync(archive, { force: true });
    const res = spawnSync('tar', ['-czf', archive, '-C', outDir, path.basename(bundleDir)], {
      stdio: 'inherit',
      env: { ...process.env, COPYFILE_DISABLE: '1' },
    });
    if (res.status !== 0) {
      throw new Error(res.status === null
        ? `tar never completed (${res.error ? res.error.code || res.error.message : 'unknown error'})`
        : `tar failed with status ${res.status}`);
    }
  }
  const digest = sha256File(archive);
  fs.writeFileSync(`${archive}.sha256`, `${digest}  ${path.basename(archive)}\n`);
  const bytes = fs.statSync(archive).size;
  logger.log(`[standalone-bundle] archive ${path.basename(archive)} (${(bytes / 1048576).toFixed(1)} MB)`);
  return { archive, sha256: digest, bytes };
}

async function buildStandaloneBundle(args, { logger = console } = {}) {
  const repoRoot = path.resolve(args.repoRoot || path.join(__dirname, '..'));
  const outDir = path.resolve(args.out || path.join(repoRoot, 'dist-standalone'));
  const rootPkg = JSON.parse(fs.readFileSync(path.join(repoRoot, 'package.json'), 'utf8'));
  const version = rootPkg.version;
  const name = bundleName(version, args.platform, args.arch);
  const bundleDir = path.join(outDir, name);
  const resourcesDir = args.platform === 'darwin'
    ? path.join(bundleDir, 'MultiCC.app', 'Contents', 'Resources')
    : path.join(bundleDir, 'Resources');
  logger.log(`[standalone-bundle] building ${name} -> ${bundleDir}`);
  fs.rmSync(bundleDir, { recursive: true, force: true });
  const staged = nativeResources({
    repoRoot, resourcesDir, platform: args.platform, arch: args.arch, logger,
  });
  if (args.platform === 'darwin' && args.agent !== false) {
    prebuildMacosAgent({ serverDir: staged.out, logger });
  }
  writePlatformShell({ bundleDir, resourcesDir, version, platform: args.platform, logger });
  if (args.platform === 'darwin' && process.platform === 'darwin') {
    const plist = path.join(bundleDir, 'MultiCC.app', 'Contents', 'Info.plist');
    const lint = spawnSync('plutil', ['-lint', plist], { encoding: 'utf8' });
    if (lint.error || lint.status !== 0) {
      throw new Error(`standalone Info.plist failed validation: ${lint.error?.message || lint.stdout || lint.stderr}`);
    }
  }
  const manifest = writeManifest({
    resourcesDir, version, platform: args.platform, arch: args.arch,
    backend: 'rust', nodeRuntime: 'none', install: false,
  });
  verifyNativeResources({
    resourcesDir, platform: args.platform, arch: args.arch,
    execute: args.verify !== false && process.platform === args.platform && process.arch === args.arch,
  });

  let archive = null;
  if (args.archive) {
    archive = archiveBundle({ bundleDir, outDir, name, platform: args.platform, logger });
  }
  logger.log(`[standalone-bundle] done: ${bundleDir}`);
  return { bundleDir, outDir, name, version, manifest, archive, staged };
}

function usage() {
  console.log(`usage: standalone-bundle.js [--platform darwin|linux|win32] [--arch x64|arm64]
                            [--out <dir>] [--no-verify] [--no-archive] [--no-agent] [--repo-root <dir>]
Build target executables first with build-rust-kernels.js --distribution.`);
}

async function main(argv = process.argv.slice(2)) {
  const args = parseArgs(argv);
  if (args.help) { usage(); return 0; }
  await buildStandaloneBundle(args);
  return 0;
}

if (require.main === module) {
  main().then(code => { if (code) process.exit(code); }).catch(error => {
    console.error(`[standalone-bundle] ${error && error.message}`);
    process.exit(1);
  });
}

module.exports = {
  BUNDLE_README,
  MACOS_FLOOR,
  SUPPORTED_ARCHES,
  SUPPORTED_PLATFORMS,
  archiveBundle,
  bundledPlugins,
  buildStandaloneBundle,
  bundleName,
  bundleReadme,
  macosCommandScript,
  macosInfoPlist,
  macosLauncherScript,
  prebuildMacosAgent,
  multiccWrapper,
  multiccWrapperWindows,
  parseArgs,
  posixScript,
  sha256File,
  windowsCommandScript,
  windowsScript,
  writeManifest,
  writePlatformShell,
};

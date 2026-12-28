'use strict';
// 内置插件平台二进制：scripts/build-plugin-binaries.js（编译 + 第三方内核）与
// scripts/stage-plugin-binaries.js（打包只留目标平台）。离线：不调 cargo、不联网。
const test = require('node:test');
const assert = require('node:assert/strict');
const crypto = require('node:crypto');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const zlib = require('node:zlib');
const { spawnSync } = require('node:child_process');

const ROOT = path.resolve(__dirname, '..');
const build = require('../scripts/build-plugin-binaries');
const kernels = require('../scripts/build-rust-kernels');
const { stagePluginBinaries } = require('../scripts/stage-plugin-binaries');
const { SUPPORTED_ARCHES, SUPPORTED_PLATFORMS } = require('../scripts/standalone-bundle');

// 64 字节就够 native-arch 认出格式与架构。
function fakeElf(machine) {
  const buffer = Buffer.alloc(64);
  buffer.set([0x7f, 0x45, 0x4c, 0x46, 2, 1], 0);
  buffer.writeUInt16LE(machine, 18);
  return buffer;
}
const ELF_X64 = fakeElf(0x3e);
const ELF_ARM64 = fakeElf(0xb7);

function fixtureRepo() {
  const repo = fs.mkdtempSync(path.join(os.tmpdir(), 'mcc-plugin-bins-'));
  const dir = path.join(repo, 'plugins', 'demo');
  fs.mkdirSync(path.join(dir, 'bin', 'darwin-arm64'), { recursive: true });
  fs.mkdirSync(path.join(dir, 'bin', 'linux-x64'), { recursive: true });
  fs.mkdirSync(path.join(dir, 'target', 'release'), { recursive: true });
  fs.writeFileSync(path.join(dir, 'Cargo.toml'), '[package]\nname = "demo"\n');
  fs.writeFileSync(path.join(dir, 'plugin.json'), JSON.stringify({
    id: 'demo', commands: ['a'], engine: { type: 'command', binary: 'bin/demo', binaryPlatformDir: 'bin' },
  }));
  fs.writeFileSync(path.join(dir, 'bin', 'darwin-arm64', 'demo'), 'mach-o');
  fs.writeFileSync(path.join(dir, 'bin', 'linux-x64', 'demo'), ELF_X64);
  fs.writeFileSync(path.join(dir, 'target', 'release', 'demo'), 'cache');
  // 不带 Cargo.toml 的插件（如 bridges）不归编译脚本管。
  fs.mkdirSync(path.join(repo, 'plugins', 'scripted'), { recursive: true });
  fs.writeFileSync(path.join(repo, 'plugins', 'scripted', 'plugin.json'), JSON.stringify({
    id: 'scripted', commands: ['a'], engine: { type: 'command', binary: 'run.sh', binaryPlatformDir: 'bin' },
  }));
  return repo;
}

function copyPlugins(repo) {
  const out = fs.mkdtempSync(path.join(os.tmpdir(), 'mcc-plugin-stage-'));
  fs.cpSync(path.join(repo, 'plugins'), path.join(out, 'plugins'), { recursive: true });
  return out;
}

test('Linux 一律 musl 静态链接，交叉到 Linux 走 zigbuild', () => {
  assert.equal(build.targetFor('linux', 'x64'), 'x86_64-unknown-linux-musl');
  assert.equal(build.targetFor('linux', 'arm64'), 'aarch64-unknown-linux-musl');
  assert.throws(() => build.targetFor('freebsd', 'x64'), /不支持/);
  assert.deepEqual(build.cargoCommand({ target: 'x86_64-unknown-linux-musl', host: 'x86_64-unknown-linux-gnu' }), ['zigbuild']);
  assert.deepEqual(build.cargoCommand({ target: 'x86_64-unknown-linux-musl', host: 'x86_64-unknown-linux-musl' }), ['build']);
  assert.deepEqual(build.cargoCommand({ target: 'x86_64-apple-darwin', host: 'aarch64-apple-darwin' }), ['build']);
  assert.equal(build.binaryFileName('bin/demo', 'win32'), 'demo.exe');
  assert.equal(build.binaryFileName('bin/demo', 'linux'), 'demo');
});

test('发版矩阵里的每个平台都有构建目标和 meow 内核', () => {
  const plugin = build.compiledPlugins(ROOT).find(item => item.id === 'chrome-proxy-launcher');
  assert.ok(plugin, '仓库里应能找到需要编译的 chrome-proxy-launcher');
  const [meow] = build.readBundledAssets(plugin);
  assert.equal(meow.name, 'meow');
  for (const platform of SUPPORTED_PLATFORMS) {
    for (const arch of SUPPORTED_ARCHES) {
      if (platform === 'win32' && arch === 'arm64') continue;
      const key = `${platform}-${arch}`;
      assert.ok(build.TARGETS[key], `${key} 缺少 Rust 目标`);
      const spec = meow.targets[key];
      assert.ok(spec, `${key} 缺少 meow 下载项`);
      assert.match(spec.sha256, /^[0-9a-f]{64}$/);
      assert.match(spec.url, /^https:\/\/github\.com\/meow-rs\/meow-rs\/releases\/download\/v0\.26\.1\//);
      assert.equal(spec.output, platform === 'win32' ? 'meow.exe.gz' : 'meow.gz');
    }
  }
});

test('plugin Cargo builds discover the enclosing repository CPU policy', async t => {
  const repo = fixtureRepo();
  t.after(() => fs.rmSync(repo, { recursive: true, force: true }));
  const plugin = build.compiledPlugins(repo)[0];
  const targetDir = path.join(repo, 'cargo-target');
  const run = (command, args, options) => {
    if (command === 'rustc') return { status: 0, stdout: 'host: x86_64-unknown-linux-gnu\n' };
    if (command !== 'cargo') return { status: 1, stdout: '{"ok":false}\n' };
    assert.equal(options.cwd, plugin.dir);
    const target = args[args.indexOf('--target') + 1];
    const file = path.join(targetDir, target, 'release', 'demo');
    fs.mkdirSync(path.dirname(file), { recursive: true });
    fs.writeFileSync(file, ELF_X64);
    return { status: 0 };
  };
  const [result] = await build.buildPluginBinaries({ repoRoot: repo, platform: 'linux', arch: 'x64',
    targetDir, run, logger: { log() {} } });
  assert.ok(fs.existsSync(result.binary));
});

function kernelBuildFixture(context, {
  platform = 'linux', arch = 'x64', target = 'x86_64-unknown-linux-gnu',
  header = ELF_X64, addon = false, omit = [], fail = [],
} = {}) {
  const repo = fs.mkdtempSync(path.join(os.tmpdir(), 'mcc-kernel-bins-'));
  context.after(() => fs.rmSync(repo, { recursive: true, force: true }));
  const members = ['core', 'gateway', 'remote', 'cdpd', 'writer-launcher', 'desktop-agent'];
  if (addon) members.push('addon');
  const manifest = path.join(repo, 'native', 'Cargo.toml');
  fs.mkdirSync(path.dirname(manifest));
  fs.writeFileSync(manifest, `[workspace]\nmembers = ${JSON.stringify(members.filter(member => !omit.includes(member)))}\n`);
  fs.mkdirSync(path.join(repo, 'scripts'));
  for (const script of ['build-rust-kernels.js', 'rust-source-cache.js']) {
    fs.copyFileSync(path.join(ROOT, 'scripts', script), path.join(repo, 'scripts', script));
  }
  const targetDir = path.join(repo, 'target');
  const out = path.join(repo, 'prebuilt');
  const stageDir = path.join(out, `${platform}-${arch}`);
  const suffix = platform === 'win32' ? '.exe' : '';
  const packageBins = {
    'multicc-core': ['restart-supervisor', 'release-notes'],
    'multicc-gateway': ['multicc-gateway', 'multicc-standalone'],
    'multicc-remote': ['multicc-remote'],
    'multicc-cdpd': ['multicc-cdpd'],
    'multicc-writer-launcher': ['multicc-writer'],
    'multicc-desktop-agent': ['multicc-desktop-agent'],
    'multicc-addon': [],
  };
  const versions = {
    'multicc-remote': '1 0.1.0',
    'multicc-cdpd': `${kernels.CDPD_PROTOCOL} 0.4.1`,
    'multicc-gateway': `${kernels.GATEWAY_PROTOCOL} 0.1.0`,
    'multicc-desktop-agent': '0.1.0',
  };
  const calls = [];
  const run = (command, args, options) => {
    if (command !== 'cargo') {
      assert.equal(platform, process.platform);
      assert.equal(arch, process.arch);
      assert.deepEqual(args, ['--version']);
      const name = path.basename(command).split('.')[0];
      assert.ok(versions[name], name);
      return { status: 0, stdout: `${name} ${versions[name]}\n` };
    }
    const release = args.includes('--release');
    const prefix = ['build', '--locked', ...(release ? ['--release'] : []), '--manifest-path', manifest, '--target', target];
    assert.deepEqual(args.slice(0, prefix.length), prefix);
    assert.equal(options.cwd, repo);
    assert.equal(options.env.CARGO_TARGET_DIR, targetDir);
    const selection = args.slice(prefix.length);
    calls.push({ release, selection });
    const values = flag => selection.flatMap((arg, index) => arg === flag ? [selection[index + 1]] : []);
    const packages = values('-p');
    if (packages.some(pkg => fail.includes(pkg))) return { status: 1 };
    const availableBins = packages.flatMap(pkg => packageBins[pkg]);
    const bins = values('--bin');
    const dir = path.join(targetDir, target, release ? 'release' : 'debug');
    fs.mkdirSync(dir, { recursive: true });
    for (const bin of bins.length ? bins : availableBins) {
      assert.ok(availableBins.includes(bin), bin);
      fs.writeFileSync(path.join(dir, bin + suffix), header);
    }
    if (packages.includes('multicc-addon') && !bins.length) {
      fs.writeFileSync(path.join(dir, 'libmulticc_addon.so'), header);
    }
    return { status: 0 };
  };
  return {
    calls, stageDir,
    staged: () => fs.readdirSync(stageDir).filter(file => !file.endsWith('.source.json')).sort(),
    build: (args = [], env = { MULTICC_REQUIRE_RUST_BUNDLE: '1' }) => kernels.build({
      ...kernels.parseArgs(args, env), repoRoot: repo, platform, arch, targetDir, out, run,
      probe: file => file.endsWith('.tmp.node'), logger: { log() {}, error() {} },
    }),
  };
}

const KERNEL_PACKAGE_ARGS = ['-p', 'multicc-remote', '-p', 'multicc-cdpd', '-p', 'multicc-gateway', '-p', 'multicc-core'];
const KERNEL_BIN_ARGS = ['--bin', 'multicc-remote', '--bin', 'multicc-cdpd', '--bin', 'multicc-gateway', '--bin', 'restart-supervisor'];
const KERNEL_BINS = ['multicc-cdpd', 'multicc-gateway', 'multicc-remote', 'restart-supervisor'];

test('严格 Rust-only CI 构建只调用一次 Cargo，投放前门和伴随进程', context => {
  const fixture = kernelBuildFixture(context);
  assert.equal(fixture.build().addon, null);
  assert.deepEqual(fixture.calls, [{ release: true, selection: [...KERNEL_PACKAGE_ARGS, ...KERNEL_BIN_ARGS] }]);
  assert.deepEqual(fixture.staged(), KERNEL_BINS);
  for (const bin of KERNEL_BINS) assert.ok(fs.existsSync(path.join(fixture.stageDir, bin + '.source.json')));
});

test('严格 Windows dev 构建在同一次 Cargo 调用中加入 desktop agent', context => {
  const header = Buffer.alloc(72);
  header.write('MZ');
  header.writeUInt32LE(0x40, 0x3c);
  header.write('PE\0\0', 0x40);
  header.writeUInt16LE(0xaa64, 0x44);
  const fixture = kernelBuildFixture(context, { platform: 'win32', arch: 'arm64', target: 'aarch64-pc-windows-msvc', header });
  fixture.build(['--profile', 'dev']);
  assert.deepEqual(fixture.calls, [{ release: false, selection: [
    ...KERNEL_PACKAGE_ARGS, '-p', 'multicc-desktop-agent', ...KERNEL_BIN_ARGS, '--bin', 'multicc-desktop-agent',
  ] }]);
  const bins = [...KERNEL_BINS, 'multicc-desktop-agent'].sort();
  assert.deepEqual(fixture.staged(), bins.map(bin => bin + '.exe'));
});

test('发版继续一次选中 standalone 和 writer，即使 workspace 有旧 addon', context => {
  const header = Buffer.alloc(8);
  header.writeUInt32LE(0xfeedfacf);
  header.writeUInt32LE(0x01000007, 4);
  const fixture = kernelBuildFixture(context, { platform: 'darwin', target: 'x86_64-apple-darwin', header, addon: true });
  fixture.build(['--distribution'], {});
  assert.deepEqual(fixture.calls, [{ release: true, selection: [
    ...KERNEL_PACKAGE_ARGS, '-p', 'multicc-writer-launcher',
    '--bin', 'multicc-remote', '--bin', 'multicc-cdpd', '--bin', 'multicc-gateway',
    '--bin', 'multicc-standalone', '--bin', 'restart-supervisor', '--bin', 'multicc-writer',
  ] }]);
  assert.deepEqual(fixture.staged(), [...KERNEL_BINS, 'multicc-standalone', 'multicc-writer'].sort());
});

test('严格构建跳过未加入 workspace 的可选件', context => {
  const fixture = kernelBuildFixture(context, { omit: ['remote', 'cdpd'] });
  fixture.build();
  assert.deepEqual(fixture.calls, [{ release: true, selection: [
    '-p', 'multicc-gateway', '-p', 'multicc-core', '--bin', 'multicc-gateway', '--bin', 'restart-supervisor',
  ] }]);
  assert.deepEqual(fixture.staged(), ['multicc-gateway', 'restart-supervisor']);
});

test('严格批量 Cargo 失败时直接报错，独立源码构建允许可选件失败', async context => {
  await context.test('严格构建', subtest => {
    const fixture = kernelBuildFixture(subtest, { fail: ['multicc-cdpd'] });
    assert.throws(() => fixture.build(), /Rust 构建失败.*multicc-cdpd/);
    assert.equal(fixture.calls.length, 1);
    assert.equal(fs.existsSync(fixture.stageDir), false);
  });
  await context.test('可选源码构建', subtest => {
    const fixture = kernelBuildFixture(subtest, { fail: ['multicc-remote', 'multicc-cdpd'] });
    const result = fixture.build([], {});
    assert.ok(result.remoteError);
    assert.ok(result.cdpdError);
    assert.deepEqual(fixture.calls.map(call => call.selection), [
      ['-p', 'multicc-remote'], ['-p', 'multicc-cdpd'], ['-p', 'multicc-gateway'], ['-p', 'multicc-core'],
    ]);
    assert.deepEqual(fixture.staged(), ['multicc-gateway', 'restart-supervisor']);
  });
});

test('旧 addon 和各个 only 模式仍逐包调用 Cargo', async context => {
  await context.test('严格旧 addon 构建', subtest => {
    const fixture = kernelBuildFixture(subtest, { addon: true });
    assert.equal(fixture.build().addon, path.join(fixture.stageDir, 'multicc_core.node'));
    assert.deepEqual(fixture.calls.map(call => call.selection), [
      ['-p', 'multicc-addon'], ['-p', 'multicc-remote'], ['-p', 'multicc-cdpd'], ['-p', 'multicc-gateway'], ['-p', 'multicc-core'],
    ]);
  });
  for (const [flag, packages, bins] of [
    ['--remote-only', ['multicc-remote', 'multicc-cdpd'], ['multicc-cdpd', 'multicc-remote']],
    ['--cdpd-only', ['multicc-cdpd'], ['multicc-cdpd']],
    ['--gateway-only', ['multicc-gateway', 'multicc-core'], ['multicc-gateway', 'restart-supervisor']],
  ]) {
    await context.test(flag, subtest => {
      const fixture = kernelBuildFixture(subtest);
      fixture.build([flag]);
      assert.deepEqual(fixture.calls.map(call => call.selection), packages.map(pkg => ['-p', pkg]));
      assert.deepEqual(fixture.staged(), bins);
    });
  }
});

test('打包只留目标平台目录，删掉编译缓存', () => {
  const repo = fixtureRepo();
  const out = copyPlugins(repo);
  const logs = [];
  const staged = stagePluginBinaries({ repoRoot: repo, out, require: true,
    npmEnv: { npm_config_platform: 'linux', npm_config_arch: 'x64' }, logger: { log: line => logs.push(line) } });
  const bin = path.join(out, 'plugins', 'demo', 'bin');
  assert.deepEqual(staged, [path.join(bin, 'linux-x64', 'demo')]);
  assert.deepEqual(fs.readdirSync(bin), ['linux-x64']);
  assert.equal(fs.existsSync(path.join(out, 'plugins', 'demo', 'target')), false);
  if (process.platform !== 'win32') {
    assert.equal(fs.statSync(staged[0]).mode & 0o777, 0o755);
  }
  fs.rmSync(repo, { recursive: true, force: true });
  fs.rmSync(out, { recursive: true, force: true });
});

test('发版缺目标平台二进制直接失败，本地打包只告警且不删现有目录', () => {
  const repo = fixtureRepo();
  const out = copyPlugins(repo);
  const npmEnv = { npm_config_platform: 'linux', npm_config_arch: 'arm64' };
  assert.throws(() => stagePluginBinaries({ repoRoot: repo, out, npmEnv, require: true, logger: { log() {} } }),
    /打包缺少插件 demo 的 linux-arm64 二进制/);
  const logs = [];
  assert.deepEqual(stagePluginBinaries({ repoRoot: repo, out, npmEnv, require: false,
    logger: { log: line => logs.push(line) } }), []);
  assert.match(logs.join('\n'), /警告/);
  fs.rmSync(repo, { recursive: true, force: true });
  fs.rmSync(out, { recursive: true, force: true });
});

test('架构不对的二进制不能冒充目标平台', () => {
  const repo = fixtureRepo();
  fs.writeFileSync(path.join(repo, 'plugins', 'demo', 'bin', 'linux-x64', 'demo'), ELF_ARM64);
  const out = copyPlugins(repo);
  assert.throws(() => stagePluginBinaries({ repoRoot: repo, out, require: true,
    npmEnv: { npm_config_platform: 'linux', npm_config_arch: 'x64' }, logger: { log() {} } }), /不匹配/);
  fs.rmSync(repo, { recursive: true, force: true });
  fs.rmSync(out, { recursive: true, force: true });
});

test('第三方内核：sha256 校验、解出单文件、gzip 落到平台目录，内容相同不重写', async (t) => {
  if (spawnSync('tar', ['--version']).status !== 0) return t.skip('没有 tar');
  const repo = fixtureRepo();
  const plugin = build.compiledPlugins(repo)[0];
  const work = fs.mkdtempSync(path.join(os.tmpdir(), 'mcc-plugin-asset-src-'));
  fs.mkdirSync(path.join(work, 'meow-v1-x86_64-unknown-linux-musl'));
  fs.writeFileSync(path.join(work, 'meow-v1-x86_64-unknown-linux-musl', 'meow'), ELF_X64);
  const archiveName = 'meow-v1-x86_64-unknown-linux-musl.tar.gz';
  const tarball = path.join(work, archiveName);
  const packed = spawnSync('tar', ['-czf', archiveName, 'meow-v1-x86_64-unknown-linux-musl'],
    { cwd: work, encoding: 'utf8' });
  assert.equal(packed.status, 0, packed.stderr);
  const digest = crypto.createHash('sha256').update(fs.readFileSync(tarball)).digest('hex');
  // 预置下载缓存：测试不联网。
  const cacheDir = path.join(work, 'cache');
  fs.mkdirSync(path.join(cacheDir, digest), { recursive: true });
  fs.copyFileSync(tarball, path.join(cacheDir, digest, archiveName));
  const asset = { name: 'meow', version: '1', targets: { 'linux-x64': {
    url: `https://example.invalid/${archiveName}`, sha256: digest, member: 'meow', output: 'meow.gz' } } };
  const logger = { log() {} };

  const file = await build.stageBundledAsset(plugin, asset, { platform: 'linux', arch: 'x64', cacheDir, logger });
  assert.equal(file, path.join(repo, 'plugins', 'demo', 'bin', 'linux-x64', 'meow.gz'));
  assert.ok(zlib.gunzipSync(fs.readFileSync(file)).equals(ELF_X64));
  const before = fs.statSync(file).mtimeMs;
  await new Promise(resolve => setTimeout(resolve, 20));
  await build.stageBundledAsset(plugin, asset, { platform: 'linux', arch: 'x64', cacheDir, logger });
  assert.equal(fs.statSync(file).mtimeMs, before);

  assert.equal(await build.stageBundledAsset(plugin, asset, { platform: 'darwin', arch: 'x64', cacheDir, logger }), null);
  const bad = { ...asset, targets: { 'linux-x64': { ...asset.targets['linux-x64'], sha256: '0'.repeat(64) } } };
  const fetchArchive = async () => fs.readFileSync(tarball);
  await assert.rejects(build.stageBundledAsset(plugin, bad, { platform: 'linux', arch: 'x64', cacheDir, fetchArchive, logger }),
    /sha256 不匹配/);
  fs.rmSync(repo, { recursive: true, force: true });
  fs.rmSync(work, { recursive: true, force: true });
});

test('发版流水线每个平台都在打包前编译插件二进制', () => {
  const workflow = fs.readFileSync(path.join(ROOT, '.github/workflows/desktop-release.yml'), 'utf8');
  const calls = workflow.match(/scripts\/build-plugin-binaries\.js --platform/g) || [];
  assert.equal(calls.length, 1, '同一平台的 standalone 和桌面应共用一次插件构建');
  assert.ok(workflow.indexOf(calls[0]) < workflow.indexOf('Build standalone package'));
  assert.ok(workflow.indexOf(calls[0]) < workflow.indexOf('Stage and package desktop'));
  assert.match(workflow, /cargo-zigbuild/);
  assert.match(workflow, /校验插件二进制随包发布/);
});

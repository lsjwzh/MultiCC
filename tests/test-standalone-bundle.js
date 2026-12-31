'use strict';

// Pure-Rust standalone bundle suite (scripts/standalone-bundle.js,
// scripts/standalone-native-resources.js, scripts/native-arch.js,
// scripts/zip-archive.js, and the native multicc-standalone CLI).
//
// Offline by design: no bundle is downloaded and the network is never used.

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const os = require('os');
const net = require('net');
const path = require('path');
const { execFile, spawnSync } = require('child_process');
const { promisify } = require('node:util');

const ROOT = path.resolve(__dirname, '..');
const FIXTURE = path.join(ROOT, 'tests', 'fixtures', 'desktop-fixture-server.js');
const bundleScript = require(path.join(ROOT, 'scripts', 'standalone-bundle.js'));
const nativeArch = require(path.join(ROOT, 'scripts', 'native-arch.js'));

function tmpdir(prefix) {
  return fs.mkdtempSync(path.join(os.tmpdir(), prefix));
}

function reservePort() {
  return new Promise((resolve, reject) => {
    const srv = net.createServer();
    srv.listen(0, '127.0.0.1', () => {
      const port = srv.address().port;
      srv.close(() => resolve(port));
    });
    srv.on('error', reject);
  });
}

function resolveStandaloneBinary() {
  const exe = process.platform === 'win32' ? 'multicc-standalone.exe' : 'multicc-standalone';
  const candidates = [
    process.env.MULTICC_STANDALONE_BIN,
    process.env.MULTICC_RUST_PREBUILT_DIR
      && path.join(process.env.MULTICC_RUST_PREBUILT_DIR, `${process.platform}-${process.arch}`, exe),
    process.env.CARGO_TARGET_DIR && path.join(process.env.CARGO_TARGET_DIR, 'debug', exe),
    process.env.CARGO_TARGET_DIR && path.join(process.env.CARGO_TARGET_DIR, 'release', exe),
    path.join(ROOT, 'native', 'target', 'debug', exe),
    path.join(ROOT, 'native', 'target', 'release', exe),
    path.join(ROOT, 'native', 'prebuilt', `${process.platform}-${process.arch}`, exe),
  ].filter(Boolean);
  for (const file of candidates) {
    if (fs.existsSync(file)) return file;
  }
  return null;
}

test('macOS Agent upgrades retain their existing signing identity', { skip: process.platform === 'win32' }, () => {
  const script = fs.readFileSync(path.join(ROOT, 'scripts', 'install-agent.sh'), 'utf8');
  const match = script.match(/signing_identity\(\) \{[\s\S]*?\n\}\n/);
  assert.ok(match, 'installer must define signing_identity');
  assert.match(script, /INSTALLED_SIGNER="\$\(cat "\$SIGNER_STAMP"/);
  assert.match(script, /SIGNER="\$\(signing_identity\)" \|\| exit \$\?/);
  const dir = tmpdir('multicc-signing-');
  try {
    fs.writeFileSync(path.join(dir, 'security'), '#!/bin/sh\nprintf "%s\\n" "$TEST_IDENTITIES"\n', { mode: 0o755 });
    const identities = '  1) NEW "Developer ID Application: New (NEWTEAM)"\n  2) OLD "Apple Development: Old (OLDTEAM)"';
    const choose = (installed, available, explicit = '') => spawnSync('/bin/sh', ['-c', `${match[0]}\nsigning_identity`], {
      encoding: 'utf8', env: { ...process.env, PATH: `${dir}:${process.env.PATH}`, TEST_IDENTITIES: available,
        INSTALLED_SIGNER: installed, MULTICC_AGENT_SIGN_IDENTITY: explicit },
    });
    assert.equal(choose('OLD', identities).stdout.trim(), 'OLD');
    assert.equal(choose('Apple Development: Old (OLDTEAM)', identities).stdout.trim(), 'Apple Development: Old (OLDTEAM)');
    const missing = choose('OLD', '  1) NEW "Developer ID Application: New (NEWTEAM)"');
    assert.equal(missing.status, 75);
    assert.match(missing.stderr, /keeping the installed Agent/);
    assert.equal(choose('OLD', '', '-').stdout.trim(), '-');
    assert.equal(choose('-', identities).stdout.trim(), 'NEW');
    assert.equal(choose('', '').stdout.trim(), '-');
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('macOS Agent installs verified release bundles without resigning and rolls back failures',
  { skip: process.platform !== 'darwin' }, () => {
    const crypto = require('crypto');
    const dir = tmpdir('multicc-release-agent-');
    try {
      // Compile the literal privileged program without running it or requesting
      // elevation. It must not execute the unprivileged temporary helper.
      const installer = fs.readFileSync(path.join(ROOT, 'scripts', 'install-agent.sh'), 'utf8');
      const privilegedStart = installer.indexOf('on run argv\n  -- This program is literal');
      const privilegedEnd = installer.indexOf('\nAPPLESCRIPT', privilegedStart);
      assert.ok(privilegedStart >= 0 && privilegedEnd > privilegedStart);
      const privilegedSource = installer.slice(privilegedStart, privilegedEnd);
      assert.doesNotMatch(privilegedSource, /REPLACE_SCRIPT|replace-app\.sh/);
      const applescript = path.join(dir, 'replace.applescript');
      fs.writeFileSync(applescript, privilegedSource);
      const compiled = spawnSync('/usr/bin/osacompile', ['-o', path.join(dir, 'replace.scpt'), applescript], { encoding: 'utf8' });
      assert.equal(compiled.status, 0, compiled.stderr);
      const prebuilt = path.join(dir, 'prebuilt');
      const app = path.join(prebuilt, 'MultiCC Agent.app');
      const contents = path.join(app, 'Contents');
      const resources = path.join(contents, 'Resources');
      const binaryDir = path.join(contents, 'MacOS');
      const fakeBin = path.join(dir, 'bin');
      fs.mkdirSync(resources, { recursive: true });
      fs.mkdirSync(binaryDir, { recursive: true });
      fs.mkdirSync(fakeBin);
      fs.writeFileSync(path.join(contents, 'Info.plist'), '<?xml version="1.0" encoding="UTF-8"?>\n' +
        '<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">\n' +
        '<plist version="1.0"><dict><key>CFBundleIdentifier</key><string>com.multicc.agent</string></dict></plist>');
      fs.writeFileSync(path.join(binaryDir, 'MultiCCAgent'), '#!/bin/sh\nexit 0\n', { mode: 0o755 });
      const hash = crypto.createHash('sha256');
      for (const file of ['MultiCCAgent.swift', 'LidBrightnessBridge.h', 'LidBrightnessBridge.m', 'MultiCCAgentH264.swift', 'AgentPermissions.swift', 'MultiCCAgentRemoteInput.swift', 'MultiCCAgentVision.swift']) {
        hash.update(fs.readFileSync(path.join(ROOT, 'scripts', 'macos-agent', file)));
      }
      const sum = hash.digest('hex');
      fs.writeFileSync(path.join(resources, 'source.sha256'), `${sum}\n`);
      fs.writeFileSync(path.join(resources, 'signer'), `${'A'.repeat(40)}\n`);
      const log = path.join(dir, 'codesign.log');
      fs.writeFileSync(path.join(fakeBin, 'codesign'), `#!/bin/sh
printf '%s\\n' "$*" >> "$TEST_CODESIGN_LOG"
for last do :; done
if [ "\${TEST_FAIL_TARGET:-}" = "$last" ]; then exit 1; fi
if [ "\${TEST_REJECT_SOURCE:-}" = "$last" ]; then exit 1; fi
case "$*" in *--sign*) exit 91;; esac
exit 0
`, { mode: 0o755 });
      const target = path.join(dir, 'installed', 'MultiCC Agent.app');
      fs.mkdirSync(path.join(target, 'Contents', 'Resources'), { recursive: true });
      fs.writeFileSync(path.join(target, 'Contents', 'Resources', 'source.sha256'), `${sum}\n`);
      fs.writeFileSync(path.join(target, 'Contents', 'Resources', 'signer'), '-\n');
      fs.writeFileSync(path.join(target, 'old-only'), 'old app');
      const env = { ...process.env, PATH: `${fakeBin}:${process.env.PATH}`,
        MULTICC_AGENT_PREBUILT: prebuilt, MULTICC_AGENT_APP: target,
        MULTICC_AGENT_DIR: path.join(dir, 'state'), MULTICC_AGENT_LINK: path.join(dir, 'link', 'agent'),
        MULTICC_AGENT_PLIST: path.join(dir, 'launch', 'agent.plist'), MULTICC_AGENT_NO_LAUNCHCTL: '1',
        MULTICC_AGENT_SIGN_IDENTITY: '', TEST_CODESIGN_LOG: log };
      const install = (overrides = {}) => spawnSync('/bin/sh', [path.join(ROOT, 'scripts', 'install-agent.sh'), 'install'],
        { encoding: 'utf8', env: { ...env, ...overrides } });

      // Exercise Apple's actual verifier too: an intact ad-hoc bundle has no
      // Developer ID team, and modifying it after signing breaks its seal.
      const untrustedDir = path.join(dir, 'untrusted');
      const untrustedApp = path.join(untrustedDir, 'MultiCC Agent.app');
      fs.mkdirSync(untrustedDir);
      assert.equal(spawnSync('/usr/bin/ditto', [app, untrustedApp]).status, 0);
      fs.copyFileSync('/usr/bin/true', path.join(untrustedApp, 'Contents', 'MacOS', 'MultiCCAgent'));
      const signBinary = spawnSync('/usr/bin/codesign', ['--force', '--sign', '-', path.join(untrustedApp, 'Contents', 'MacOS', 'MultiCCAgent')], { encoding: 'utf8' });
      assert.equal(signBinary.status, 0, signBinary.stderr);
      const adhoc = spawnSync('/usr/bin/codesign', ['--force', '--sign', '-', untrustedApp], { encoding: 'utf8' });
      assert.equal(adhoc.status, 0, adhoc.stderr);
      const rejectUntrusted = () => install({ MULTICC_AGENT_PREBUILT: untrustedDir,
        PATH: '/usr/bin:/bin:/usr/sbin:/sbin' });
      const wrongIdentity = rejectUntrusted();
      assert.notEqual(wrongIdentity.status, 0);
      assert.match(wrongIdentity.stderr, /publisher or integrity verification/);
      fs.writeFileSync(path.join(untrustedApp, 'Contents', 'Resources', 'source.sha256'), 'tampered\n');
      const tampered = rejectUntrusted();
      assert.notEqual(tampered.status, 0);
      assert.match(tampered.stderr, /publisher or integrity verification/);
      assert.equal(fs.readFileSync(path.join(target, 'old-only'), 'utf8'), 'old app');

      // A failed publisher/integrity verification (wrong team or tampered app)
      // must fail closed, before replacing even an old ad-hoc signed copy.
      const rejected = install({ TEST_REJECT_SOURCE: app });
      assert.notEqual(rejected.status, 0);
      assert.match(rejected.stderr, /publisher or integrity verification/);
      assert.equal(fs.readFileSync(path.join(target, 'old-only'), 'utf8'), 'old app');

      fs.writeFileSync(path.join(resources, 'source.sha256'), 'wrong\n');
      const mismatch = install();
      assert.notEqual(mismatch.status, 0);
      assert.match(mismatch.stderr, /source does not match/);
      assert.equal(fs.readFileSync(path.join(target, 'old-only'), 'utf8'), 'old app');
      fs.writeFileSync(path.join(resources, 'source.sha256'), `${sum}\n`);

      const failedSwap = install({ TEST_FAIL_TARGET: target });
      assert.notEqual(failedSwap.status, 0);
      assert.equal(fs.readFileSync(path.join(target, 'old-only'), 'utf8'), 'old app', 'failed verification restores old App');
      const success = install();
      assert.equal(success.status, 0, `${success.stdout}\n${success.stderr}`);
      assert.equal(fs.existsSync(path.join(target, 'old-only')), false, 'old sealed files must not survive replacement');
      assert.equal(fs.readFileSync(path.join(target, 'Contents', 'Resources', 'source.sha256'), 'utf8'), `${sum}\n`);
      assert.equal(fs.readFileSync(path.join(target, 'Contents', 'Resources', 'signer'), 'utf8'), `${'A'.repeat(40)}\n`,
        'a release bundle replaces the same-source ad-hoc App');
      const calls = fs.readFileSync(log, 'utf8');
      assert.match(calls, /--verify --strict -R =identifier "com\.multicc\.agent".*ZLU7927WFP/);
      assert.doesNotMatch(calls, /--sign/);

      fs.writeFileSync(path.join(prebuilt, 'release-signature-required'), '1\n');
      fs.rmSync(app, { recursive: true });
      const missing = install();
      assert.notEqual(missing.status, 0);
      assert.match(missing.stderr, /pre-signed Agent, but the bundle is missing/);
      assert.equal(fs.readFileSync(path.join(target, 'Contents', 'Resources', 'signer'), 'utf8'), `${'A'.repeat(40)}\n`);
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });

test('macOS shell: app layout, plist floor and wrapper indirection', () => {
  const plist = bundleScript.macosInfoPlist({ version: '2.0.2', resourcesName: 'Resources' });
  assert.match(plist, /<key>CFBundleExecutable<\/key>\s*<string>MultiCC<\/string>/);
  assert.match(plist, /<key>CFBundleIdentifier<\/key>\s*<string>io\.github\.lsjwzh\.multicc\.standalone<\/string>/);
  assert.match(plist, /<key>LSMinimumSystemVersion<\/key>\s*<string>11\.0<\/string>/);
  assert.match(plist, /<string>2\.0\.2<\/string>/);

  const entry = bundleScript.macosLauncherScript();
  assert.match(entry, /exec "\$RESOURCES\/multicc-standalone" __app/);
  assert.doesNotMatch(entry, /runtime\/bin\/node|standalone-launcher\.js/);

  // Every double-click wrapper is a thin shell over the one documented command,
  // so a wrapper can never drift from what `multicc` itself does.
  assert.match(bundleScript.macosCommandScript({ subcommand: 'start' }), /"\$HERE\/multicc" start/,
    'the double-click wrapper must go through the multicc command');
  assert.doesNotMatch(bundleScript.posixScript({ subcommand: 'stop' }), /standalone-launcher\.js/,
    'wrappers must not call a legacy launcher behind the CLI\'s back');

  const cliWrapper = bundleScript.multiccWrapper({ platform: 'darwin' });
  assert.match(cliWrapper, /Resources\/multicc-standalone" "\$@"/);
  assert.match(cliWrapper, /MultiCC\.app\/Contents\/Resources/,
    'on macOS the command has to reach through the .app');

  if (process.platform === 'darwin') {
    const dir = tmpdir('multicc-standalone-plist-');
    const plistPath = path.join(dir, 'Info.plist');
    fs.writeFileSync(plistPath, plist);
    const lint = spawnSync('plutil', ['-lint', plistPath], { encoding: 'utf8' });
    assert.equal(lint.status, 0, `plutil rejected the generated Info.plist: ${lint.stdout}${lint.stderr}`);
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('native arch: Mach-O, ELF, PE and universal headers are read, mismatches are fatal', () => {
  const macho = Buffer.alloc(32);
  macho.writeUInt32LE(0xfeedfacf, 0);
  macho.writeUInt32LE(0x01000007, 4); // x86_64
  assert.equal(nativeArch.machoArch(macho), 'x64');
  macho.writeUInt32LE(0x0100000c, 4);
  assert.equal(nativeArch.machoArch(macho), 'arm64');
  macho.writeUInt32LE(0xbebafeca, 0);
  assert.equal(nativeArch.machoArch(macho), 'universal');

  const elf = Buffer.alloc(64);
  Buffer.from([0x7f, 0x45, 0x4c, 0x46, 0x02, 0x01]).copy(elf, 0);
  elf.writeUInt16LE(0xb7, 18);
  assert.equal(nativeArch.elfArch(elf), 'arm64');
  elf.writeUInt16LE(0x3e, 18);
  assert.equal(nativeArch.elfArch(elf), 'x64');

  const pe = Buffer.alloc(0x80);
  pe.write('MZ', 0);
  pe.writeUInt32LE(0x40, 0x3c);
  pe.writeUInt32LE(0x00004550, 0x40); // 'PE\0\0'
  pe.writeUInt16LE(0x8664, 0x44);
  assert.equal(nativeArch.peArch(pe), 'x64');
  pe.writeUInt16LE(0xaa64, 0x44);
  assert.equal(nativeArch.peArch(pe), 'arm64');
  assert.equal(nativeArch.nativeBinaryArch(__filename), 'unknown', 'plain JS must not look like a binary');
  assert.equal(nativeArch.nativeBinaryPlatform(__filename), null, 'plain JS belongs to no platform');

  const dir = tmpdir('multicc-native-arch-');
  const armDir = path.join(dir, 'node_modules', 'addon', 'build', 'Release');
  fs.mkdirSync(armDir, { recursive: true });
  const arm64Addon = Buffer.alloc(32);
  arm64Addon.writeUInt32LE(0xfeedfacf, 0);
  arm64Addon.writeUInt32LE(0x0100000c, 4);
  assert.equal(nativeArch.machoArch(arm64Addon), 'arm64');
  fs.writeFileSync(path.join(armDir, 'addon.node'), arm64Addon);
  fs.mkdirSync(path.join(dir, 'node_modules', 'addon', 'src'), { recursive: true });
  fs.writeFileSync(path.join(dir, 'node_modules', 'addon', 'src', 'ignored.node'), arm64Addon);
  const found = nativeArch.collectNativeBinaries(path.join(dir, 'node_modules'));
  assert.equal(found.length, 1, 'build inputs under src/ must not be counted as loadable addons');

  const silent = { log() {}, error() {} };
  assert.throws(() => nativeArch.verifyNativeArch({ root: dir, arch: 'x64', platform: 'darwin', logger: silent }),
    /expected darwin\/x64 native binaries, found: .*addon\.node \(arm64\)/);
  assert.equal(nativeArch.verifyNativeArch({ root: dir, arch: 'arm64', logger: silent }).count, 1);
  assert.throws(() => nativeArch.verifyNativeArch({ root: tmpdir('multicc-native-empty-'), arch: 'x64', logger: silent }),
    /no native binaries/);
  assert.equal(nativeArch.verifyNativeArch({ root: tmpdir('multicc-native-empty-'), arch: 'x64', logger: silent, allowNone: true }).count, 0);

  const wrongOs = tmpdir('multicc-native-wrong-os-');
  const elfDir = path.join(wrongOs, 'node_modules', 'addon', 'build', 'Release');
  fs.mkdirSync(elfDir, { recursive: true });
  const elfX64 = Buffer.alloc(64);
  Buffer.from([0x7f, 0x45, 0x4c, 0x46, 0x02, 0x01]).copy(elfX64, 0);
  elfX64.writeUInt16LE(0x3e, 18); // x86_64
  const elfAddon = path.join(elfDir, 'addon.node');
  fs.writeFileSync(elfAddon, elfX64);
  assert.equal(nativeArch.nativeBinaryPlatform(elfAddon), 'linux');
  assert.throws(() => nativeArch.verifyNativeArch({ root: wrongOs, arch: 'x64', platform: 'darwin', logger: silent }),
    /expected darwin\/x64 native binaries, found: .*addon\.node \(linux file\)/);
  assert.equal(nativeArch.verifyNativeArch({ root: wrongOs, arch: 'x64', platform: 'linux', logger: silent }).count, 1);
  fs.rmSync(dir, { recursive: true, force: true });
  fs.rmSync(wrongOs, { recursive: true, force: true });
});

test('every Windows script is written with CRLF line endings', () => {
  const win = bundleScript.windowsScript(bundleScript.multiccWrapperWindows());
  assert.ok(!/(^|[^\r])\n/.test(win), 'no bare LF may survive in a .cmd');
  assert.ok(win.includes('\r\n'), 'the .cmd must use CRLF');
  assert.ok(!win.split('\r\n').some(line => line.includes('\n')), 'CRLF only');

  const scratch = tmpdir('multicc-win-eol-');
  const bundleDir = path.join(scratch, 'bundle');
  const resourcesDir = path.join(bundleDir, 'Resources');
  fs.mkdirSync(resourcesDir, { recursive: true });
  bundleScript.writePlatformShell({
    bundleDir, resourcesDir, version: '1.0.0', platform: 'win32',
    logger: { log() {} },
  });
  for (const name of ['multicc.cmd', 'Start-MultiCC.cmd', 'Stop-MultiCC.cmd', 'Status-MultiCC.cmd']) {
    const written = fs.readFileSync(path.join(bundleDir, name), 'utf8');
    assert.ok(!/(^|[^\r])\n/.test(written), `${name} must be CRLF`);
    const command = name === 'multicc.cmd' ? '' : name.split('-')[0].toLowerCase() + ' ';
    assert.ok(written.includes(`"%~dp0Resources\\multicc-standalone.exe" ${command}%*`));
    assert.doesNotMatch(written, /^call /im, 'CALL expands percent signs in installation paths twice');
    assert.match(written, /setlocal DisableDelayedExpansion/i);
    assert.match(written, /exit \/b %errorlevel%/);
  }
  assert.match(bundleScript.multiccWrapperWindows(), /exit \/b %errorlevel%/,
    'the wrapper propagates the native launcher exit code');
  fs.rmSync(scratch, { recursive: true, force: true });
});

test('the Windows bundle is zipped by us, not by a platform-specific tool', () => {
  const { createZipArchive, collectEntries } = require(path.join(ROOT, 'scripts', 'zip-archive.js'));
  const scratch = tmpdir('multicc-zip-archive-');
  const root = path.join(scratch, 'multicc-standalone-1.0.0-win32-x64');
  fs.mkdirSync(path.join(root, 'Resources', 'empty'), { recursive: true });
  fs.writeFileSync(path.join(root, 'Resources', '使用说明.txt'), 'standalone\n');
  fs.writeFileSync(path.join(root, 'Resources', 'multicc-standalone.exe'), 'MZ');
  fs.writeFileSync(path.join(root, 'Resources', 'big.bin'), Buffer.alloc(4096, 7));

  const entries = collectEntries(root, { logger: { log() {} } });
  assert.ok(entries.some(entry => entry.name === 'Resources/使用说明.txt'));
  assert.ok(entries.some(entry => entry.name === 'Resources/empty/'), 'empty directories must survive the round trip');

  const out = path.join(scratch, 'bundle.zip');
  const result = createZipArchive({ rootDir: root, out, logger: { log() {} } });
  assert.equal(result.entries, entries.length);
  assert.ok(fs.statSync(out).size > 0);

  const probe = spawnSync('python3', ['-c', `
import json, sys, zipfile
with zipfile.ZipFile(sys.argv[1]) as z:
    assert z.testzip() is None
    data = {info.filename: (z.read(info.filename).decode('utf-8', 'ignore') if not info.is_dir() and len(z.read(info.filename)) < 128 else len(z.read(info.filename))) for info in z.infolist()}
    print(json.dumps(data, ensure_ascii=False))
`, out], { encoding: 'utf8' });
  assert.equal(probe.status, 0, probe.stderr);
  const parsed = JSON.parse(probe.stdout);
  assert.equal(parsed['multicc-standalone-1.0.0-win32-x64/Resources/使用说明.txt'], 'standalone\n');
  assert.equal(parsed['multicc-standalone-1.0.0-win32-x64/Resources/multicc-standalone.exe'], 'MZ');
  assert.equal(parsed['multicc-standalone-1.0.0-win32-x64/Resources/big.bin'], 4096);
  assert.equal(parsed['multicc-standalone-1.0.0-win32-x64/Resources/empty/'], 0);
  fs.rmSync(scratch, { recursive: true, force: true });
});

test('packaging: manifest declares pure-Rust backend and lists shipped plugins', () => {
  const scratch = tmpdir('multicc-bundle-plugins-');
  const resources = path.join(scratch, 'Resources');
  const pluginsRoot = path.join(resources, 'app-server', 'plugins');
  for (const [id, version] of [['chrome-proxy-launcher', '1.6.3'], ['b-tool', '1.0.0']]) {
    const dir = path.join(pluginsRoot, id);
    fs.mkdirSync(dir, { recursive: true });
    fs.writeFileSync(path.join(dir, 'plugin.json'), JSON.stringify({ id, version }));
  }
  fs.mkdirSync(path.join(pluginsRoot, 'bridges'), { recursive: true });
  fs.writeFileSync(path.join(pluginsRoot, 'bridges', 'x.js'), '');
  assert.deepEqual(bundleScript.bundledPlugins(resources), ['b-tool', 'chrome-proxy-launcher'], 'plugins only, not bridges/');
  assert.deepEqual(bundleScript.bundledPlugins(path.join(scratch, 'nothing')), []);

  const manifest = bundleScript.writeManifest({
    resourcesDir: resources, version: '2.26.9', platform: 'linux', arch: 'x64',
    nodeVersion: null, nodeRuntime: 'none', install: false, backend: 'rust',
  });
  assert.equal(manifest.backend, 'rust');
  assert.equal(manifest.nodeRuntime, 'none');
  assert.deepEqual(manifest.builtinPlugins, ['b-tool', 'chrome-proxy-launcher']);
  assert.match(bundleScript.bundleReadme({ version: '2.26.9', platform: 'darwin', arch: 'x64' }), /Rust 服务/);
  fs.rmSync(scratch, { recursive: true, force: true });
});

test('native multicc-standalone CLI supervises a fixture gateway, respects pinned ports, and stops cleanly', {
  skip: process.platform === 'win32',
  timeout: 60_000,
}, async t => {
  const cli = resolveStandaloneBinary();
  if (!cli) {
    t.skip('multicc-standalone binary not built in this workspace');
    return;
  }
  const scratch = tmpdir('multicc-native-cli-');
  const home = path.join(scratch, 'home');
  const resources = path.join(scratch, process.platform === 'darwin' ? 'MultiCC.app/Contents/Resources' : 'Resources');
  const target = `${process.platform}-${process.arch}`;
  const cliPath = path.join(resources, 'multicc-standalone');
  const gatewayPath = path.join(resources, 'app-server', 'native', 'prebuilt', target, 'multicc-gateway');
  fs.mkdirSync(path.dirname(gatewayPath), { recursive: true });
  fs.copyFileSync(cli, cliPath);
  fs.chmodSync(cliPath, 0o755);
  const hostCapture = path.join(scratch, 'child-host.txt');
  fs.writeFileSync(
    gatewayPath,
    `#!/bin/sh\nprintf '%s' "\${HOST-<unset>}" > ${JSON.stringify(hostCapture)}\nexec ${JSON.stringify(process.execPath)} ${JSON.stringify(FIXTURE)} "$@"\n`,
  );
  fs.chmodSync(gatewayPath, 0o755);
  fs.writeFileSync(path.join(resources, 'app-server', 'multicc-release.json'), '{"version":"9.9.9"}\n');
  bundleScript.writeManifest({
    resourcesDir: resources, version: '9.9.9', platform: process.platform, arch: process.arch,
    nodeVersion: null, nodeRuntime: 'none', install: false, backend: 'rust',
  });

  const env = { ...process.env, MULTICC_STANDALONE_HOME: home };
  delete env.HOST;
  delete env.MULTICC_HOST;
  const runCli = args => spawnSync(cliPath, args, { encoding: 'utf8', env });
  t.after(() => {
    runCli(['stop']);
    fs.rmSync(scratch, { recursive: true, force: true });
  });

  const port = await reservePort();
  assert.equal(runCli(['config', 'set', 'PORT', String(port)]).status, 0);
  assert.equal(runCli(['config', 'set', 'PORT_PINNED', '1']).status, 0);
  assert.equal(runCli(['config', 'set', 'ACCESS_TOKEN', 'secret123']).status, 0);
  assert.equal(runCli(['config', 'get', 'PORT']).stdout.trim(), String(port));

  // Two near-simultaneous shortcut launches must converge on the same gateway.
  const launch = () => promisify(execFile)(cliPath, ['start', '--no-open'], {
    env: { ...env, READY_DELAY_MS: '500' }, timeout: 30_000,
  });
  const launches = await Promise.all([launch(), launch()]);
  for (const { stdout } of launches) assert.ok(stdout.includes(`http://127.0.0.1:${port}`));
  assert.equal(
    fs.readFileSync(hostCapture, 'utf8'),
    '<unset>',
    'standalone supervisor must not force HOST=127.0.0.1 over network_policy',
  );
  const status = JSON.parse(runCli(['status', '--json']).stdout);
  assert.equal(status.running, true);
  assert.equal(status.url, `http://127.0.0.1:${port}`);

  const stopped = runCli(['stop']);
  assert.equal(stopped.status, 0, `${stopped.stdout}\n${stopped.stderr}`);
  const afterStop = JSON.parse(runCli(['status', '--json']).stdout);
  assert.equal(afterStop.running, false);

  // A pinned port that is already occupied must fail instead of drifting.
  const blocker = net.createServer();
  await new Promise(resolve => blocker.listen(port, '127.0.0.1', resolve));
  try {
    const blocked = runCli(['start', '--no-open']);
    assert.notEqual(blocked.status, 0, 'pinned occupied port must fail');
  } finally {
    await new Promise(resolve => blocker.close(resolve));
  }
});

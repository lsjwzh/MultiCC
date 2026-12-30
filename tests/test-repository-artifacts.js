'use strict';

const assert = require('node:assert/strict');
const childProcess = require('node:child_process');
const crypto = require('node:crypto');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const test = require('node:test');

const { evaluatePolicy, scanTrackedEntry, trackedEntries } = require('../scripts/check-repository-artifacts');
const isolatedHostEnv = require('./helpers/isolated-host-env');

function entry(path, content) {
  return { path, buffer: Buffer.isBuffer(content) ? content : Buffer.from(content || '') };
}

test('artifact policy rejects new APKs, backups, runtime state and raw audit dumps', () => {
  const files = [
    entry('release.apk', Buffer.concat([Buffer.from([0]), Buffer.alloc(1024 * 1024 + 1)])),
    entry('server.js.bak.next', 'backup'),
    entry('sessions.json', '{}'),
    entry('local-cli-sync-state.json', '{}'),
    entry('local-cli-sync-backups/20261230T000000000Z-codex/config.toml', ''),
    entry('npm-audit-new.json', '{}'),
  ];
  const result = evaluatePolicy(files, { accepted: {} });
  assert.ok(result.unexpected.some(item => item === 'tracked-apk:release.apk'));
  assert.ok(result.unexpected.some(item => item === 'large-binary:release.apk'));
  assert.ok(result.unexpected.some(item => item === 'backup:server.js.bak.next'));
  assert.ok(result.unexpected.some(item => item === 'runtime-state:sessions.json'));
  assert.ok(result.unexpected.some(item => item === 'runtime-state:local-cli-sync-state.json'));
  assert.ok(result.unexpected.some(item => item === 'runtime-state:local-cli-sync-backups/20261230T000000000Z-codex/config.toml'));
  assert.ok(result.unexpected.some(item => item === 'raw-audit-dump:npm-audit-new.json'));
});

test('artifact policy detects high-confidence credentials without logging values', () => {
  const credential = 'AKIA' + 'A'.repeat(16);
  assert.deepEqual(scanTrackedEntry('tests/fixtures/live.txt', Buffer.from(credential)), [
    'credential-content', 'sensitive-fixture',
  ]);
});

test('reviewed baseline accepts exact findings and reports stale entries', () => {
  const files = [entry('old.apk', Buffer.from([0, 1]))];
  const accepted = evaluatePolicy(files, { accepted: { 'tracked-apk': ['old.apk'] } });
  assert.deepEqual(accepted.unexpected, []);
  assert.deepEqual(accepted.stale, []);
  const stale = evaluatePolicy([], { accepted: { 'tracked-apk': ['old.apk'] } });
  assert.deepEqual(stale.stale, ['tracked-apk:old.apk']);
});

function fixtureGitEnv() {
  return { ...isolatedHostEnv(), GIT_CONFIG_NOSYSTEM: '1', GIT_CONFIG_GLOBAL: os.devNull };
}

const deletedEntryTest = 'tracked entry scan tolerates files deleted in the uncommitted worktree';
test(deletedEntryTest, () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-artifact-worktree-'));
  const git = { cwd: root, env: fixtureGitEnv() };
  try {
    childProcess.execFileSync('git', ['init', '-q'], git);
    fs.writeFileSync(path.join(root, 'keep.js'), 'module.exports = true;\n');
    fs.writeFileSync(path.join(root, 'drop.js'), 'module.exports = false;\n');
    childProcess.execFileSync('git', ['add', 'keep.js', 'drop.js'], git);
    fs.unlinkSync(path.join(root, 'drop.js'));
    assert.deepEqual(trackedEntries(root, git.env).map(entry => entry.path), ['keep.js']);
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test('artifact scan fixture preserves the external Git config and index', () => {
  const outer = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-artifact-caller-'));
  try {
    const git = { cwd: outer, env: fixtureGitEnv() };
    childProcess.execFileSync('git', ['init', '-q'], git);
    fs.writeFileSync(path.join(outer, 'staged.txt'), 'caller content\n');
    childProcess.execFileSync('git', ['add', 'staged.txt'], git);

    const gitDir = path.join(outer, '.git');
    const config = path.join(gitDir, 'config');
    const index = path.join(gitDir, 'index');
    const beforeConfig = fs.readFileSync(config);
    const beforeIndex = fs.readFileSync(index);
    const exported = path.join(outer, 'export');
    fs.mkdirSync(exported);
    // A misdirected git add can succeed when the export contains the same filenames.
    for (const name of ['keep.js', 'drop.js']) fs.writeFileSync(path.join(exported, name), 'exported copy\n');
    const result = childProcess.spawnSync(process.execPath, [
      '--test', `--test-name-pattern=^${deletedEntryTest}$`, __filename,
    ], {
      env: { ...git.env, GIT_DIR: gitDir, GIT_WORK_TREE: exported, GIT_INDEX_FILE: index },
      encoding: 'utf8',
    });
    assert.deepEqual(fs.readFileSync(config), beforeConfig, 'fixture changed the caller config');
    assert.deepEqual(fs.readFileSync(index), beforeIndex, 'fixture changed the caller index');
    assert.equal(result.status, 0, result.error?.message || result.stdout + result.stderr);
  } finally {
    fs.rmSync(outer, { recursive: true, force: true });
  }
});

// ── The APK is built, not tracked ──────────────────────────────────────────
//
// public/multicc.apk used to be a 59 MB tracked binary, which every session
// worktree checked out a private copy of (149 worktrees × 59 MB ≈ 8.6 GB of
// pure duplication). It is now a release asset (with an optional ignored local
// override), so these tests pin both halves: nothing re-tracks an APK and only
// the release workflow produces the official distribution artifact.

const REPO_ROOT = path.resolve(__dirname, '..');

function trackedPaths() {
  return childProcess.execFileSync('git', ['ls-files', '-z'], { cwd: REPO_ROOT })
    .toString('utf8').split('\0').filter(Boolean);
}

// A bundled skill is copied into ~/.agents/skills byte-for-byte, mode included,
// and only `bin/` is chmodded by the installer. An entry point the skill docs
// run directly (`MCU=<skill_dir>/scripts/mcu.sh; $MCU backend`) must therefore
// carry its executable bit in git, or every installed copy is "permission
// denied" on the user's machine.
test('bundled skill entry points the docs execute directly are tracked 100755', () => {
  const indexModes = new Map(
    childProcess.execFileSync('git', ['ls-files', '-s', '--', 'skills'], { cwd: REPO_ROOT })
      .toString('utf8').split('\n').filter(Boolean)
      .map(line => {
        const [meta, file] = line.split('\t');
        return [file, meta.split(/\s+/)[0]];
      }));
  for (const file of [
    'skills/multicc-computer-use/scripts/mcu.sh',
    'skills/multicc-computer-use/scripts/init.sh',
    'skills/multicc-artifact/bin/artifact',
    'skills/multicc-browser/bin/mbrowser',
    'skills/multicc-trigger/bin/mtrigger',
  ]) {
    assert.equal(indexModes.get(file), '100755', `${file} must be tracked executable`);
  }
  // eslint-disable-next-line no-bitwise
  assert.equal((fs.statSync(path.join(REPO_ROOT, 'skills', 'multicc-computer-use', 'scripts', 'mcu.sh'))
    .mode & 0o111) !== 0, true, 'mcu.sh must be executable on disk too');
});

test('APK and generated sidecars are untracked and ignored build artifacts', () => {
  assert.deepEqual(trackedPaths().filter(file => file.startsWith('public/multicc.apk')), []);
  for (const file of [
    'public/multicc.apk',
    'public/multicc.apk.json',
    'public/multicc.apk.sha1',
    'public/multicc.apk.sha256',
    'public/multicc.apk.tmp.123',
  ]) {
    const ignored = childProcess.spawnSync('git', ['check-ignore', '--no-index', '-q', file], {
      cwd: REPO_ROOT,
    });
    assert.equal(ignored.status, 0, `${file} must stay ignored after an on-demand build`);
  }
  const baseline = JSON.parse(fs.readFileSync(
    path.join(REPO_ROOT, 'governance', 'repository-artifact-baseline.json'), 'utf8'));
  // The category stays (the scanner still rejects new APKs); the exemption goes.
  assert.deepEqual(baseline.accepted['tracked-apk'], []);
  assert.equal(baseline.accepted['large-binary'].includes('public/multicc.apk'), false);
});

test('APK building is release-only and never blocks install or update', () => {
  const publish = path.join(REPO_ROOT, 'scripts', 'publish-apk.sh');
  assert.equal(fs.existsSync(publish), true, 'scripts/publish-apk.sh is the single build implementation');
  // eslint-disable-next-line no-bitwise
  assert.equal((fs.statSync(publish).mode & 0o111) !== 0, true, 'publish-apk.sh must stay executable');
  const publishSource = fs.readFileSync(publish, 'utf8');
  assert.match(publishSource, /MULTICC_RELEASE_TAG/);
  // A missing Flutter SDK must be a named, non-zero failure, never a silent
  // half-build that leaves a stale APK looking fresh.
  assert.match(publishSource, /command -v flutter/);

  const cli = fs.readFileSync(path.join(REPO_ROOT, 'multicc'), 'utf8');
  assert.doesNotMatch(cli, /^\s*apk\)\s+/m, 'the host CLI must not expose an official build action');
  assert.doesNotMatch(cli, /ensure_apk_if_possible/, 'update must never synchronously build Flutter');

  const installer = fs.readFileSync(path.join(REPO_ROOT, 'install.sh'), 'utf8');
  assert.doesNotMatch(installer, /publish-apk\.sh/, 'install must not synchronously build Flutter');
  assert.match(installer, /--no-apk[^\n]+no longer needed/, 'the removed flag remains a harmless compatibility no-op');
  assert.doesNotMatch(installer, /command -v flutter/, 'Flutter is a release-runner prerequisite');
});

function apkFixture() {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-publish-apk-'));
  fs.mkdirSync(path.join(root, 'scripts'), { recursive: true });
  fs.mkdirSync(path.join(root, 'app'), { recursive: true });
  fs.mkdirSync(path.join(root, 'public'), { recursive: true });
  fs.copyFileSync(
    path.join(REPO_ROOT, 'scripts', 'publish-apk.sh'),
    path.join(root, 'scripts', 'publish-apk.sh'),
  );
  fs.writeFileSync(path.join(root, 'app', 'pubspec.yaml'), 'name: multicc_app\nversion: 2.29.7+119\n');
  return root;
}

function fakeFlutter(root) {
  const bin = path.join(root, 'fake-bin');
  const log = path.join(root, 'flutter-calls.log');
  fs.mkdirSync(bin);
  const executable = path.join(bin, 'flutter');
  fs.writeFileSync(executable, `#!/bin/sh
printf 'call\\n' >> "$FAKE_FLUTTER_LOG"
if [ "\${FAKE_FLUTTER_FAIL:-0}" = 1 ]; then exit 7; fi
mkdir -p build/app/outputs/flutter-apk
printf 'fixture-apk' > build/app/outputs/flutter-apk/app-release.apk
`);
  fs.chmodSync(executable, 0o755);
  const apksigner = path.join(bin, 'apksigner');
  fs.writeFileSync(apksigner, `#!/bin/sh
# build-tools <=36 and >=37 print different prefixes for the same digest.
if [ "\${FAKE_SIGNER_FORMAT:-36}" = 37 ]; then
  printf 'V2 Signer: certificate SHA-256 digest: %s\n' "\${FAKE_SIGNER_SHA256}"
elif [ "\${FAKE_SIGNER_FORMAT:-36}" = none ]; then
  exit 0
else
  printf 'Signer #1 certificate SHA-256 digest: %s\n' "\${FAKE_SIGNER_SHA256}"
fi
`);
  fs.chmodSync(apksigner, 0o755);
  return { bin, log, apksigner };
}

function runPublish(root, args, env) {
  return childProcess.spawnSync('bash', [path.join(root, 'scripts', 'publish-apk.sh'), ...args], {
    cwd: root,
    encoding: 'utf8',
    env: {
      ...process.env,
      HOME: root,
      // publish-apk.sh resolves FLUTTER_BIN, then FLUTTER_ROOT, then PATH.
      // The release runner sets FLUTTER_ROOT for the real SDK before the test
      // gates run, which would make these fixtures invoke the real Flutter on
      // a pubspec-only directory ("Target file lib/main.dart not found").
      // Pin resolution to the fixture PATH: the fake flutter, or none at all.
      FLUTTER_BIN: '',
      FLUTTER_ROOT: '',
      LC_ALL: 'C',
      LANG: 'C',
      MULTICC_APK_BUILD_LOCK: path.join(root, 'apk-build.lock'),
      MULTICC_RELEASE_TAG: 'v1.5.3',
      MULTICC_RELEASE_VERSION: '1.5.3',
      MULTICC_RELEASE_COMMIT: 'a'.repeat(40),
      ...env,
    },
  });
}

test('publish-apk builds atomically, writes truthful metadata and skips only a current APK', () => {
  const root = apkFixture();
  try {
    const fake = fakeFlutter(root);
    const env = {
      FAKE_FLUTTER_LOG: fake.log,
      PATH: `${fake.bin}:/usr/bin:/bin`,
      APKSIGNER_BIN: fake.apksigner,
      FAKE_SIGNER_SHA256: 'b'.repeat(64),
      MULTICC_APK_EXPECTED_SIGNER_SHA256: 'b'.repeat(64),
      MULTICC_ANDROID_KEYSTORE_PATH: '/tmp/fixture-release.jks',
      MULTICC_ANDROID_STORE_PASSWORD: 'fixture-store-password',
      MULTICC_ANDROID_KEY_ALIAS: 'fixture-key',
      MULTICC_ANDROID_KEY_PASSWORD: 'fixture-key-password',
    };
    const first = runPublish(root, [], env);
    assert.equal(first.status, 0, first.stderr);

    const apk = path.join(root, 'public', 'multicc.apk');
    assert.equal(fs.readFileSync(apk, 'utf8'), 'fixture-apk');
    const metadata = JSON.parse(fs.readFileSync(`${apk}.json`, 'utf8'));
    assert.equal(metadata.versionName, '2.29.7');
    assert.equal(metadata.versionCode, 119);
    assert.equal(metadata.schemaVersion, 1);
    assert.equal(metadata.releaseTag, 'v1.5.3');
    assert.equal(metadata.releaseVersion, '1.5.3');
    assert.equal(metadata.gitCommit, 'a'.repeat(40));
    assert.equal(metadata.signerSha256, 'b'.repeat(64));
    assert.equal(metadata.sha256, crypto.createHash('sha256').update('fixture-apk').digest('hex'));
    assert.equal(metadata.size, Buffer.byteLength('fixture-apk'));
    assert.match(metadata.builtAt, /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z$/);
    assert.equal(fs.readFileSync(`${apk}.sha1`, 'utf8').trim(),
      crypto.createHash('sha1').update('fixture-apk').digest('hex'));
    assert.equal(fs.readFileSync(`${apk}.sha256`, 'utf8').trim(),
      crypto.createHash('sha256').update('fixture-apk').digest('hex'));

    const skipped = runPublish(root, ['--if-missing'], env);
    assert.equal(skipped.status, 0, skipped.stderr);
    assert.equal(fs.readFileSync(fake.log, 'utf8'), 'call\n');

    const reusedWithoutFlutter = runPublish(root, ['--if-missing'], { PATH: '/usr/bin:/bin' });
    assert.equal(reusedWithoutFlutter.status, 0, reusedWithoutFlutter.stderr);

    fs.rmSync(`${apk}.json`);
    const repairedMetadata = runPublish(root, ['--if-missing'], env);
    assert.equal(repairedMetadata.status, 0, repairedMetadata.stderr);
    assert.equal(fs.readFileSync(fake.log, 'utf8'), 'call\ncall\n');

    fs.writeFileSync(path.join(root, 'app', 'pubspec.yaml'), 'name: multicc_app\nversion: 2.29.8+120\n');
    const refreshedVersion = runPublish(root, ['--if-missing'], env);
    assert.equal(refreshedVersion.status, 0, refreshedVersion.stderr);
    assert.equal(fs.readFileSync(fake.log, 'utf8'), 'call\ncall\ncall\n');
    assert.equal(JSON.parse(fs.readFileSync(`${apk}.json`, 'utf8')).versionCode, 120);

    fs.writeFileSync(apk, '');
    const rebuilt = runPublish(root, ['--if-missing'], env);
    assert.equal(rebuilt.status, 0, rebuilt.stderr);
    assert.equal(fs.readFileSync(fake.log, 'utf8'), 'call\ncall\ncall\ncall\n');
    assert.equal(fs.readFileSync(apk, 'utf8'), 'fixture-apk');

    fs.writeFileSync(apk, 'known-good');
    const failed = runPublish(root, [], { ...env, FAKE_FLUTTER_FAIL: '1' });
    assert.equal(failed.status, 7);
    assert.equal(fs.readFileSync(apk, 'utf8'), 'known-good', 'a failed build must not replace the served APK');

    // build-tools 37 prints "V2 Signer:" instead of "Signer #1:"; the digest
    // parser must accept both formats (v1.6.3 release, runs 4-6).
    const v37 = runPublish(root, [], { ...env, FAKE_SIGNER_FORMAT: '37' });
    assert.equal(v37.status, 0, v37.stderr);
    assert.equal(JSON.parse(fs.readFileSync(`${apk}.json`, 'utf8')).signerSha256, 'b'.repeat(64));

    // An apksigner that exits 0 without printing a digest must fail loudly
    // instead of silently comparing an empty string against the pin.
    const unparsable = runPublish(root, [], { ...env, FAKE_SIGNER_FORMAT: 'none' });
    assert.notEqual(unparsable.status, 0);
    assert.match(unparsable.stderr, /could not parse a certificate digest/);
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test('publish-apk fails clearly and leaves no artifact when Flutter is unavailable', () => {
  const root = apkFixture();
  try {
    const result = runPublish(root, [], { PATH: '/usr/bin:/bin' });
    assert.notEqual(result.status, 0);
    assert.match(result.stderr, /Flutter SDK not found/);
    assert.equal(fs.existsSync(path.join(root, 'public', 'multicc.apk')), false);
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test('publish-apk rejects an invalid pubspec version instead of advertising unknown', () => {
  const root = apkFixture();
  try {
    fs.writeFileSync(path.join(root, 'app', 'pubspec.yaml'), 'name: multicc_app\nversion: invalid\n');
    const result = runPublish(root, [], { PATH: '/usr/bin:/bin' });
    assert.notEqual(result.status, 0);
    assert.match(result.stderr, /must declare version/);
    assert.equal(fs.existsSync(path.join(root, 'public', 'multicc.apk.json')), false);
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test('publish-apk serializes builds and recovers a stale process lock', () => {
  const root = apkFixture();
  try {
    const fake = fakeFlutter(root);
    const lock = path.join(root, 'apk-build.lock');
    const env = {
      FAKE_FLUTTER_LOG: fake.log,
      PATH: `${fake.bin}:/usr/bin:/bin`,
      APKSIGNER_BIN: fake.apksigner,
      FAKE_SIGNER_SHA256: 'b'.repeat(64),
      MULTICC_APK_EXPECTED_SIGNER_SHA256: 'b'.repeat(64),
      MULTICC_ANDROID_KEYSTORE_PATH: '/tmp/fixture-release.jks',
      MULTICC_ANDROID_STORE_PASSWORD: 'fixture-store-password',
      MULTICC_ANDROID_KEY_ALIAS: 'fixture-key',
      MULTICC_ANDROID_KEY_PASSWORD: 'fixture-key-password',
    };
    fs.writeFileSync(lock, `${process.pid}\n`);
    const blocked = runPublish(root, [], env);
    assert.equal(blocked.status, 75);
    assert.match(blocked.stderr, /already running/);
    assert.equal(fs.existsSync(path.join(root, 'public', 'multicc.apk')), false);

    fs.writeFileSync(lock, '99999999\n');
    const recovered = runPublish(root, [], env);
    assert.equal(recovered.status, 0, recovered.stderr);
    assert.equal(fs.readFileSync(path.join(root, 'public', 'multicc.apk'), 'utf8'), 'fixture-apk');
    assert.equal(fs.existsSync(lock), false, 'the owning build releases its lock');
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test('Air only downloads the local APK the host already built', () => {
  const source = fs.readFileSync(path.join(REPO_ROOT, 'public', 'air-ops.js'), 'utf8');
  assert.match(source, /get\('\/api\/apk-info'\)/);
  assert.match(source, /apk\.downloadUrl \|\| '\/multicc\.apk'/);
  assert.doesNotMatch(source, /startApkBuild|\/api\/apk-build/);
});

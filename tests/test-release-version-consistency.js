'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');
const { verifiedAttemptPath, preflightJobsPassed } = require('../scripts/release-rust-evidence');
const { buildPlan, parseArgs, RELEASE_CORE_LANES } = require('../scripts/run-test-tier');

const root = path.join(__dirname, '..');
const pkg = JSON.parse(fs.readFileSync(path.join(root, 'package.json'), 'utf8'));

function read(relative) {
  return fs.readFileSync(path.join(root, relative), 'utf8');
}

// The installer is served from the release tag it installs, so the tag in the
// documented URL is the version a user gets: no flags, nothing to keep in sync
// by hand on the command line.
function installVersions(relative) {
  const source = read(relative);
  return [...source.matchAll(/raw\.githubusercontent\.com\/lsjwzh\/MultiCC\/v(\d+\.\d+\.\d+)\/install\.sh/g)]
    .map(match => ({ url: match[1] }));
}

function windowsInstallVersions(relative) {
  const source = read(relative);
  return [...source.matchAll(/raw\.githubusercontent\.com\/lsjwzh\/MultiCC\/v(\d+\.\d+\.\d+)\/install\.ps1/g)]
    .map(match => ({ url: match[1] }));
}

// Download/install pointers in README and docs are bumped only after the Release
// is live, so during a release they legitimately still point at the previous
// patch version. Allow package.json version or the immediately preceding patch.
function prevPatch(version) {
  const match = /^(\d+)\.(\d+)\.(\d+)$/.exec(version);
  if (!match) return null;
  const patch = Number(match[3]);
  return patch > 0 ? `${match[1]}.${match[2]}.${patch - 1}` : null;
}

test('public stable install commands track package.json, deferring one patch during release', () => {
  const allowed = [pkg.version, prevPatch(pkg.version)].filter(Boolean);
  for (const relative of ['README.md', 'README.zh.md', 'docs/installation.md']) {
    const commands = installVersions(relative);
    assert.ok(commands.length > 0, `${relative} must publish a stable install command`);
    for (const command of commands) {
      assert.ok(allowed.includes(command.url), `${relative} install tag drifted (${command.url} not in ${allowed.join(', ')})`);
    }
    const windowsCommands = windowsInstallVersions(relative);
    assert.ok(windowsCommands.length > 0, `${relative} must publish a stable Windows install command`);
    for (const command of windowsCommands) {
      assert.ok(allowed.includes(command.url), `${relative} Windows install tag drifted (${command.url} not in ${allowed.join(', ')})`);
    }
  }

  const installer = read('install.sh');
  const declared = installer.match(/^INSTALLER_VERSION="([^"]+)"/m);
  assert.ok(declared, 'install.sh must declare INSTALLER_VERSION');
  assert.equal(declared[1], pkg.version, 'installer version drifted from package.json');

  const windowsInstaller = read('install.ps1');
  const windowsDeclared = windowsInstaller.match(/^\$InstallerVersion\s*=\s*'([^']+)'/m);
  assert.ok(windowsDeclared, 'install.ps1 must declare InstallerVersion');
  assert.equal(windowsDeclared[1], pkg.version, 'Windows installer version drifted from package.json');
});

test('tag releases use the manifest core tier instead of the legacy full suite', () => {
  const coreGate = pkg.scripts && pkg.scripts['test:release:core'];
  const installGate = pkg.scripts && pkg.scripts['test:install'];
  const releaseGate = pkg.scripts && pkg.scripts['test:release'];
  assert.match(String(coreGate || ''), /npm run test:tiers:check/);
  assert.match(String(coreGate || ''), /cargo build .*--bin restart-supervisor --bin multicc-gateway/);
  assert.match(String(coreGate || ''), /node scripts\/run-test-tier\.js core/);
  assert.equal(installGate, 'npm run test:release:clean-install');
  assert.equal(releaseGate, 'npm run test:release:core && npm run test:install');
  assert.doesNotMatch(String(coreGate || ''), /(?:^|&&)\s*npm test(?:\s|$)/,
    'the release gate must not fall back to the unclassified full suite');

  const manifest = JSON.parse(read('tests/test-tiers.json'));
  for (const path of [
    'tests/test-auth-client-url-hygiene.js',
    'tests/test-ws-backpressure.js',
  ]) {
    const entry = manifest.tests.find(candidate => candidate.path === path);
    assert.equal(entry?.tier, 'core', `${path} must stay in the release core tier`);
  }

  const coreWorkflow = read('.github/workflows/core-tests.yml');
  assert.match(coreWorkflow, /npm run test:release:core/);
  const release = read('.github/workflows/desktop-release.yml');
  assert.match(release, /core-tests:\s+uses: \.\/\.github\/workflows\/core-tests\.yml/);
  assert.match(release, /clean-install:\s+uses: \.\/\.github\/workflows\/clean-install\.yml/);
  assert.match(release, /needs: \[core-tests, clean-install, rust-kernels, build\]/);
});

test('core runner covers every selected path and expands declared variants', () => {
  assert.deepEqual(parseArgs(['core', '--lane', 'isolated', '--dry-run']), {
    tier: 'core', lane: 'isolated', dryRun: true,
  });
  assert.throws(() => parseArgs(['flow']), /only accepts the core tier/);
  assert.throws(() => parseArgs(['core', '--lane']), /requires a value/);

  const manifest = JSON.parse(read('tests/test-tiers.json'));
  const core = manifest.tests.filter(entry => entry.tier === 'core');
  const plan = buildPlan(manifest, { node: 'node', flutter: 'flutter', root });
  assert.ok(manifest.tests.some(entry => entry.path === 'app/test/remote_ime_controller_test.dart'
    && entry.tier === 'flow' && entry.lane === 'flutter'));
  // Pure-Rust core tier after retiring server.js, native/addon, frozen
  // node-surface-ledger, and legacy Node-backend differential/unit tests:
  // 54 entries (22 deterministic, 0 isolated, 32 Flutter), 23 planned commands.
  assert.equal(core.length, 54, 'the reviewed core set changed; re-audit the release tier');
  assert.equal(plan.entries.length, 54);
  // The employee picker and chat memory are hermetic core regressions.
  for (const path of ['tests/test-air-employee-picker.js', 'tests/test-chat-employee-memory.js']) {
    assert.ok(core.some(entry => entry.path === path && entry.lane === 'deterministic'), `${path} must stay core`);
  }
  assert.ok(plan.entries.every(entry => RELEASE_CORE_LANES.includes(entry.lane)));
  assert.equal(core.filter(entry => entry.lane === 'deterministic').length, 22);
  assert.equal(core.filter(entry => entry.lane === 'isolated').length, 0);
  assert.equal(core.filter(entry => entry.lane === 'flutter').length, 32,
    'the reviewed non-UI Flutter core set changed; re-audit it before release');

  const expectedPaths = core.flatMap(entry => Array.from(
    { length: entry.variants?.length || 1 }, () => entry.path,
  )).sort();
  const plannedPaths = plan.commands.flatMap(command => command.paths).sort();
  assert.deepEqual(plannedPaths, expectedPaths, 'the runner must neither skip nor add manifest paths');
  assert.equal(plan.commands.length, 23,
    '22 Node entries and one batched Flutter command are expected');

  const presentationSuites = new Map([
    ['tests/test-chat-history-view.js', 'other'],
    ['tests/test-chat-recovery-service.js', 'flow'],
  ]);
  for (const [testPath, tier] of presentationSuites) {
    const entry = manifest.tests.find(candidate => candidate.path === testPath);
    assert.equal(entry?.tier, tier, `${testPath} is UI/presentation coverage and must not block a release`);
  }
});


test('desktop Rust paths are initialized after runner allocation', () => {
  const workflow = read('.github/workflows/desktop-release.yml');
  const block = workflow.match(/^  build:\n[\s\S]+?(?=^  release:)/m)?.[0];
  assert.ok(block);
  const steps = block.indexOf('    steps:');
  assert.ok(steps >= 0);
  assert.doesNotMatch(block.slice(0, steps), /\$\{\{\s*runner\./,
    'runner context is unavailable in job-level env; GitHub rejects the whole workflow');
  assert.match(block.slice(steps), /MULTICC_RUST_PREBUILT_DIR=\$RUNNER_TEMP\/multicc-rust-prebuilt/);
  assert.match(block.slice(steps), /MULTICC_PREBUILT_MACOS_AGENT_DIR=\$RUNNER_TEMP\/multicc-macos-agent-prebuilt/);
  assert.match(block.slice(steps), /CARGO_TARGET_DIR=\$WORKSPACE_ROOT\/native\/target/);
  assert.match(block.slice(steps), /CARGO_BUILD_BUILD_DIR=\$WORKSPACE_ROOT\/native\/target/);
  assert.doesNotMatch(block, /workspaces:\s*["']?native\s*->\s*\$\{\{\s*runner\.temp/,
    'Swatinem/rust-cache joins target relative to workspace; an absolute runner.temp path silently breaks target caching');
});

test('release publishing extracts notes from the tagged changelog without a language gate', () => {
  const workflow = read('.github/workflows/desktop-release.yml');
  assert.doesNotMatch(workflow, /--generate-notes/);
  assert.match(workflow, /actions\/download-artifact@v4\s+with:\s+name: release-notes/);
  assert.match(workflow, /gh release create[^\n]+--notes-file "\$RUNNER_TEMP\/release-notes\.md"/);
  assert.match(workflow, /gh release edit[^\n]+--notes-file "\$RUNNER_TEMP\/release-notes\.md"/);
  assert.match(read('.github/workflows/core-tests.yml'), /--bin release-notes -- "\$GITHUB_REF_NAME" CHANGELOG\.md/);
  assert.match(read('.github/workflows/core-tests.yml'), /actions\/upload-artifact@v4[\s\S]*?name: release-notes/);
  assert.doesNotMatch(read('.github/workflows/ci.yml'), /publication-policy|ci-commits/);
});

test('CI and release workflows guard against runaway hangs and duplicate Cargo rebuilds', () => {
  const rustKernels = read('.github/workflows/rust-kernels.yml');
  assert.match(rustKernels, /parity:\s+timeout-minutes:\s+\d+/);
  assert.match(rustKernels, /node-free-runtime:\s+runs-on:\s+ubuntu-latest\s+timeout-minutes:\s+\d+/);
  assert.match(rustKernels, /测试 Rust 前门\s+timeout-minutes:\s+\d+/);
  assert.match(rustKernels, /构建并校验 Rust 二进制与插件\s+timeout-minutes:\s+\d+/);
  assert.match(rustKernels, /Swatinem\/rust-cache@v2/);
  assert.match(rustKernels, /CARGO_TARGET_DIR:\s+\$\{\{\s*github\.workspace\s*\}\}\/native\/target/);
  assert.doesNotMatch(rustKernels, /CARGO_TARGET_DIR:\s+\$\{\{\s*runner\.temp\s*\}\}\/multicc-rust-target/,
    'rust-kernels parity must share native/target instead of compiling twice in runner.temp');

  const coreTests = read('.github/workflows/core-tests.yml');
  assert.match(coreTests, /Swatinem\/rust-cache@v2/);
  assert.match(coreTests, /CARGO_TARGET_DIR:\s+\$\{\{\s*github\.workspace\s*\}\}\/native\/target/);

  const ci = read('.github/workflows/ci.yml');
  assert.match(ci, /Swatinem\/rust-cache@v2/);
  assert.match(ci, /push:\s*\n\s*branches:\s*\[main\]/);
  assert.match(ci, /concurrency:\s*\n\s*group:\s*ci-/);
  assert.match(ci, /cancel-in-progress:\s*\$\{\{\s*github\.event_name != 'workflow_dispatch'\s*\}\}/);

  const desktop = read('.github/workflows/desktop-release.yml');
  assert.match(desktop, /artifact_id:\s*'?macos-arm64'?/);
  assert.match(desktop, /artifact_id:\s*'?macos-x64'?/);
  assert.match(desktop, /Swatinem\/rust-cache@v2/);
  assert.match(desktop, /workspaces:\s+native\b/);
  assert.match(desktop, /cache-workspace-crates:\s+true/);
  assert.match(desktop, /CARGO_PROFILE_RELEASE_LTO:\s+"off"/);
  assert.match(desktop, /--config\.mac\.notarize=false/);
  assert.match(desktop, /build:[\s\S]*?timeout-minutes:\s+\d+/);
  assert.equal(desktop.match(/scripts\/build-rust-kernels\.js --distribution/g)?.length, 1);
  assert.match(desktop, /stage-rust-runtime\.sh "dist-service\/\$name" "\$MULTICC_RUST_PREBUILT_DIR\/\$PLATFORM-\$ARCH"/);
  assert.match(desktop, /release:[\s\S]*?timeout-minutes:\s+\d+/);

  assert.match(rustKernels, /taiki-e\/install-action@nextest/);
  assert.match(rustKernels, /cargo nextest run --locked --manifest-path native\/Cargo\.toml -p multicc-gateway --no-fail-fast/);
  assert.match(rustKernels, /docker\/setup-buildx-action@v3/);
  assert.match(read('.github/workflows/clean-install.yml'), /docker\/setup-buildx-action@v3/);
  assert.match(read('.github/workflows/clean-install.yml'), /MULTICC_DOCKER_CACHE_FROM:\s+type=gha,scope=clean-install/);
  assert.match(read('.github/workflows/release.yml'), /gradle\/actions\/setup-gradle@v4/);

  assert.match(desktop, /publish-apk:[\s\S]*?needs: \[release, android-apk\]/);
  assert.doesNotMatch(desktop, /gh run list|等待桌面与 standalone 发布完成/);
  assert.doesNotMatch(read('.github/workflows/release.yml'), /core-tests:|clean-install:/);
});

test('a tag can only reuse the latest successful Rust preflight for its exact commit', () => {
  const expected = { repository: 'example/MultiCC', branch: 'main', commit: 'a'.repeat(40) };
  const evidence = {
    id: 42,
    run_attempt: 2,
    path: '.github/workflows/rust-kernels.yml',
    event: 'workflow_dispatch',
    repository: { full_name: expected.repository },
    head_repository: { full_name: expected.repository },
    head_branch: expected.branch,
    head_sha: expected.commit,
    status: 'completed',
    conclusion: 'success',
  };
  assert.equal(verifiedAttemptPath(evidence, expected), '42/attempts/2');
  assert.equal(verifiedAttemptPath({ ...evidence, event: 'push' }, expected), '42/attempts/2');
  assert.equal(verifiedAttemptPath(undefined, expected), '');
  for (const wrong of [
    { id: '42\nrun_id=43' },
    { run_attempt: 0 },
    { path: '.github/workflows/ci.yml' },
    { event: 'pull_request' },
    { repository: { full_name: 'other/MultiCC' } },
    { head_repository: { full_name: 'other/MultiCC' } },
    { head_branch: 'release' },
    { head_sha: 'b'.repeat(40) },
    { status: 'in_progress' },
    { conclusion: 'failure' },
    { conclusion: 'cancelled' },
  ]) {
    assert.equal(verifiedAttemptPath({ ...evidence, ...wrong }, expected), '', JSON.stringify(wrong));
  }

  const proofStep = { name: 'Record default branch dispatch', status: 'completed', conclusion: 'success' };
  const jobState = { run_attempt: 2, status: 'completed', conclusion: 'success' };
  const jobs = [
    { ...jobState, name: 'parity (macos-15)' },
    { ...jobState, name: 'parity (ubuntu-24.04)' },
    { ...jobState, name: 'parity (windows-latest)' },
    { ...jobState, name: 'gateway-tests (macos-15, 1/1)' },
    { ...jobState, name: 'gateway-tests (ubuntu-24.04, 1/2)' },
    { ...jobState, name: 'gateway-tests (ubuntu-24.04, 2/2)' },
    { ...jobState, name: 'gateway-tests (windows-latest, 1/2)' },
    { ...jobState, name: 'gateway-tests (windows-latest, 2/2)' },
    { ...jobState, name: 'node-free-runtime', steps: [proofStep] },
  ];
  const runtimeIdx = jobs.length - 1;
  assert.equal(preflightJobsPassed(jobs, 2), true);
  assert.equal(preflightJobsPassed(jobs.slice(1), 2), false);
  assert.equal(preflightJobsPassed(jobs, 1), false);
  assert.equal(preflightJobsPassed([...jobs.slice(0, runtimeIdx), { ...jobs[runtimeIdx], steps: [] }], 2), false);
  assert.equal(preflightJobsPassed([...jobs.slice(0, runtimeIdx), {
    ...jobs[runtimeIdx], steps: [{ ...proofStep, conclusion: 'skipped' }],
  }], 2), false);
  assert.equal(preflightJobsPassed([{ ...jobs[0], conclusion: 'failure' }, ...jobs.slice(1)], 2), false);

  const desktop = read('.github/workflows/desktop-release.yml');
  assert.match(desktop, /rust-kernels:\s+uses: \.\/\.github\/workflows\/rust-kernels\.yml\s+with:\s+reuse_release_preflight: true/);
  assert.match(desktop, /needs: \[core-tests, clean-install, rust-kernels, build\]/);
  const rust = read('.github/workflows/rust-kernels.yml');
  assert.match(rust, /push:\s*\n\s+branches:\s*\[main\]\s*\n\s+paths:\s*\['package\.json',\s*'CHANGELOG\.md'\]/);
  assert.match(rust, /if: inputs\.reuse_release_preflight && github\.event_name == 'push' && startsWith\(github\.ref, 'refs\/tags\/v'\)/);
  assert.match(rust, /name: Record default branch dispatch\s+if: \(github\.event_name == 'workflow_dispatch' \|\| github\.event_name == 'push'\) && github\.ref == format\('refs\/heads\/\{0\}', github\.event\.repository\.default_branch\)/);
  for (const jobName of ['parity', 'gateway-tests', 'node-free-runtime']) {
    const job = rust.match(new RegExp(`^  ${jobName}:\\n(?:[ ]{4}[^\\n]+\\n)+`, 'm'))?.[0];
    assert.match(job, /needs: release-preflight/);
    assert.match(job, /!cancelled\(\) && \(needs\.release-preflight\.result != 'success' \|\| needs\.release-preflight\.outputs\.evidence_path == ''\)/);
  }
});

test('only the selected tag stages a release draft and the ready command depends on a green run', () => {
  const workflow = read('.github/workflows/desktop-release.yml');
  assert.match(workflow, /PREPARE_RELEASE_TAG: \$\{\{ vars\.MULTICC_PREPARE_RELEASE_TAG \}\}/);
  assert.match(workflow, /\[ "\$PREPARE_RELEASE_TAG" = "\$TAG" \] && \[ "\$draft" != true \]/);
  assert.match(workflow, /release_args=\(--verify-tag\)/);
  assert.match(workflow, /if \[ "\$PREPARE_RELEASE_TAG" = "\$TAG" \]; then release_args\+=\(--draft\); fi/);
  assert.match(workflow, /gh release create.*"\$\{release_args\[@\]\}"/);
  assert.match(workflow, /draft: \$\{\{ steps\.upload\.outputs\.draft \}\}/);
  assert.match(workflow, /确认发布草稿齐备\s+if: needs\.release\.outputs\.draft == 'true'/);
  assert.match(workflow, /gh run watch %s --exit-status --repo %s && gh release edit %s --draft=false --verify-tag --repo %s/);
});

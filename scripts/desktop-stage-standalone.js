#!/usr/bin/env node
'use strict';

// Stage the standalone Rust backend and assets for Electron extraResources.
// Both package builders use standalone-native-resources.js.
const fs = require('fs');
const path = require('path');

const {
  SUPPORTED_ARCHES,
  SUPPORTED_PLATFORMS,
  prebuildMacosAgent,
  writeManifest,
} = require('./standalone-bundle');

function parseArgs(argv) {
  const args = {
    out: null,
    repoRoot: null,
    platform: process.platform,
    arch: process.arch,
    verify: true,
    help: false,
  };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === '--out') args.out = argv[++i];
    else if (arg === '--repo-root') args.repoRoot = argv[++i];
    else if (arg === '--platform') args.platform = argv[++i];
    else if (arg === '--arch') args.arch = argv[++i];
    // Older build callers can still pass the flags used to disable Node staging.
    else if (['--no-install', '--no-runtime', '--install'].includes(arg)) continue;
    else if (arg === '--verify') args.verify = true;
    else if (arg === '--no-verify') args.verify = false;
    else if (arg === '--help' || arg === '-h') args.help = true;
    else {
      console.error(`unknown argument: ${arg}`);
      process.exit(2);
    }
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

async function stageDesktopResources(args, { logger = console } = {}) {
  const repoRoot = path.resolve(args.repoRoot || path.join(__dirname, '..'));
  const outDir = path.resolve(args.out || path.join(repoRoot, 'desktop', '.staging', 'resources'));
  const rootPkg = JSON.parse(fs.readFileSync(path.join(repoRoot, 'package.json'), 'utf8'));

  logger.log(`[desktop-stage] staging ${args.platform}/${args.arch} -> ${outDir}`);
  const { nativeResources, verifyNativeResources } = require('./standalone-native-resources');
  const staged = nativeResources({ repoRoot, resourcesDir: outDir, platform: args.platform, arch: args.arch, logger });
  if (args.platform === 'darwin') prebuildMacosAgent({ serverDir: staged.out, logger });
  const manifest = writeManifest({
    resourcesDir: outDir, version: rootPkg.version, platform: args.platform, arch: args.arch,
    backend: 'rust', nodeRuntime: 'none', install: false,
  });
  verifyNativeResources({
    resourcesDir: outDir, platform: args.platform, arch: args.arch,
    execute: args.verify && process.platform === args.platform && process.arch === args.arch,
  });
  logger.log(`[desktop-stage] done: ${outDir}`);
  return { outDir, manifest, staged };
}

function usage() {
  console.log('usage: desktop-stage-standalone.js --out <dir> [--platform darwin|linux|win32] [--arch x64|arm64] [--no-verify]');
}

async function main(argv = process.argv.slice(2)) {
  const args = parseArgs(argv);
  if (args.help) {
    usage();
    return 0;
  }
  await stageDesktopResources(args);
  return 0;
}

if (require.main === module) {
  main().then(code => { if (code) process.exit(code); }).catch(error => {
    console.error(`[desktop-stage] ${error && error.message}`);
    process.exit(1);
  });
}

module.exports = { main, parseArgs, stageDesktopResources, usage };

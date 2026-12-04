#!/usr/bin/env node
'use strict';

// Verify the packaged Resources tree after electron-builder copies it.
// Only pure-Rust native backend binaries and web assets are permitted.
const fs = require('fs');
const path = require('path');
const { verifyNativeResources } = require('./standalone-native-resources');

function verifyDesktopResources({ resourcesDir, execute = true, timeoutMs = 60_000 } = {}) {
  const resources = path.resolve(resourcesDir);
  const manifest = JSON.parse(fs.readFileSync(path.join(resources, 'bundle-manifest.json'), 'utf8'));
  if (manifest.backend !== 'rust' || manifest.nodeRuntime !== 'none') {
    throw new Error(`packaged Resources must declare backend=rust and nodeRuntime=none (got backend=${manifest.backend}, nodeRuntime=${manifest.nodeRuntime})`);
  }
  return verifyNativeResources({
    resourcesDir: resources,
    platform: manifest.platform,
    arch: manifest.arch,
    execute,
    timeoutMs,
  });
}

function main(argv = process.argv.slice(2)) {
  let resourcesDir;
  let execute = true;
  for (let i = 0; i < argv.length; i += 1) {
    if (argv[i] === '--resources') resourcesDir = argv[++i];
    else if (argv[i] === '--no-execute') execute = false;
    else throw new Error(`unknown argument: ${argv[i]}`);
  }
  if (!resourcesDir) throw new Error('usage: desktop-verify-resources.js --resources <dir> [--no-execute]');
  const result = verifyDesktopResources({ resourcesDir, execute });
  console.log(`[desktop-verify-resources] pure-Rust resources verified; binary probe ${result.executed ? 'passed' : 'skipped (cross-arch)'}`);
}

if (require.main === module) {
  try { main(); } catch (error) { console.error(`[desktop-verify-resources] ${error.message}`); process.exitCode = 1; }
}

module.exports = { verifyDesktopResources, main };

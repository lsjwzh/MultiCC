#!/usr/bin/env node
'use strict';

const fs = require('node:fs');
const { spawnSync } = require('node:child_process');

function parseVersion(raw) {
  const text = String(raw || '').trim();
  if (!/^\d+(?:\.\d+){0,2}$/.test(text)) {
    throw new Error(`invalid macOS version: ${raw}`);
  }
  const parts = text.split('.').map(Number);
  while (parts.length < 3) parts.push(0);
  return parts;
}

function compareVersions(a, b) {
  const left = parseVersion(a);
  const right = parseVersion(b);
  for (let i = 0; i < 3; i += 1) {
    if (left[i] !== right[i]) return left[i] - right[i];
  }
  return 0;
}

function parseVtoolOutput(output) {
  const entries = [];
  let currentArch = 'single';
  let currentCmd = null;
  let currentEntry = null;

  const flush = () => {
    if (currentEntry && currentEntry.minos) {
      entries.push(currentEntry);
    }
    currentEntry = null;
  };

  for (const rawLine of String(output || '').split(/\r?\n/)) {
    const archMatch = rawLine.match(/\(architecture ([^)]+)\):\s*$/);
    if (archMatch) {
      flush();
      currentArch = archMatch[1].trim();
      currentCmd = null;
      continue;
    }
    const cmdMatch = rawLine.match(/^\s*cmd\s+(\S+)/);
    if (cmdMatch) {
      flush();
      currentCmd = cmdMatch[1].trim();
      if (currentCmd === 'LC_BUILD_VERSION' || currentCmd === 'LC_VERSION_MIN_MACOSX') {
        currentEntry = { arch: currentArch, cmd: currentCmd, minos: null, sdk: null };
      }
      continue;
    }
    if (!currentEntry) continue;
    if (currentCmd === 'LC_BUILD_VERSION') {
      const minosMatch = rawLine.match(/^\s*minos\s+(\S+)/);
      if (minosMatch) currentEntry.minos = minosMatch[1].trim();
    } else if (currentCmd === 'LC_VERSION_MIN_MACOSX') {
      const verMatch = rawLine.match(/^\s*version\s+(\S+)/);
      if (verMatch) currentEntry.minos = verMatch[1].trim();
    }
    const sdkMatch = rawLine.match(/^\s*sdk\s+(\S+)/);
    if (sdkMatch) currentEntry.sdk = sdkMatch[1].trim();
  }
  flush();
  return entries;
}

function checkBinaryMinos(file, { maxVersion, run = spawnSync } = {}) {
  if (!fs.existsSync(file)) {
    throw new Error(`missing macOS binary: ${file}`);
  }
  const result = run('vtool', ['-show-build', file], { encoding: 'utf8' });
  if (result.error || result.status !== 0) {
    throw new Error(`vtool failed for ${file}: ${result.error?.message || result.stderr || result.status}`);
  }
  const entries = parseVtoolOutput(result.stdout);
  if (!entries.length) {
    throw new Error(`no LC_BUILD_VERSION/LC_VERSION_MIN_MACOSX found in ${file}`);
  }
  const violations = entries.filter(entry => compareVersions(entry.minos, maxVersion) > 0);
  return { file, entries, violations };
}

function verifyMacosMinos({ files, maxVersion, run = spawnSync, logger = console } = {}) {
  parseVersion(maxVersion);
  if (!Array.isArray(files) || !files.length) {
    throw new Error('at least one binary path is required');
  }
  const failures = [];
  const results = [];
  for (const file of files) {
    const checked = checkBinaryMinos(file, { maxVersion, run });
    results.push(checked);
    const desc = checked.entries
      .map(entry => `${entry.arch}: minos=${entry.minos}${entry.sdk ? ` (sdk=${entry.sdk})` : ''}`)
      .join(', ');
    logger.log(`[macos-minos] ${file} -> ${desc}`);
    for (const violation of checked.violations) {
      failures.push(`${file} [${violation.arch}] minos ${violation.minos} > max ${maxVersion}`);
    }
  }
  if (failures.length) {
    throw new Error(`macOS minos exceeds ${maxVersion}: ${failures.join('; ')}`);
  }
  logger.log(`[macos-minos] OK — ${files.length} binary/binaries within macOS ${maxVersion}`);
  return results;
}

function parseArgs(argv) {
  const args = { maxVersion: '11.0', files: [], help: false };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === '--max') args.maxVersion = argv[++i];
    else if (arg === '--help' || arg === '-h') args.help = true;
    else if (arg.startsWith('-')) throw new Error(`unknown argument: ${arg}`);
    else args.files.push(arg);
  }
  return args;
}

function main(argv = process.argv.slice(2)) {
  const args = parseArgs(argv);
  if (args.help || !args.files.length) {
    console.log('usage: check-macos-minos.js --max <version> <binary> [binary...]');
    return args.help ? 0 : 2;
  }
  try {
    verifyMacosMinos(args);
    return 0;
  } catch (error) {
    console.error(`[macos-minos] ${error.message}`);
    return 1;
  }
}

if (require.main === module) process.exitCode = main();

module.exports = {
  checkBinaryMinos,
  compareVersions,
  main,
  parseArgs,
  parseVersion,
  parseVtoolOutput,
  verifyMacosMinos,
};

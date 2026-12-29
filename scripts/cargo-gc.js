#!/usr/bin/env node
'use strict';

// Prunes stale Cargo build-dir artifacts (old hashed deps versions and old
// incremental sessions) without touching active builds or final binaries.
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { spawnSync } = require('node:child_process');

const HASH_SUFFIX_RE = /^(.*)-([0-9a-f]{16})(\.[^.]+)?$/;
const BUCKET_SUFFIX_RE = /^(.*)-([0-9a-z]{13})$/;
const DEFAULT_MIN_AGE_MINUTES = 10;
const DEFAULT_MAX_AGE_DAYS = 14;
const DEFAULT_KEEP_VERSIONS = 1;

function defaultBuildDir(env = process.env) {
  if (env.CARGO_BUILD_BUILD_DIR) return path.resolve(env.CARGO_BUILD_BUILD_DIR);
  const cargoHome = env.CARGO_HOME || path.join(os.homedir(), '.cargo');
  return path.join(cargoHome, 'build', 'multicc');
}

function dirSizeBytes(target) {
  let stat;
  try {
    stat = fs.lstatSync(target);
  } catch (_) {
    return 0;
  }
  if (!stat.isDirectory()) return stat.size;
  let total = 0;
  let entries;
  try {
    entries = fs.readdirSync(target, { withFileTypes: true });
  } catch (_) {
    return 0;
  }
  for (const entry of entries) {
    total += dirSizeBytes(path.join(target, entry.name));
  }
  return total;
}

function isLockHeld(lockPath) {
  if (!fs.existsSync(lockPath)) return false;
  if (process.platform === 'win32') return false;
  const probe = spawnSync('lsof', [lockPath], { encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'] });
  if (probe.error) return false;
  const lines = (probe.stdout || '').trim().split('\n').filter(Boolean);
  return lines.length > 1;
}

function safeRemove(target, { dryRun, stats }) {
  const size = dirSizeBytes(target);
  if (!dryRun) {
    fs.rmSync(target, { recursive: true, force: true });
  }
  stats.removedBytes += size;
  stats.removedCount += 1;
}

function pruneDepsDir(depsDir, { nowMs, minAgeMs, maxAgeMs, keepVersions, dryRun, stats }) {
  let entries;
  try {
    entries = fs.readdirSync(depsDir, { withFileTypes: true });
  } catch (_) {
    return;
  }
  const groups = new Map();
  for (const entry of entries) {
    const full = path.join(depsDir, entry.name);
    let stat;
    try {
      stat = fs.lstatSync(full);
    } catch (_) {
      continue;
    }
    if (stat.isDirectory()) continue;
    const ageMs = nowMs - stat.mtimeMs;
    const match = HASH_SUFFIX_RE.exec(entry.name);
    if (!match) {
      if (maxAgeMs > 0 && ageMs > maxAgeMs) {
        safeRemove(full, { dryRun, stats });
      }
      continue;
    }
    const base = match[1];
    const ext = match[3] || '';
    const key = `${base}\0${ext}`;
    if (!groups.has(key)) groups.set(key, []);
    groups.get(key).push({ full, mtimeMs: stat.mtimeMs, ageMs });
  }

  for (const items of groups.values()) {
    items.sort((a, b) => b.mtimeMs - a.mtimeMs);
    for (let i = 0; i < items.length; i += 1) {
      const item = items[i];
      if (item.ageMs < minAgeMs) continue;
      if (i >= keepVersions || (maxAgeMs > 0 && item.ageMs > maxAgeMs)) {
        safeRemove(item.full, { dryRun, stats });
      }
    }
  }
}

function pruneIncrementalBuckets(incDir, { nowMs, minAgeMs, keepBuckets, dryRun, stats }) {
  let crates;
  try {
    crates = fs.readdirSync(incDir, { withFileTypes: true });
  } catch (_) {
    return;
  }
  const groups = new Map();
  for (const crate of crates) {
    if (!crate.isDirectory()) continue;
    const match = BUCKET_SUFFIX_RE.exec(crate.name);
    if (!match) continue;
    const full = path.join(incDir, crate.name);
    let stat;
    try {
      stat = fs.lstatSync(full);
    } catch (_) {
      continue;
    }
    const key = match[1];
    if (!groups.has(key)) groups.set(key, []);
    groups.get(key).push({ full, mtimeMs: stat.mtimeMs, ageMs: nowMs - stat.mtimeMs });
  }
  for (const buckets of groups.values()) {
    buckets.sort((a, b) => b.mtimeMs - a.mtimeMs);
    for (let i = 0; i < buckets.length; i += 1) {
      const bucket = buckets[i];
      if (bucket.ageMs < minAgeMs) continue;
      if (i < keepBuckets) continue;
      let locked = false;
      let entries;
      try {
        entries = fs.readdirSync(bucket.full);
      } catch (_) {
        continue;
      }
      for (const name of entries) {
        if (name.endsWith('.lock') && isLockHeld(path.join(bucket.full, name))) {
          locked = true;
          break;
        }
      }
      if (locked) continue;
      safeRemove(bucket.full, { dryRun, stats });
    }
  }
}

function pruneIncrementalDir(incDir, { nowMs, minAgeMs, maxAgeMs, keepSessions, dryRun, stats }) {
  let crates;
  try {
    crates = fs.readdirSync(incDir, { withFileTypes: true });
  } catch (_) {
    return;
  }
  pruneIncrementalBuckets(incDir, { nowMs, minAgeMs, keepBuckets: Math.max(1, keepSessions + 1), dryRun, stats });
  for (const crate of crates) {
    if (!crate.isDirectory()) continue;
    const crateDir = path.join(incDir, crate.name);
    let entries;
    try {
      entries = fs.readdirSync(crateDir, { withFileTypes: true });
    } catch (_) {
      continue;
    }
    const sessions = [];
    for (const entry of entries) {
      if (!entry.isDirectory() || !entry.name.startsWith('s-')) continue;
      const full = path.join(crateDir, entry.name);
      let stat;
      try {
        stat = fs.lstatSync(full);
      } catch (_) {
        continue;
      }
      sessions.push({
        name: entry.name,
        full,
        lock: path.join(crateDir, `${entry.name}.lock`),
        mtimeMs: stat.mtimeMs,
        ageMs: nowMs - stat.mtimeMs,
      });
    }
    sessions.sort((a, b) => b.mtimeMs - a.mtimeMs);
    for (let i = 0; i < sessions.length; i += 1) {
      const session = sessions[i];
      if (session.ageMs < minAgeMs) continue;
      if (isLockHeld(session.lock)) continue;
      if (i >= keepSessions || (maxAgeMs > 0 && session.ageMs > maxAgeMs)) {
        safeRemove(session.full, { dryRun, stats });
        if (fs.existsSync(session.lock)) {
          safeRemove(session.lock, { dryRun, stats });
        }
      }
    }
  }
}

function findProfileDirs(root) {
  const profiles = [];
  const check = candidate => {
    if (fs.existsSync(path.join(candidate, 'deps')) || fs.existsSync(path.join(candidate, 'incremental'))) {
      profiles.push(candidate);
    }
  };
  let top;
  try {
    top = fs.readdirSync(root, { withFileTypes: true });
  } catch (_) {
    return profiles;
  }
  for (const entry of top) {
    if (!entry.isDirectory()) continue;
    const full = path.join(root, entry.name);
    check(full);
    let sub;
    try {
      sub = fs.readdirSync(full, { withFileTypes: true });
    } catch (_) {
      continue;
    }
    for (const child of sub) {
      if (child.isDirectory() && child.name !== 'deps' && child.name !== 'incremental' && child.name !== 'build') {
        check(path.join(full, child.name));
      }
    }
  }
  return profiles;
}

function pruneBuildDir(buildDir, options = {}) {
  const nowMs = options.nowMs ?? Date.now();
  const minAgeMs = (options.minAgeMinutes ?? DEFAULT_MIN_AGE_MINUTES) * 60_000;
  const maxAgeMs = (options.maxAgeDays ?? DEFAULT_MAX_AGE_DAYS) * 86_400_000;
  const keepVersions = options.keepVersions ?? DEFAULT_KEEP_VERSIONS;
  const keepSessions = options.keepSessions ?? 1;
  const maxBytes = options.maxMb > 0 ? options.maxMb * 1024 * 1024 : 0;
  const dryRun = Boolean(options.dryRun);

  const stats = {
    buildDir,
    skipped: false,
    reason: null,
    beforeBytes: 0,
    afterBytes: 0,
    removedBytes: 0,
    removedCount: 0,
  };

  if (!fs.existsSync(buildDir)) {
    stats.skipped = true;
    stats.reason = 'missing';
    return stats;
  }

  stats.beforeBytes = dirSizeBytes(buildDir);
  if (maxBytes > 0 && stats.beforeBytes <= maxBytes) {
    stats.afterBytes = stats.beforeBytes;
    stats.skipped = true;
    stats.reason = 'below-threshold';
    return stats;
  }

  for (const profileDir of findProfileDirs(buildDir)) {
    const lockPath = path.join(profileDir, '.cargo-build-lock');
    if (isLockHeld(lockPath)) {
      stats.skipped = true;
      stats.reason = 'locked';
      continue;
    }
    pruneDepsDir(path.join(profileDir, 'deps'), { nowMs, minAgeMs, maxAgeMs, keepVersions, dryRun, stats });
    pruneIncrementalDir(path.join(profileDir, 'incremental'), { nowMs, minAgeMs, maxAgeMs, keepSessions, dryRun, stats });
  }

  stats.afterBytes = dryRun ? Math.max(0, stats.beforeBytes - stats.removedBytes) : dirSizeBytes(buildDir);
  return stats;
}

function resolveMainRepoRoot(cwd) {
  const res = spawnSync('git', ['-C', cwd, 'worktree', 'list', '--porcelain', '-z'], { encoding: 'utf8' });
  if (res.status !== 0) return null;
  const first = (res.stdout || '').split('\0').find(item => item.startsWith('worktree '));
  return first ? first.slice(9) : null;
}

function pruneInactiveWorktreeTargets({ repoRoot, currentDir, dryRun }) {
  const results = [];
  const worktreesDir = path.join(repoRoot, '.multicc-worktrees');
  if (!fs.existsSync(worktreesDir)) return results;
  const currentReal = fs.realpathSync(currentDir);
  for (const entry of fs.readdirSync(worktreesDir, { withFileTypes: true })) {
    if (!entry.isDirectory()) continue;
    const wt = path.join(worktreesDir, entry.name);
    let wtReal;
    try {
      wtReal = fs.realpathSync(wt);
    } catch (_) {
      continue;
    }
    if (wtReal === currentReal) continue;
    const targets = ['native/target', 'native/target-dev']
      .map(rel => path.join(wtReal, rel))
      .filter(p => fs.existsSync(p));
    if (targets.length === 0) continue;
    const lsof = spawnSync('lsof', ['+D', wtReal], { encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'] });
    const busy = !lsof.error && (lsof.stdout || '').trim().split('\n').filter(Boolean).length > 1;
    if (busy) {
      results.push({ worktree: wtReal, skipped: true, reason: 'active-process', removedBytes: 0 });
      continue;
    }
    let removedBytes = 0;
    for (const target of targets) {
      removedBytes += dirSizeBytes(target);
      if (!dryRun) fs.rmSync(target, { recursive: true, force: true });
    }
    results.push({ worktree: wtReal, skipped: false, reason: null, removedBytes });
  }
  return results;
}

function parseArgs(argv) {
  const opts = {
    buildDir: defaultBuildDir(),
    minAgeMinutes: DEFAULT_MIN_AGE_MINUTES,
    maxAgeDays: DEFAULT_MAX_AGE_DAYS,
    keepVersions: DEFAULT_KEEP_VERSIONS,
    maxMb: 0,
    dryRun: false,
    quiet: false,
    worktrees: false,
  };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === '--dry-run') opts.dryRun = true;
    else if (arg === '--quiet') opts.quiet = true;
    else if (arg === '--worktrees') opts.worktrees = true;
    else if (arg === '--build-dir') opts.buildDir = path.resolve(argv[++i]);
    else if (arg === '--min-age-minutes') opts.minAgeMinutes = Number(argv[++i]);
    else if (arg === '--max-age-days') opts.maxAgeDays = Number(argv[++i]);
    else if (arg === '--keep-versions') opts.keepVersions = Number(argv[++i]);
    else if (arg === '--max-mb') opts.maxMb = Number(argv[++i]);
    else throw new Error(`Unknown option: ${arg}`);
  }
  return opts;
}

function formatMb(bytes) {
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

function main(argv = process.argv.slice(2)) {
  const opts = parseArgs(argv);
  const stats = pruneBuildDir(opts.buildDir, opts);
  if (!opts.quiet) {
    const prefix = opts.dryRun ? '[cargo-gc dry-run]' : '[cargo-gc]';
    if (stats.reason === 'missing' || stats.reason === 'below-threshold') {
      console.log(`${prefix} ${stats.buildDir}: skipped (${stats.reason}, ${formatMb(stats.beforeBytes)})`);
    } else {
      console.log(`${prefix} ${stats.buildDir}: ${formatMb(stats.beforeBytes)} -> ${formatMb(stats.afterBytes)} (reclaimed ${formatMb(stats.removedBytes)}, ${stats.removedCount} entries)`);
    }
  }
  if (opts.worktrees) {
    const repoRoot = resolveMainRepoRoot(process.cwd());
    if (repoRoot) {
      for (const item of pruneInactiveWorktreeTargets({ repoRoot, currentDir: process.cwd(), dryRun: opts.dryRun })) {
        if (!opts.quiet) {
          const prefix = opts.dryRun ? '[cargo-gc dry-run]' : '[cargo-gc]';
          console.log(item.skipped
            ? `${prefix} skip worktree ${item.worktree} (${item.reason})`
            : `${prefix} cleaned worktree ${item.worktree} (${formatMb(item.removedBytes)})`);
        }
      }
    }
  }
}

if (require.main === module) {
  main();
}

module.exports = {
  defaultBuildDir,
  dirSizeBytes,
  pruneBuildDir,
  pruneDepsDir,
  pruneIncrementalDir,
  pruneInactiveWorktreeTargets,
  parseArgs,
};

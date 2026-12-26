'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { pruneBuildDir } = require('../scripts/cargo-gc');

function writeWithAge(filePath, content, ageMinutes, nowMs) {
  fs.mkdirSync(path.dirname(filePath), { recursive: true });
  fs.writeFileSync(filePath, content);
  const mtime = new Date(nowMs - ageMinutes * 60_000);
  fs.utimesSync(filePath, mtime, mtime);
}

test('pruneBuildDir removes older hashed deps and keeps newest and recent files', () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'cargo-gc-deps-'));
  try {
    const now = Date.now();
    const deps = path.join(root, 'release', 'deps');
    const oldRlib = path.join(deps, 'libmulticc_core-1111111111111111.rlib');
    const newRlib = path.join(deps, 'libmulticc_core-2222222222222222.rlib');
    const freshOldHash = path.join(deps, 'libtokio-aaaaaaaaaaaaaaaa.rlib');
    const freshNewHash = path.join(deps, 'libtokio-bbbbbbbbbbbbbbbb.rlib');
    const oldMeta = path.join(deps, 'libmulticc_core-1111111111111111.rmeta');
    const newMeta = path.join(deps, 'libmulticc_core-2222222222222222.rmeta');

    writeWithAge(oldRlib, Buffer.alloc(1024, 1), 60, now);
    writeWithAge(newRlib, Buffer.alloc(1024, 2), 20, now);
    writeWithAge(oldMeta, Buffer.alloc(512, 1), 60, now);
    writeWithAge(newMeta, Buffer.alloc(512, 2), 20, now);
    writeWithAge(freshOldHash, Buffer.alloc(512, 3), 2, now);
    writeWithAge(freshNewHash, Buffer.alloc(512, 4), 1, now);

    const dryStats = pruneBuildDir(root, { nowMs: now, minAgeMinutes: 10, maxAgeDays: 14, keepVersions: 1, dryRun: true });
    assert.equal(dryStats.removedCount, 2);
    assert.ok(fs.existsSync(oldRlib));
    assert.ok(fs.existsSync(oldMeta));

    const stats = pruneBuildDir(root, { nowMs: now, minAgeMinutes: 10, maxAgeDays: 14, keepVersions: 1 });
    assert.equal(stats.removedCount, 2);
    assert.equal(fs.existsSync(oldRlib), false);
    assert.equal(fs.existsSync(oldMeta), false);
    assert.equal(fs.existsSync(newRlib), true);
    assert.equal(fs.existsSync(newMeta), true);
    assert.equal(fs.existsSync(freshOldHash), true);
    assert.equal(fs.existsSync(freshNewHash), true);
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test('pruneBuildDir keeps only newest incremental session directory per crate', () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'cargo-gc-inc-'));
  try {
    const now = Date.now();
    const crateDir = path.join(root, 'debug', 'incremental', 'multicc_core-abc123');
    const oldSession = path.join(crateDir, 's-old111111');
    const oldLock = `${oldSession}.lock`;
    const newSession = path.join(crateDir, 's-new222222');
    const newLock = `${newSession}.lock`;

    writeWithAge(path.join(oldSession, 'dep-graph.bin'), Buffer.alloc(2048, 1), 120, now);
    writeWithAge(oldLock, '', 120, now);
    fs.utimesSync(oldSession, new Date(now - 120 * 60_000), new Date(now - 120 * 60_000));

    writeWithAge(path.join(newSession, 'dep-graph.bin'), Buffer.alloc(2048, 2), 30, now);
    writeWithAge(newLock, '', 30, now);
    fs.utimesSync(newSession, new Date(now - 30 * 60_000), new Date(now - 30 * 60_000));

    const stats = pruneBuildDir(root, { nowMs: now, minAgeMinutes: 10, maxAgeDays: 14, keepSessions: 1 });
    assert.equal(fs.existsSync(oldSession), false);
    assert.equal(fs.existsSync(oldLock), false);
    assert.equal(fs.existsSync(newSession), true);
    assert.equal(fs.existsSync(newLock), true);
    assert.ok(stats.removedBytes >= 2048);
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test('pruneBuildDir skips scan when total size is below maxMb threshold', () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'cargo-gc-max-'));
  try {
    const now = Date.now();
    const oldFile = path.join(root, 'release', 'deps', 'libfoo-1111111111111111.rlib');
    const newFile = path.join(root, 'release', 'deps', 'libfoo-2222222222222222.rlib');
    writeWithAge(oldFile, Buffer.alloc(1024, 1), 60, now);
    writeWithAge(newFile, Buffer.alloc(1024, 2), 20, now);

    const stats = pruneBuildDir(root, { nowMs: now, maxMb: 1 });
    assert.equal(stats.skipped, true);
    assert.equal(stats.reason, 'below-threshold');
    assert.equal(fs.existsSync(oldFile), true);
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

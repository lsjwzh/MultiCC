'use strict';

const assert = require('node:assert/strict');
const fs = require('fs');
const os = require('os');
const path = require('path');
const test = require('node:test');

const { createTurnEventJournal, sharedTurnEventJournal } = require('../src/native/binding').turnEventJournal;

// note() is fire-and-forget by contract, so tests poll read() until the disk
// catches up instead of poking at the internal append queue.
async function until(predicate, label, timeoutMs = 2000) {
  const deadline = Date.now() + timeoutMs;
  for (;;) {
    if (predicate()) return;
    if (Date.now() > deadline) throw new Error('timeout waiting for: ' + label);
    await new Promise(r => setTimeout(r, 10));
  }
}

function tmpDir() {
  return fs.mkdtempSync(path.join(os.tmpdir(), 'turn-event-journal-'));
}

function readJsonl(file) {
  try {
    return fs.readFileSync(file, 'utf8').trimEnd().split('\n').filter(Boolean).map(l => JSON.parse(l));
  } catch (_) {
    return [];
  }
}

test('journal appends client-visible events in note() order with seq and ts', async () => {
  const dir = tmpDir();
  const journal = createTurnEventJournal({ dir: () => dir });
  let clock = 1_000;
  const stamp = () => { clock += 5; return clock; };
  const timed = createTurnEventJournal({ dir: () => dir, now: stamp });

  journal.note('s1', { type: 'assistant', text: 'hello' });
  journal.note('s1', { type: 'user', content: [{ type: 'tool_result', id: 't1' }] });
  timed.note('s2', { type: 'result', subtype: 'success' });

  await until(() => journal.read('s1').length === 2 && timed.read('s2').length === 1, 'appends land');

  const s1 = journal.read('s1');
  assert.equal(s1[0].seq, 1);
  assert.equal(s1[0].event.type, 'assistant');
  assert.equal(s1[1].seq, 2);
  assert.equal(s1[1].event.type, 'user');
  assert.ok(Number.isFinite(s1[0].ts));

  // Sessions are isolated files with independent seq counters.
  const s2 = timed.read('s2');
  assert.equal(s2[0].seq, 1);
  assert.equal(s2[0].ts, 1005);

  // Session ids are sanitized into filenames, never path fragments.
  journal.note('../evil/../s3', { type: 'assistant' });
  await until(() => journal.read('../evil/../s3').length === 1, 'sanitized id append');
  const files = fs.readdirSync(dir).map(f => f);
  assert.ok(files.every(f => /^[\w.-]+\.events\.jsonl(\.\d)?$/.test(f)), 'no path escapes: ' + files.join(','));
});

test('journal skips streamed previews and quota telemetry while keeping recovery and tool events', async t => {
  const dir = tmpDir();
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const journal = createTurnEventJournal({ dir: () => dir });
  const preview = { type: 'assistant', message: { textSnapshot: true, content: [{ type: 'text', text: 'preview' }] } };
  for (const event of [
    { type: 'part_delta' },
    { type: 'stream_event' },
    { type: 'thinking_tokens' },
    { type: 'system', subtype: 'thinking_tokens' },
    { type: 'provider_limit_updated' },
    { type: 'provider_transport_metrics' },
    preview,
    { type: 'assistant', text: 'done' },
    { type: 'assistant', message: { ...preview.message, content: [{ type: 'tool_use', id: 'tool-1' }] } },
    { type: 'monitor_started', task_id: 'task-1' },
    { type: 'session_queue', event: 'started' },
  ]) {
    journal.note('s', event);
  }
  await journal.whenIdle('s');

  const events = journal.read('s').map(row => row.event);
  assert.deepEqual(events.map(event => event.type), ['assistant', 'assistant', 'monitor_started', 'session_queue']);
  assert.equal(events[1].message.content[0].id, 'tool-1');
});

test('shared journal compacts legacy generations at startup and keeps recent recovery rows in order', async t => {
  const base = tmpDir();
  t.after(() => fs.rmSync(base, { recursive: true, force: true }));
  const dir = path.join(base, 'turn-events');
  fs.mkdirSync(dir);
  const active = path.join(dir, 'active.events.jsonl');
  const old = path.join(dir, 'inactive.events.jsonl.2');
  const unrelated = path.join(dir, 'backup.jsonl');
  const now = Date.now();
  const oldRow = { seq: 1, ts: now - 4 * 86400000, event: { type: 'monitor_started', task_id: 'expired' } };
  const started = { seq: 2, ts: now - 1000, event: { type: 'monitor_started', task_id: 'recover' } };
  const noise = { seq: 3, ts: now - 500, event: { type: 'provider_limit_updated' } };
  const progress = { seq: 4, ts: now, event: { type: 'monitor_progress', task_id: 'recover' } };
  const write = (file, ...rows) => fs.writeFileSync(file, rows.map(row => JSON.stringify(row)).join('\n') + '\n');
  write(old, oldRow);
  write(unrelated, oldRow);
  write(active + '.1', oldRow, started);
  write(active, noise, progress);

  const journal = sharedTurnEventJournal({ chatHistoryDir: base });
  journal.note('active', { type: 'monitor_started', task_id: 'new' });
  await journal.whenIdle('active');
  await until(() => !fs.existsSync(old) && readJsonl(active + '.1').length === 1
    && !readJsonl(active).some(row => row.seq === noise.seq), 'startup compaction');

  assert.ok(fs.existsSync(unrelated));
  const recovered = journal.readAll('active');
  assert.deepEqual(recovered.slice(0, 2), [started, progress]);
  assert.equal(recovered[2].event.task_id, 'new', 'concurrent append survives compaction');
});

test('oversized payloads become type-only stubs, never sliced JSON', async () => {
  const dir = tmpDir();
  const journal = createTurnEventJournal({ dir: () => dir });

  const huge = 'x'.repeat(64 * 1024);
  journal.note('s', { type: 'assistant', text: huge });
  journal.note('s', { type: 'assistant', text: 'after' });
  await until(() => journal.read('s').length === 2, 'stub + next append');

  const entries = journal.read('s');
  assert.equal(entries[0].event.type, 'assistant');
  assert.equal(entries[0].event.journaled, 'stub');
  assert.ok(entries[0].event.payloadBytes > 64 * 1024);
  assert.ok(!('text' in entries[0].event), 'payload fully dropped');
  assert.equal(entries[1].event.text, 'after');
  // Every line parses — no half-JSON poison anywhere in the file.
  const raw = fs.readFileSync(path.join(dir, 's.events.jsonl'), 'utf8');
  for (const line of raw.trimEnd().split('\n')) JSON.parse(line);
});

test('files rotate at maxFileBytes and keep the configured generations', async () => {
  const dir = tmpDir();
  // Tiny budget so rotation triggers after a handful of appends.
  const journal = createTurnEventJournal({ dir: () => dir, maxFileBytes: 300, keep: 2 });

  for (let i = 0; i < 12; i++) {
    journal.note('s', { type: 'assistant', text: 'event-' + i + '-' + 'p'.repeat(20) });
  }
  await until(() => fs.existsSync(path.join(dir, 's.events.jsonl.1')), 'first rotation');

  // Keep appending until the .1 generation is pushed to .2.
  for (let i = 12; i < 40; i++) {
    journal.note('s', { type: 'assistant', text: 'event-' + i + '-' + 'p'.repeat(20) });
  }
  await until(() => fs.existsSync(path.join(dir, 's.events.jsonl.2')), 'second rotation');

  // No more notes are queued after this point, so awaiting the session queue
  // is exact quiescence — the rename chain cannot be mid-flight underneath
  // the assertions. (Snapshot-polling used to catch the gap between two
  // renames and stat a file that had just moved.)
  await journal.whenIdle('s');

  // seq is monotonic across generations (a rotation never rewinds it mid-queue),
  // the newest event is still readable, and the active file stays bounded.
  const active = journal.read('s');
  const gen1 = readJsonl(path.join(dir, 's.events.jsonl.1'));
  const gen2 = readJsonl(path.join(dir, 's.events.jsonl.2'));
  const timeline = gen2.concat(gen1, active);
  assert.ok(timeline.length > 0);
  // The newest event is in the active file, or in .1 when its own append was
  // what pushed the file over budget and triggered the rotation.
  const allText = timeline.map(e => e.event.text).join('|');
  assert.ok(allText.includes('event-39'), 'newest event preserved across generations');
  for (let i = 1; i < timeline.length; i++) {
    assert.ok(timeline[i].seq > timeline[i - 1].seq, 'seq monotonic across generations at ' + i);
  }
  // Active file is bounded — or momentarily absent when the last append was
  // itself the rotation trigger.
  const activePath = path.join(dir, 's.events.jsonl');
  if (fs.existsSync(activePath)) {
    const activeBytes = fs.statSync(activePath).size;
    assert.ok(activeBytes < 300 * 3, 'active file bounded: ' + activeBytes);
  }
});

test('missing parent dir is created lazily instead of dropping every event', async () => {
  // First boot after upgrade: chat_history exists, turn-events does not.
  // appendFile ENOENTs into the missing parent; the journal must recover.
  const dir = tmpDir();
  const nested = path.join(dir, 'turn-events');
  const journal = createTurnEventJournal({ dir: () => nested });

  journal.note('s', { type: 'assistant', text: 'first' });
  journal.note('s', { type: 'result' });
  await until(() => journal.read('s').length === 2, 'lazy dir creation');
  assert.ok(fs.statSync(nested).isDirectory());
  assert.equal(journal.stats().dropped, 0);
});

test('readAll stitches generations oldest-first with ascending seq', async () => {
  const dir = tmpDir();
  const journal = createTurnEventJournal({ dir: () => dir, maxFileBytes: 300, keep: 2 });
  for (let i = 0; i < 16; i++) {
    journal.note('s', { type: 'monitor_started', task_id: 't' + i, description: 'p'.repeat(20) });
  }
  await until(() => fs.existsSync(path.join(dir, 's.events.jsonl.1')), 'first rotation');
  // Exact quiescence (see the rotation test above): after the queue drains,
  // readAll sees the final generation layout, not a mid-rename one.
  await journal.whenIdle('s');

  const all = journal.readAll('s');
  const active = journal.read('s');
  // Stitching reads strictly more than the active file alone (older
  // generations included), yet within the keep bound (rotated-away excluded).
  assert.ok(all.length > active.length, 'stitches older generations: ' + all.length + ' vs ' + active.length);
  for (let i = 1; i < all.length; i++) {
    assert.ok(all[i].seq > all[i - 1].seq, 'seq ascending across stitched files at ' + i);
  }
  assert.equal(all[0].seq >= 1, true);
  // The newest task is present (not lost to an overwritten generation).
  const ids = all.map(r => r.event.task_id).filter(Boolean);
  assert.ok(ids.includes('t15'), 'newest task survives');
});

test('fs failures are swallowed and counted, note() never throws', async () => {
  // Point the journal at a path occupied by a regular file: every append
  // fails with ENOTDIR, but the broadcast path must stay unaffected.
  const blocker = path.join(os.tmpdir(), 'turn-event-journal-blocker-' + process.pid);
  fs.writeFileSync(blocker, 'not a dir');
  const journal = createTurnEventJournal({ dir: () => path.join(blocker, 'turn-events') });

  assert.doesNotThrow(() => {
    journal.note('s', { type: 'assistant', text: 'drop me' });
    journal.note('s', { type: 'result' });
  });
  await until(() => journal.stats().dropped >= 2, 'drops counted');
  assert.deepEqual(journal.read('s'), []);
  fs.rmSync(blocker, { force: true });
});

test('journal without a dir (or with junk events) is a silent no-op', () => {
  const journal = createTurnEventJournal({});
  assert.doesNotThrow(() => {
    journal.note('s', { type: 'assistant' });
    journal.note('s', null);
    journal.note('s', 'string-event');
  });
  assert.deepEqual(journal.read('s'), []);
});

test('the host chat broadcaster journals the annotated payload before both fan-outs', () => {
  const source = fs.readFileSync(path.join(__dirname, '..', 'server.js'), 'utf8');
  assert.match(source, /sharedTurnEventJournal\(MULTICC_PATHS\)/, 'singleton bound to package paths');
  assert.match(source, /const chatBroadcast = getNative\(\)\.hostChatBroadcast/);
  const { hostChatBroadcast } = require('../src/native/binding').getNative();
  const calls = [];
  const scoped = {};
  const annotated = { type: 'assistant' };
  const note = label => (id, event) => { assert.equal(event, annotated); calls.push([label, id]); };
  const broadcast = hostChatBroadcast({
    scopeHostProviderEvent: () => { calls.push('scope'); return scoped; },
    getChatErrors: () => ({ annotate(id, event) {
      assert.equal(event, scoped); calls.push(['annotate', id]); return annotated;
    } }),
    turnEventJournal: { note: note('journal') },
    bus: { emit: (topic, ...args) => note(topic)(...args) },
    getTaskContextHost: () => ({ broadcast: note('host') }),
  });
  broadcast('s', {});
  assert.deepEqual(calls, ['scope', ['annotate', 's'], ['journal', 's'], ['chat:stream-progress', 's'], ['host', 's']]);
});

require('node:test')('67f54869 differential: chat/turn-event-journal', async () => {
  const { compare } = require('./helpers/compare-leaf-hosts');
  await compare('chat/turn-event-journal.js', async api => {
    const dir = tmpDir();
    try {
      const journal = api.createTurnEventJournal({ dir: () => dir, now: () => 23 });
      for (const event of [{ type: 'part_delta' }, { type: 'assistant', text: '声🙂'.repeat(30000) }, { type: 'result' }]) {
        journal.note('s/🙂', event);
      }
      await until(() => journal.read('s/🙂').length === 2, 'ordered journal');
      const files = fs.readdirSync(dir);
      return { files, raw: fs.readFileSync(path.join(dir, files[0]), 'utf8'), read: journal.read('s/🙂') };
    } finally { fs.rmSync(dir, { recursive: true, force: true }); }
  }, require('../src/native/binding').turnEventJournal);
});

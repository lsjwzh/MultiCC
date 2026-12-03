'use strict';

// 历史读路径的字节账本：写入时一次算好序列化大小并落 SQLite，读取时以
// 不可枚举属性带回，显示预算不再逐条 JSON.stringify；超过 4 KiB 的
// tools/contextTrace 外置到 gzip blob，读回时透明展开。
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

const { createChatHistoryFileRepository } = require('./helpers/native-chat-history-repository');

function fixture(t) {
  const dataDir = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-index-bytes-')));
  t.after(() => fs.rmSync(dataDir, { recursive: true, force: true }));
  return { dataDir, repository: createChatHistoryFileRepository({ dataDir }) };
}

function toolText(chunk, bytes) {
  return chunk.repeat(Math.ceil(bytes / Buffer.byteLength(chunk)));
}

test('写入落索引，读取带回不可枚举的逻辑字节数', async t => {
  const { dataDir, repository } = fixture(t);
  const messages = [
    { id: 'u1', role: 'user', ts: 1700000000000, content: '巡检' },
    {
      id: 'a1',
      role: 'assistant',
      ts: 1700000001000,
      content: '完成',
      tools: [{ name: 'Bash', output: 'small' }],
    },
  ];
  await repository.writeAsync('s1', JSON.stringify(messages));

  const root = path.join(dataDir, 'chat_history');
  assert.ok(fs.existsSync(path.join(root, 'index.sqlite')), '索引库必须落盘');
  const rows = repository.readOwned('s1');
  assert.equal(rows.length, 2);
  assert.deepEqual(rows.map(row => row.id), ['u1', 'a1']);

  for (const [index, row] of rows.entries()) {
    const descriptor = Object.getOwnPropertyDescriptor(row, '__multiccHistoryBytes');
    assert.ok(descriptor, '每条记录都要带字节账本提示');
    assert.equal(descriptor.enumerable, false, '账本提示不得出现在 JSON.stringify 里');
    assert.equal(descriptor.value, Buffer.byteLength(JSON.stringify(messages[index])));
    assert.equal(JSON.stringify(row), JSON.stringify(messages[index]));
  }
});

test('大字段外置 gzip blob，读回透明展开且原文逐字段一致', async t => {
  const { dataDir, repository } = fixture(t);
  const trace = toolText('trace-步进 ', 20 * 1024);
  const output = toolText('命令输出-门禁 ', 20 * 1024);
  const message = {
    id: 'a1',
    role: 'assistant',
    ts: 1700000001000,
    content: '正文',
    tools: [{ name: 'Bash', input: { command: 'ls' }, output }],
    contextTrace: { steps: [{ label: '门禁', detail: trace }] },
    timeline: [{ phase: 'tool', ms: 12 }],
  };
  const logical = Buffer.byteLength(JSON.stringify(message));
  await repository.writeAsync('s1', JSON.stringify([message]));

  const file = repository.fileFor('s1');
  const stored = fs.statSync(file).size;
  assert.ok(stored < logical / 2, `外置后应显著变小：${stored} vs ${logical}`);
  assert.match(fs.readFileSync(file, 'utf8'), /\$blob/, '大字段必须替换为 blob 引用');

  const blobs = path.join(dataDir, 'chat_history', 'blobs');
  assert.ok(fs.existsSync(blobs), 'blob 目录必须存在');

  const [row] = repository.readOwned('s1');
  assert.deepEqual(row, message, '读回必须展开成原始消息');
  const descriptor = Object.getOwnPropertyDescriptor(row, '__multiccHistoryBytes');
  assert.equal(descriptor.value, logical, '逻辑字节数按展开前的序列化大小计');
});

test('__aux__ 历史保持环形，只留最近 200 条', async t => {
  const { dataDir, repository } = fixture(t);
  const messages = Array.from({ length: 250 }, (_unused, index) => ({
    id: `m${index}`, role: 'user', content: `row-${index}`, ts: 1700000000000 + index,
  }));
  await repository.writeAsync('__aux__', JSON.stringify(messages));
  const file = repository.fileFor('__aux__');
  const lines = fs.readFileSync(file, 'utf8').trim().split('\n');
  assert.equal(lines.length, 200);
  const rows = repository.read('__aux__');
  assert.equal(rows.length, 200);
  assert.equal(rows[0].id, 'm50');
  assert.equal(rows.at(-1).id, 'm249');
  assert.equal(fs.existsSync(path.join(dataDir, 'chat_history', 'index.sqlite')), false,
    'aux 不进入字节索引');
});

test('超过单条上限的字段被截断并标记 truncated', async t => {
  const { dataDir, repository } = fixture(t);
  const huge = toolText('x', 200 * 1024);
  const message = {
    id: 'a1',
    role: 'assistant',
    ts: 1,
    content: '正文',
    tools: [{ name: 'Bash', output: huge }],
  };
  await repository.writeAsync('s1', JSON.stringify([message]));

  const [row] = repository.readOwned('s1');
  assert.equal(row.truncated, true);
  assert.ok(Buffer.byteLength(JSON.stringify(row.tools)) < 1024, '超限 tools 必须截断');

  const file = repository.fileFor('s1');
  assert.ok(fs.statSync(file).size < 64 * 1024, '截断后的行必须远小于原始 200KB');
  assert.ok(fs.existsSync(path.join(dataDir, 'chat_history', 'index.sqlite')));
});

test('普通与辅助会话独立使用字节上限，读取窗口不改写文件', async t => {
  const keys = ['MULTICC_CHAT_HISTORY_MAX_BYTES', 'MULTICC_CHAT_HISTORY_AUX_MAX_BYTES'];
  const previous = keys.map(key => process.env[key]);
  const budgets = [64 * 1024, 32 * 1024];
  t.after(() => keys.forEach((key, i) => {
    if (previous[i] === undefined) delete process.env[key];
    else process.env[key] = previous[i];
  }));
  keys.forEach((key, i) => { process.env[key] = String(budgets[i]); });
  const { repository } = fixture(t);
  const rows = Array.from({ length: 48 }, (_unused, index) => ({
    id: `budget-${index}`, role: 'user', content: '\n中\\'.repeat(1200),
  }));
  for (const [i, id] of ['ordinary', '__aux__'].entries()) {
    await repository.writeAsync(id, JSON.stringify(rows));
    const file = repository.fileFor(id);
    const original = fs.readFileSync(file);
    assert.ok(original.length <= budgets[i]);
    const parsed = repository.readOwned(id);
    assert.ok(parsed.length >= 4 && parsed.length < rows.length);
    assert.equal(parsed.at(-1).id, 'budget-47');
    assert.equal(parsed.at(-1).truncated, true);
    const page = await repository.readPhysicalRangeAsync(id, parsed.length - 2, parsed.length, budgets[i]);
    assert.equal(page.total, parsed.length);
    assert.deepEqual(page.records.map(record => JSON.parse(record).id), ['budget-46', 'budget-47']);
    assert.deepEqual(fs.readFileSync(file), original);
    repository.write(id, rows);
    assert.ok(fs.statSync(file).size <= budgets[i]);
  }
});

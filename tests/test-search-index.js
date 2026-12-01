'use strict';

// The durable message index: the shared tokenizer (native/core/src/search_tokens.rs), the
// FTS5 store over node:sqlite (native/addon/src/search_index.rs) and the chat_history
// corpus that feeds it (native/addon/src/message_corpus.rs).
//
// What is worth asserting here, beyond "a search returns something":
//   1. the 2-character Chinese word has no blind spot — it is the whole reason the
//      tokenizer is bigram-based and not an FTS5 tokenizer at all;
//   2. a changed chunk replaces its postings instead of accumulating them, and an
//      unchanged one is not rewritten;
//   3. a source that shrank stops answering from its retired tail;
//   4. the index is derived: a schema or tokenizer change drops and rebuilds it,
//      and a build with no FTS5 available degrades instead of throwing.

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

const taskSearch = require('../src/native/binding').taskSearch;
const tokenizeModule = require('../src/native/binding').searchTokenizer;
const legacyTokens = require('./helpers/legacy-search-tokenize');
const { createSearchIndex, hashOf, buildSnippet, escapeLike } = require('../src/native/binding').searchIndex;
const {
  MESSAGE_SCOPE, chunkText, createMessageCorpus, isSearchableSession, messageText, sessionChunkRows,
} = require('../src/native/binding').messageCorpus;
const { createChatHistoryFileRepository } = require('./helpers/native-chat-history-repository');
const { databaseConstructor } = require('../src/native/binding').sqliteDriver;

function tempDir() {
  return fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-search-index-'));
}

function memIndex(overrides = {}) {
  return createSearchIndex({ dbFile: ':memory:', logger: { warn() {}, log() {} }, ...overrides });
}

// A chunk of text long enough to be stored, carrying the terms under test.
function row(refId, ord, text, extra = {}) {
  return { scope: MESSAGE_SCOPE, refId, ord, kind: 'assistant', text, updatedAt: 1000, ...extra };
}

test('看板词频、索引词序和 FTS 表达式与冻结分词器一致', () => {
  const many = Array.from({ length: 8002 }, (_, i) => 't' + i).join(' ') + ' t0';
  const samples = [undefined, null, 0, false, Symbol('AIR'), { toString: () => '缓存 层' },
    'ＡＩＲ.js ㍿ 缓存缓存 A+B _x 日かな 한글', 'a'.repeat(399) + '😀缓存',
    'x\ud800中\udfff文 ＳΣ', '的'.repeat(100), '中文检索分析测试 资料\n重复 资料',
    many, Array.from({ length: 25 }, (_, i) => 'w' + i).join(' ') + ' 缓存层'];
  for (const value of samples) {
    assert.deepEqual([...tokenizeModule.tokenize(value)], [...legacyTokens.tokenize(value)]);
    assert.deepEqual(tokenizeModule.indexTokens(value), legacyTokens.indexTokens(value));
    assert.deepEqual(tokenizeModule.matchGroups(value), legacyTokens.matchGroups(value));
    assert.equal(tokenizeModule.matchExpression(value), legacyTokens.matchExpression(value));
    assert.equal(tokenizeModule.normalizeText(value), legacyTokens.normalizeText(value));
  }
});

test('the task board and the message index tokenize identically', () => {
  // The board re-exports the shared tokenizer, so its callers (and its tests keep
  // passing) while both corpora are guaranteed to split a query the same way.
  assert.equal(taskSearch.tokenize, tokenizeModule.tokenize);
  for (const sample of ['全文检索 air.js', 'provider-router 切分', '缓存层', 'a 检索']) {
    assert.deepEqual([...taskSearch.tokenize(sample)], [...tokenizeModule.tokenize(sample)]);
  }
});

test('every token is quoted, and a term-shaped run is required whole', () => {
  assert.equal(tokenizeModule.matchExpression('缓存层'), '("缓存" AND "存层")');
  assert.equal(tokenizeModule.matchExpression('air.js'), '"air.js"');
  // A lone CJK character has no index term at all — the caller must use LIKE.
  assert.equal(tokenizeModule.matchExpression('索'), null);
  assert.equal(tokenizeModule.matchExpression('，。'), null);
  // Unquoted, FTS5 would read these as syntax and as `provider NOT router`.
  assert.equal(tokenizeModule.matchExpression('provider-router 缓存'), '"provider-router" OR "缓存"');
  assert.ok(!tokenizeModule.matchExpression('a 缓存').includes('"a"'));
});

test('a run longer than a term is a bag of words, not a required phrase', () => {
  // Requiring every bigram of a sentence asks for the sentence verbatim: measured on
  // the real corpus, 任务关联与搜索支持全文检索 and 怎么让新任务的关联加上全文搜索 both fell to
  // 0 hits that way, and 记忆图谱体系 to 4. Past a term-shaped run the bigrams are
  // alternatives again and bm25 sorts the chunks that cover more of them.
  const groups = tokenizeModule.matchGroups('记忆图谱体系');
  assert.equal(groups.length, 5, 'a 6-character run is five alternative bigrams');
  assert.deepEqual(groups[0], ['记忆']);
  assert.equal(tokenizeModule.matchExpression('记忆图谱体系'), groups.map(group => `"${group[0]}"`).join(' OR '));
  // Word-shaped runs in the same query keep their phrase requirement.
  assert.equal(tokenizeModule.matchExpression('记忆图谱体系 缓存层'),
    '"记忆" OR "忆图" OR "图谱" OR "谱体" OR "体系" OR ("缓存" AND "存层")');
  // The phrase requirement is a bound, not a rule about length alone: 3 bigrams (a
  // 4-character term) is the last length that is still one term.
  assert.equal(tokenizeModule.MAX_PHRASE_BIGRAMS, 3);
  assert.equal(tokenizeModule.matchGroups('全文检索').length, 1);
});

test('the expression stops growing at MAX_MATCH_TERMS', () => {
  // Thirty distinct characters, so the run really does carry 29 bigrams.
  const long = '一二三四五六七八九十甲乙丙丁戊己庚辛壬癸子丑寅卯辰巳午未申酉';
  assert.equal(tokenizeModule.matchGroups(long).length, 29);
  const expression = tokenizeModule.matchExpression(long);
  assert.equal((expression.match(/"/g) || []).length / 2, tokenizeModule.MAX_MATCH_TERMS);
});

test('a 2-character Chinese query is not blind', () => {
  const index = memIndex();
  index.upsert([
    row('s1', 0, '这次把全文检索接进了任务搜索，检索结果按相关度排序。'),
    row('s2', 0, '重构了会话历史的写入路径，没有提到那个词。'),
  ]);
  const result = index.search({ text: '检索', scope: MESSAGE_SCOPE });
  assert.equal(result.mode, 'fts');
  assert.equal(result.results.length, 1);
  assert.equal(result.results[0].refId, 's1');
  index.close();
});

test('latin terms keep their punctuation and are matched case-insensitively', () => {
  const index = memIndex();
  index.upsert([
    row('s1', 0, 'the provider-router decides where a turn goes in air.js'),
    row('s2', 0, 'an unrelated chunk about something else entirely'),
  ]);
  for (const query of ['provider-router', 'air.js', 'AIR.JS']) {
    const result = index.search({ text: query, scope: MESSAGE_SCOPE });
    assert.equal(result.results.length, 1, `${query} should hit exactly one chunk`);
    assert.equal(result.results[0].refId, 's1');
  }
  index.close();
});

test('a rewritten chunk replaces its postings instead of keeping both', () => {
  const index = memIndex();
  index.upsert([row('s1', 0, '旧内容讲的是缓存层的重构方式')]);
  const before = index.search({ text: '缓存', scope: MESSAGE_SCOPE });
  assert.equal(before.results.length, 1);

  const written = index.upsert([row('s1', 0, '新内容讲的是分词器的选择方式')]);
  assert.equal(written.updated, 1);
  assert.equal(index.search({ text: '缓存', scope: MESSAGE_SCOPE }).results.length, 0);
  assert.equal(index.search({ text: '分词器', scope: MESSAGE_SCOPE }).results.length, 1);
  index.close();
});

test('an unchanged chunk is skipped, not rewritten', () => {
  const index = memIndex();
  const rows = [row('s1', 0, '内容没有变化的一段话，用来验证哈希跳过。'), row('s1', 1, '第二段也一样没有变化。')];
  assert.deepEqual(index.upsert(rows), { inserted: 2, updated: 0, skipped: 0 });
  assert.deepEqual(index.upsert(rows), { inserted: 0, updated: 0, skipped: 2 });
  assert.equal(index.stats().scopes[0].chunks, 2);
  index.close();
});

test('a source that shrank stops answering from its retired tail', () => {
  const index = memIndex();
  index.upsert([row('s1', 0, '第一段提到航空面板'), row('s1', 1, '第二段提到排水治理')]);
  assert.equal(index.search({ text: '排水', scope: MESSAGE_SCOPE }).results.length, 1);
  // The transcript was pruned: only ord 0 survives.
  assert.equal(index.pruneRef(MESSAGE_SCOPE, 's1', 0), 1);
  assert.equal(index.search({ text: '排水', scope: MESSAGE_SCOPE }).results.length, 0);
  assert.equal(index.search({ text: '航空', scope: MESSAGE_SCOPE }).results.length, 1);
  index.close();
});

test('a deleted session leaves neither rows nor postings behind', () => {
  const index = memIndex();
  index.upsert([row('s1', 0, '这段文字只属于被删除的会话'), row('s2', 0, '这段文字属于另一个会话')]);
  assert.equal(index.removeRefs(MESSAGE_SCOPE, ['s1']), 1);
  assert.equal(index.search({ text: '删除', scope: MESSAGE_SCOPE }).results.length, 0);
  assert.deepEqual(index.listRefs(MESSAGE_SCOPE).map(ref => ref.refId), ['s2']);
  index.close();
});

test('a single CJK character is served by the LIKE scan', () => {
  const index = memIndex();
  index.upsert([row('s1', 0, '这个块里出现了缓这个字，但查询只有它自己。')]);
  const result = index.search({ text: '缓', scope: MESSAGE_SCOPE });
  assert.equal(result.mode, 'like');
  assert.equal(result.results.length, 1);
  assert.equal(result.results[0].refId, 's1');
  // The snippet must still point at the character it matched.
  assert.ok(result.results[0].snippet.ranges.length >= 1);
  index.close();
});

test('like patterns escape their own wildcards', () => {
  const index = memIndex();
  index.upsert([row('s1', 0, '进度是 50% 而另一个块是 5000 字')]);
  const result = index.search({ text: '%', scope: MESSAGE_SCOPE });
  assert.equal(result.mode, 'like');
  assert.equal(result.results.length, 1, '% must match a literal percent sign only');
  assert.equal(escapeLike('a_b%c'), 'a\\_b\\%c');
  index.close();
});

test('filters narrow by kind, by source and by exclusion', () => {
  const index = memIndex();
  index.upsert([
    row('s1', 0, '共同的词出现在用户说的话里', { kind: 'user' }),
    row('s2', 0, '共同的词也出现在助手的回答里', { kind: 'assistant' }),
    row('s3', 0, '共同的词还出现在第三个会话里', { kind: 'user' }),
  ]);
  const all = index.search({ text: '共同的词', scope: MESSAGE_SCOPE });
  assert.equal(all.results.length, 3);
  const users = index.search({ text: '共同的词', scope: MESSAGE_SCOPE, kinds: ['user'] });
  assert.deepEqual(users.results.map(r => r.refId).sort(), ['s1', 's3']);
  const only = index.search({ text: '共同的词', scope: MESSAGE_SCOPE, refIds: ['s2'] });
  assert.deepEqual(only.results.map(r => r.refId), ['s2']);
  const not = index.search({ text: '共同的词', scope: MESSAGE_SCOPE, excludeRefIds: ['s2'] });
  assert.deepEqual(not.results.map(r => r.refId).sort(), ['s1', 's3']);
  assert.equal(index.search({ text: '共同的词', scope: MESSAGE_SCOPE, limit: 2 }).results.length, 2);
  index.close();
});

test('an empty or oversized query is refused without touching the store', () => {
  const index = memIndex();
  index.upsert([row('s1', 0, '随便什么内容都行，这段只是用来确认查询被拦下。')]);
  assert.equal(index.search({ text: '', scope: MESSAGE_SCOPE }).mode, 'empty');
  assert.equal(index.search({ text: 'x'.repeat(500), scope: MESSAGE_SCOPE }).mode, 'rejected');
  assert.throws(() => index.search({ text: '缓存' }), /requires a scope/);
  index.close();
});

test('bm25 puts the chunk that is actually about the query first', () => {
  const index = memIndex();
  // The query terms have to be a minority of the corpus: bm25 gives a term present
  // in half the documents (or more) an IDF of zero, so a two-document corpus cannot
  // show a ranking at all — which is also why `detail=full` is required, since
  // `detail=none` reports bm25 = 0 for every row.
  index.upsert([
    row('s1', 0, '会议纪要：讨论了排期、人员和预算，顺带提了一句分词。'),
    row('s2', 0, '分词器的选型：为什么用 bigram 而不是 trigram，以及它对检索的影响。'),
    row('s3', 0, '完全无关的一段话，讲的是部署和回滚。'),
    row('s4', 0, '另一段无关的话，讲的是电池和屏幕亮度。'),
    row('s5', 0, '还有一段无关的话，讲的是推送通道和证书。'),
    row('s6', 0, '最后一段无关的话，讲的是目录授权和沙箱。'),
  ]);
  const result = index.search({ text: '分词 检索', scope: MESSAGE_SCOPE });
  assert.equal(result.results.length, 2);
  assert.equal(result.results[0].refId, 's2', 'the chunk holding both terms wins');
  assert.ok(result.results[0].score > result.results[1].score);
  index.close();
});

test('snippet offsets are relative to the returned window', () => {
  const text = `${'前缀'.repeat(40)}关键命中词${'后缀'.repeat(40)}`;
  const snippet = buildSnippet(text, ['关键命中词']);
  const start = snippet.ranges[0][0];
  assert.equal(snippet.text.slice(start, snippet.ranges[0][1]), '关键命中词');
  // And the window is trimmed rather than the whole chunk being echoed back.
  assert.ok(snippet.text.length < text.length);
});

test('without FTS5 the index degrades instead of throwing', () => {
  const index = createSearchIndex({
    dbFile: ':memory:',
    probe: () => false,
    logger: { warn() {} },
  });
  assert.equal(index.available, false);
  assert.match(index.reason, /fts5/);
  assert.deepEqual(index.upsert([row('s1', 0, '什么都不会被写入')]), { inserted: 0, updated: 0, skipped: 0 });
  assert.deepEqual(index.search({ text: '缓存', scope: MESSAGE_SCOPE }).results, []);
  assert.deepEqual(index.listRefs(MESSAGE_SCOPE), []);
  assert.equal(index.removeRefs(MESSAGE_SCOPE, ['s1']), 0);
  assert.equal(index.pruneRef(MESSAGE_SCOPE, 's1', 0), 0);
  assert.equal(index.stats().available, false);
  index.close();
});

test('a schema or tokenizer change rebuilds the index instead of trusting it', () => {
  const dir = tempDir();
  const dbFile = path.join(dir, 'search-index.sqlite');
  const logger = { warn() {} };
  const first = createSearchIndex({ dbFile, logger });
  first.upsert([row('s1', 0, '旧口径下写入的内容，重建之后不应该还在。')]);
  assert.equal(first.stats().scopes[0].chunks, 1);
  first.close();

  // A future version wrote this file; it cannot be read by this one.
  const Database = databaseConstructor();
  const raw = new Database(dbFile);
  raw.pragma('user_version = 99');
  raw.close();

  const second = createSearchIndex({ dbFile, logger });
  assert.equal(second.available, true);
  assert.deepEqual(second.stats().scopes, []);
  second.upsert([row('s1', 0, '新口径下重新写入的内容，检索得到。')]);
  assert.equal(second.search({ text: '检索', scope: MESSAGE_SCOPE }).results.length, 1);
  second.close();
  fs.rmSync(dir, { recursive: true, force: true });
});

test('the corpus reads conversation text and nothing else', () => {
  // `tools` is by far the biggest field in a stored message and the easiest thing
  // to index by accident; it must stay out.
  const message = {
    role: 'assistant',
    content: '这是一段会进入索引的对话正文，长度足够。',
    tools: [{ name: 'Bash', input: { command: 'echo 工具载荷不该被检索到' }, result: '工具载荷不该被检索到' }],
    usage: { input_tokens: 10 },
    cost: 0.5,
  };
  const text = messageText(message);
  assert.match(text, /对话正文/);
  assert.ok(!text.includes('工具载荷'));
  assert.equal(messageText({ role: 'system', content: 'system 指令不进索引' }), '');
  assert.equal(messageText({ role: 'user', content: [{ type: 'text', text: 'x' }] }), '');
  assert.equal(messageText({ role: 'user' }), '');
  assert.equal(messageText(null), '');
});

test('chunks overlap and short fragments are dropped', () => {
  const long = 'a'.repeat(1000);
  const pieces = chunkText(long);
  assert.ok(pieces.length >= 2);
  assert.equal(pieces[0].length, 400);
  // 60 characters of overlap: the next chunk starts 340 in, so a term spanning the
  // boundary is still whole inside one of them.
  assert.equal(pieces[1], long.slice(340, 740));
  // The floor drops acknowledgements, not short questions: 6 characters is already
  // a real question in Chinese, so it must survive.
  assert.deepEqual(chunkText('好的'), []);
  assert.deepEqual(chunkText('继续'), []);
  assert.deepEqual(chunkText('分词器用哪个'), ['分词器用哪个']);
});

test('session rows dedupe, keep ord stable and count every candidate', () => {
  const repeated = '这段话在会话里出现了两次，内容完全相同因此只应该留下一个块。';
  const messages = [
    { id: 'm1', role: 'user', content: repeated },
    { id: 'm2', role: 'assistant', content: '回应上面那段话，内容不同所以应当各自成块。' },
    { id: 'm3', role: 'system', content: '系统消息不进索引，但它不应该打乱序号。' },
    { id: 'm4', role: 'user', content: repeated },
  ];
  const { rows, candidates } = sessionChunkRows('s1', messages, { updatedAt: 42 });
  assert.equal(rows.length, 2, 'the repeated chunk is stored once');
  assert.deepEqual(rows.map(r => r.ord), [0, 1]);
  assert.equal(candidates, 3, 'ord counts candidates, so it does not renumber');
  assert.equal(rows[0].refId, 's1');
  assert.equal(rows[0].kind, 'user');
  assert.equal(rows[1].itemId, 'm2');
  assert.equal(rows[0].updatedAt, 42);
});

test('synthetic sessions are never indexed', () => {
  assert.equal(isSearchableSession('__aux__'), false);
  assert.equal(isSearchableSession('__gateway__'), false);
  assert.equal(isSearchableSession('abc__aux__x'), false);
  assert.equal(isSearchableSession(''), false);
  assert.equal(isSearchableSession('2choi9lq-chat'), true);
});

test('a single-session sync refuses a synthetic session too', () => {
  const dir = tempDir();
  const logger = { warn() {}, log() {} };
  const history = createChatHistoryFileRepository({ dataDir: dir });
  const index = createSearchIndex({ dbFile: path.join(dir, 'search-index.sqlite'), logger });
  const corpus = createMessageCorpus({ index, history, logger });

  // The gateway's own bookkeeping is written through the same history repository,
  // so a server syncing one session on turn end would index it unless the guard is
  // inside syncSession rather than only in the sweep.
  history.write('__gateway__', [{ id: 'g1', role: 'user', content: '网关自己的记账内容不能被检索到。' }]);
  const result = corpus.syncSession('__gateway__');
  assert.equal(result.sessionSkipped, true);
  assert.equal(corpus.search({ text: '记账内容' }).results.length, 0);
  assert.deepEqual(index.listRefs(MESSAGE_SCOPE), []);

  index.close();
  fs.rmSync(dir, { recursive: true, force: true });
});

test('a session with nothing to index is parsed once, not every sweep', () => {
  const dir = tempDir();
  const logger = { warn() {}, log() {} };
  const history = createChatHistoryFileRepository({ dataDir: dir });
  const index = createSearchIndex({ dbFile: path.join(dir, 'search-index.sqlite'), logger });
  // The emptiness marker is only trusted once the file has settled: a write that
  // landed in the millisecond we are now in may have changed the file again, so
  // that case re-reads on purpose. On a fast runner the real clock put the whole
  // body inside that window and the session was re-read, which is a flake in the
  // test rather than in the corpus — so drive a clock this test can settle.
  let now = 0;
  const corpus = createMessageCorpus({ index, history, logger, now: () => now });
  const clockAtFile = (settled = false) => {
    now = Math.floor(fs.statSync(history.fileFor('s1')).mtimeMs) + (settled ? 2 : 0);
  };

  // Tool-heavy transcripts are the real case: hundreds of KB whose content strings
  // are all too short to index, so they never produce a ref row.
  history.write('s1', [
    { id: 'm1', role: 'user', content: '好' },
    { id: 'm2', role: 'assistant', content: 'ok' },
  ]);
  clockAtFile(true);
  const first = corpus.syncAll();
  assert.equal(first.synced, 1);
  assert.equal(first.chunks, 0);
  // Nothing to search for, so there is no ref — but the emptiness is remembered.
  assert.deepEqual(index.listRefs(MESSAGE_SCOPE), []);
  assert.equal(corpus.syncSession('s1').sessionSkipped, true);
  assert.equal(corpus.syncAll().skipped, 1);

  // Content appears: the session turns into a real ref and the marker is retired.
  history.write('s1', [
    { id: 'm1', role: 'user', content: '好' },
    { id: 'm2', role: 'assistant', content: 'ok' },
    { id: 'm3', role: 'user', content: '现在这条内容够长了，应该被索引进来。' },
  ]);
  clockAtFile(true);
  const grown = corpus.syncAll();
  assert.equal(grown.synced, 1);
  assert.equal(grown.chunks, 1);
  assert.equal(index.listRefs(MESSAGE_SCOPE).length, 1);
  assert.equal(index.readMarker(MESSAGE_SCOPE, 's1'), null);
  assert.equal(corpus.search({ text: '够长了' }).results.length, 1);

  // A deleted session takes its marker with it, so markers cannot pile up.
  history.deleteSession('s1');
  const swept = corpus.syncAll();
  assert.equal(swept.removedRefs, 1);
  assert.deepEqual(index.listMarkers(MESSAGE_SCOPE), []);

  index.close();
  fs.rmSync(dir, { recursive: true, force: true });
});

test('the sync follows a session file: append, skip, prune, delete', () => {
  const dir = tempDir();
  const logger = { warn() {}, log() {} };
  const history = createChatHistoryFileRepository({ dataDir: dir });
  const index = createSearchIndex({ dbFile: path.join(dir, 'search-index.sqlite'), logger });
  let now = 0;
  const corpus = createMessageCorpus({ index, history, logger, now: () => now });
  const clockAtFile = (settled = false) => {
    now = Math.floor(fs.statSync(history.fileFor('s1')).mtimeMs) + (settled ? 2 : 0);
  };

  const first = { id: 'm1', role: 'user', content: '第一个问题：分词器为什么用 bigram 而不是 trigram。' };
  const second = { id: 'm2', role: 'assistant', content: '第二个回答：因为 trigram 对两个字的中文词完全失明。' };
  history.write('s1', [first, second]);
  clockAtFile();
  const built = corpus.syncAll();
  assert.equal(built.synced, 1);
  assert.equal(corpus.search({ text: '分词器' }).results.length, 1);

  // Unchanged file: skipped without being re-read.
  clockAtFile(true);
  assert.equal(corpus.syncSession('s1').sessionSkipped, true);

  // Appended turn: only the new content is written.
  history.write('s1', [first, second, { id: 'm3', role: 'user', content: '第三个问题：那索引占多少空间。' }]);
  clockAtFile();
  const appended = corpus.syncSession('s1');
  assert.equal(appended.sessionSkipped, false);
  assert.equal(appended.inserted, 1);
  assert.equal(appended.updated, 0);
  assert.equal(corpus.search({ text: '占多少空间' }).results.length, 1);

  // Pruned turn: the retired tail stops answering.
  history.write('s1', [first]);
  clockAtFile();
  const pruned = corpus.syncSession('s1');
  assert.ok(pruned.pruned >= 1);
  assert.equal(corpus.search({ text: '占多少空间' }).results.length, 0);
  assert.equal(corpus.search({ text: '第一个问题' }).results.length, 1);

  // Deleted session: swept on the next full sync.
  history.deleteSession('s1');
  const swept = corpus.syncAll();
  assert.equal(swept.removedRefs, 1);
  assert.deepEqual(index.listRefs(MESSAGE_SCOPE), []);

  index.close();
  fs.rmSync(dir, { recursive: true, force: true });
});

test('a sweep that finds no sources keeps the index unless told otherwise', () => {
  const dir = tempDir();
  const logger = { warn() {}, log() {} };
  const history = createChatHistoryFileRepository({ dataDir: dir });
  const index = createSearchIndex({ dbFile: path.join(dir, 'search-index.sqlite'), logger });
  const corpus = createMessageCorpus({ index, history, logger });

  history.write('s1', [{ id: 'm1', role: 'user', content: '这条内容在空扫描之后必须还在。' }]);
  corpus.syncAll();
  assert.equal(index.listRefs(MESSAGE_SCOPE).length, 1);

  // Pointing the sweep at a directory with no history at all is the wrong-directory
  // case: it must not be read as "every conversation was deleted".
  const emptyDir = tempDir();
  const emptyHistory = createChatHistoryFileRepository({ dataDir: emptyDir });
  const blind = createMessageCorpus({ index, history: emptyHistory, logger });
  const guarded = blind.syncAll();
  assert.equal(guarded.sessions, 0);
  assert.equal(guarded.removedRefs, 0);
  assert.equal(guarded.pruneSkipped, 1);
  assert.equal(guarded.pruneSkippedReason, 'no-sources-discovered');
  assert.equal(corpus.search({ text: '空扫描' }).results.length, 1);

  // An explicit force is the operator saying the empty directory is the truth.
  const forced = blind.syncAll({ force: true });
  assert.equal(forced.removedRefs, 1);
  assert.deepEqual(index.listRefs(MESSAGE_SCOPE), []);

  index.close();
  fs.rmSync(dir, { recursive: true, force: true });
  fs.rmSync(emptyDir, { recursive: true, force: true });
});

test('an mtime that has not settled is re-read rather than trusted', () => {
  const dir = tempDir();
  const logger = { warn() {}, log() {} };
  const history = createChatHistoryFileRepository({ dataDir: dir });
  const index = createSearchIndex({ dbFile: path.join(dir, 'search-index.sqlite'), logger });
  // A clock pinned to the file's own mtime is exactly the ambiguous window the
  // fast path refuses to trust.
  const corpus = createMessageCorpus({ index, history, logger, now: () => fs.statSync(history.fileFor('s1')).mtimeMs });
  history.write('s1', [{ role: 'user', content: '这段话在同一个毫秒里被写入，快路径不能直接跳过它。' }]);
  assert.equal(corpus.syncSession('s1').sessionSkipped, false);
  assert.equal(corpus.syncSession('s1').sessionSkipped, false,
    'an indexed file still inside the settle window must be read again');
  index.close();
  fs.rmSync(dir, { recursive: true, force: true });
});

test('hashOf is stable and short enough to store per chunk', () => {
  assert.equal(hashOf('同样的文字'), hashOf('同样的文字'));
  assert.notEqual(hashOf('同样的文字'), hashOf('同样的文字 '));
  assert.equal(hashOf('x').length, 16);
});

// ── streaming / incremental sync ─────────────────────────────────────────────
// A changed session is not re-read: the sync resumes from the byte offset it
// reached. These tests pin the two halves of that — it reads only the tail when the
// file only grew, and it lands on exactly the index a from-scratch pass would build
// when the file did anything else.

function incrementalFixture(blockBytes) {
  const dir = tempDir();
  const logger = { warn() {}, log() {} };
  const history = createChatHistoryFileRepository({ dataDir: dir });
  const index = createSearchIndex({ dbFile: path.join(dir, 'search-index.sqlite'), logger });
  const reads = { bytes: 0, calls: 0 };
  const countingFs = {
    ...fs,
    readSync(fd, buffer, offset, length, position) {
      const n = fs.readSync(fd, buffer, offset, length, position);
      reads.bytes += n;
      reads.calls += 1;
      return n;
    },
  };
  // The clock sits well past every mtime, so the "same millisecond" guard never
  // forces a re-read the test did not ask for.
  const corpus = createMessageCorpus({ index, history, fsImpl: countingFs, logger, now: () => Date.now() + 10_000, blockBytes });
  return {
    dir, history, index, corpus, reads,
    cleanup: () => { index.close(); fs.rmSync(dir, { recursive: true, force: true }); },
  };
}

// Every message carries a marker no other message has, so a search can tell exactly
// which messages are in the index (the tokenizer is bigram-based, so a Chinese
// phrase would match far more than the message it came from).
function marker(n) { return `zxq${n}vv`; }
function say(n, text = '', length = 300) {
  const head = `第${n}条消息 ${marker(n)} ${text}`;
  return { id: `m${n}`, role: n % 2 ? 'user' : 'assistant', content: head.padEnd(length, `，补位文字第${n}段`) };
}

// What the index holds for one session, independent of how it got there.
function storedHashes(index, sessionId) {
  return index.hashesBefore(MESSAGE_SCOPE, sessionId, Number.MAX_SAFE_INTEGER).sort();
}

function rebuiltHashes(history, sessionId) {
  const dir = tempDir();
  const logger = { warn() {}, log() {} };
  const index = createSearchIndex({ dbFile: path.join(dir, 'fresh.sqlite'), logger });
  try {
    createMessageCorpus({ index, history, logger }).syncSession(sessionId, { force: true });
    return storedHashes(index, sessionId);
  } finally {
    index.close();
    fs.rmSync(dir, { recursive: true, force: true });
  }
}

test('a session that only grew is resumed from its offset, not re-read', async () => {
  const { history, index, corpus, reads, cleanup } = incrementalFixture();
  try {
    const messages = Array.from({ length: 300 }, (_, i) => say(i + 1, '', 1200));
    history.write('big', messages);
    const built = corpus.syncSession('big');
    assert.equal(built.incremental, false, 'the first pass has nothing to resume from');
    const fileBytes = fs.statSync(history.fileFor('big')).size;
    assert.ok(reads.bytes >= fileBytes, 'a from-scratch pass reads the whole file');

    await new Promise(resolve => setTimeout(resolve, 5));
    messages.push(say(301, '增量追加的独特词：量子纠缠验证', 1200));
    messages.push(say(302, '', 1200));
    history.write('big', messages);
    reads.bytes = 0;
    const resumed = corpus.syncSession('big');
    assert.equal(resumed.incremental, true);
    assert.ok(resumed.inserted >= 2, 'the appended turn is written');
    assert.ok(reads.bytes < fileBytes / 5, `only the tail is read (read ${reads.bytes} of ${fileBytes})`);
    assert.equal(corpus.search({ text: marker(301) }).results.length, 1);
    assert.deepEqual(storedHashes(index, 'big'), rebuiltHashes(history, 'big'),
      'resuming lands on exactly the index a from-scratch pass builds');
  } finally { cleanup(); }
});

test('tool-only growth is recognised as already indexed, without reading the file', async () => {
  const { history, corpus, reads, cleanup } = incrementalFixture();
  try {
    const messages = Array.from({ length: 10 }, (_, i) => say(i + 1));
    history.write('quiet', messages);
    corpus.syncSession('quiet');
    // `updated_at` only moves with chunk text, so the ref row alone can never prove
    // this file is current once it gains lines that add no chunk.
    await new Promise(resolve => setTimeout(resolve, 5));
    messages.push({ id: 'tool1', role: 'assistant', content: '好', tools: [{ name: 'Bash', result: 'x'.repeat(2000) }] });
    history.write('quiet', messages);
    assert.equal(corpus.syncSession('quiet').sessionSkipped, false, 'the file moved, so it is read once');
    reads.bytes = 0;
    reads.calls = 0;
    assert.equal(corpus.syncSession('quiet').sessionSkipped, true);
    assert.equal(reads.calls, 0, 'and the second look does not touch the file');
  } finally { cleanup(); }
});

test('anything but an append falls back to a full pass and still matches a rebuild', async () => {
  const { history, index, corpus, cleanup } = incrementalFixture();
  const settle = () => new Promise(resolve => setTimeout(resolve, 5));
  try {
    const base = Array.from({ length: 40 }, (_, i) => say(i + 1));
    history.write('edit', base);
    corpus.syncSession('edit');

    // 1. a message deleted from the middle: the bytes the resume offset stands on move.
    await settle();
    const withoutMiddle = base.filter((_, i) => i !== 10);
    history.write('edit', withoutMiddle);
    const afterDelete = corpus.syncSession('edit');
    assert.equal(afterDelete.incremental, false, 'a shifted transcript is not trusted');
    assert.equal(corpus.search({ text: marker(11) }).results.length, 0, 'the deleted message stops answering');
    assert.equal(corpus.search({ text: marker(12) }).results.length, 1, 'its neighbours still do');
    assert.deepEqual(storedHashes(index, 'edit'), rebuiltHashes(history, 'edit'));

    // 2. a message edited in place, same length: invisible to size and to the tail.
    await settle();
    const edited = withoutMiddle.map(m => (m.id === 'm30' ? { ...m, content: m.content.replace(marker(30), 'zxqEDITEDvv') } : m));
    history.write('edit', edited);
    corpus.syncSession('edit', { force: true });
    assert.equal(corpus.search({ text: 'zxqEDITEDvv' }).results.length, 1);
    assert.equal(corpus.search({ text: marker(30) }).results.length, 0);

    // 3. the transcript shortened below the resume offset.
    await settle();
    history.write('edit', edited.slice(0, 5));
    const shrunk = corpus.syncSession('edit');
    assert.equal(shrunk.incremental, false);
    assert.equal(corpus.search({ text: marker(40) }).results.length, 0, 'the retired tail is pruned');
    assert.deepEqual(storedHashes(index, 'edit'), rebuiltHashes(history, 'edit'));
  } finally { cleanup(); }
});

test('the last message being replaced is absorbed by the resume margin', async () => {
  const { history, index, corpus, cleanup } = incrementalFixture();
  try {
    const base = Array.from({ length: 30 }, (_, i) => say(i + 1));
    // A streaming reply is saved as an interim line, then truncated and rewritten
    // with its final text by the repository's incremental write.
    history.write('stream', [...base, { id: 'live', role: 'assistant', content: 'zxqINTERIMvv 临时片段'.padEnd(120, '…'), streaming: true }]);
    corpus.syncSession('stream');
    await new Promise(resolve => setTimeout(resolve, 5));
    history.write('stream', [...base, { id: 'live', role: 'assistant', content: 'zxqFINALvv 最终回复'.padEnd(120, '。') }]);
    const result = corpus.syncSession('stream');
    assert.equal(result.incremental, true, 'a replaced trailing line must not cost a full pass');
    assert.equal(corpus.search({ text: 'zxqFINALvv' }).results.length, 1);
    assert.equal(corpus.search({ text: 'zxqINTERIMvv' }).results.length, 0, 'the interim text is gone');
    assert.deepEqual(storedHashes(index, 'stream'), rebuiltHashes(history, 'stream'));
  } finally { cleanup(); }
});

test('a half-written final line is left for the next pass', async () => {
  const { history, corpus, cleanup } = incrementalFixture();
  try {
    const base = Array.from({ length: 12 }, (_, i) => say(i + 1));
    history.write('torn', base);
    corpus.syncSession('torn');
    await new Promise(resolve => setTimeout(resolve, 5));
    const file = history.fileFor('torn');
    const line = JSON.stringify(say(13, 'zxqMETEORvv'));
    fs.appendFileSync(file, line.slice(0, 40));
    corpus.syncSession('torn');
    assert.equal(corpus.search({ text: 'zxqMETEORvv' }).results.length, 0, 'a torn line is not indexed');

    await new Promise(resolve => setTimeout(resolve, 5));
    fs.appendFileSync(file, `${line.slice(40)}\n`);
    corpus.syncSession('torn');
    assert.equal(corpus.search({ text: 'zxqMETEORvv' }).results.length, 1, 'once it completes, it is');
  } finally { cleanup(); }
});

test('appended text that repeats earlier text is deduplicated like a full pass would', async () => {
  const { history, index, corpus, cleanup } = incrementalFixture();
  try {
    const base = Array.from({ length: 20 }, (_, i) => say(i + 1));
    history.write('dup', base);
    corpus.syncSession('dup');
    await new Promise(resolve => setTimeout(resolve, 5));
    history.write('dup', [...base, { ...base[3], id: 'resent' }]);
    const result = corpus.syncSession('dup');
    assert.equal(result.incremental, true);
    assert.equal(result.inserted, 0, 'a resent message adds no second copy');
    assert.deepEqual(storedHashes(index, 'dup'), rebuiltHashes(history, 'dup'));
  } finally { cleanup(); }
});

test('a pass is a generator that yields between blocks, and can refuse a large one', () => {
  const { history, corpus, cleanup } = incrementalFixture(2048);
  try {
    history.write('slow', Array.from({ length: 50 }, (_, i) => say(i + 1)));
    const gen = corpus.syncSessionSteps('slow');
    let yields = 0;
    let step = gen.next();
    while (!step.done) { yields += 1; step = gen.next(); }
    assert.ok(yields >= 5, `a multi-block file yields between blocks (saw ${yields})`);
    assert.equal(step.value.sessionSkipped, false);
    assert.equal(corpus.search({ text: marker(50) }).results.length, 1, 'driving it block by block indexes everything');

    history.write('slow2', Array.from({ length: 50 }, (_, i) => say(i + 100)));
    const refused = corpus.syncSession('slow2', { maxBytes: 1024 });
    assert.equal(refused.deferred, true);
    assert.equal(refused.sessionSkipped, true);
    assert.equal(corpus.search({ text: marker(120) }).results.length, 0, 'nothing was indexed');
  } finally { cleanup(); }
});

test('a session being written right now is left alone when asked to wait', () => {
  const { history, corpus, cleanup } = incrementalFixture();
  try {
    history.write('hot', Array.from({ length: 5 }, (_, i) => say(i + 1)));
    const hot = corpus.syncSession('hot', { quietMs: 60 * 60 * 1000 });
    assert.equal(hot.sessionSkipped, true);
    assert.equal(hot.hot, true);
    assert.equal(corpus.syncSession('hot', { quietMs: 0 }).sessionSkipped, false);
  } finally { cleanup(); }
});

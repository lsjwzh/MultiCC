'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const os = require('os');
const path = require('path');
const { runToolLoop } = require('../src/native/binding').doctorLlmLoop;
const { createDoctorTools, checkCommand, redact } = require('../src/native/binding').doctorTools;
const { createDoctorService } = require('../src/native/binding').doctorService;

function fixture(autofix) {
  const root = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'doctor-')));
  const worktree = path.join(root, 'wt'); fs.mkdirSync(worktree);
  fs.writeFileSync(path.join(worktree, 'a.txt'), 'hello\nworld\n');
  fs.writeFileSync(path.join(worktree, '.env'), 'KEY=sk-abcdefghijklmnopqrstuv');
  fs.mkdirSync(path.join(root, 'logs'));
  fs.writeFileSync(path.join(root, 'logs', 'err.log'), 'ok\nboom ERROR here\nfine\n');
  const session = { id: 's1', cli: 'claude', worktreePath: worktree, apiKey: 'sekret-value-123456' };
  const deps = { sessionId: 's1', getSession: id => (id === 's1' ? session : null), loadHistory: () => [{ role: 'assistant', content: 'x', error: true }],
    cwdOf: () => worktree, repoRoot: root, dataDir: root, logDirs: [path.join(root, 'logs')], autofix,
    exec: async argv => ({ code: 0, stdout: `ran ${argv.join(' ')}`, stderr: '' }) };
  return { root, worktree, ...createDoctorTools(deps) };
}
const get = (tools, n) => tools.find(t => t.name === n);

test('reads are jailed and credentials never leak', async () => {
  const { tools, worktree, root } = fixture(false);
  assert.match(get(tools, 'read_file').run({ path: path.join(worktree, 'a.txt') }), /1\thello/);
  assert.throws(() => get(tools, 'read_file').run({ path: path.join(worktree, '.env') }), /拒绝/);
  assert.throws(() => get(tools, 'read_file').run({ path: '/etc/hosts' }), /不在可读范围/);
  assert.throws(() => get(tools, 'read_file').run({ path: path.join(root, '..', '..', 'etc', 'hosts') }), /不在可读范围/);
  assert.equal(get(tools, 'session_info').run({}).apiKey, '***');
  assert.match(get(tools, 'tail_file').run({ path: path.join(root, 'logs', 'err.log'), filter: 'error' }), /boom/);
  assert.doesNotMatch(await get(tools, 'search_text').run({ pattern: 'sk-abc', path: worktree }), /sk-abc/);
  assert.equal(redact('Authorization: Bearer abcdefghijklmnop1234'), 'Authorization: Bearer ***'.replace('Bearer ***', '***'));
});

test('read-only mode has no write tools; commands are allowlisted', async () => {
  const { tools } = fixture(false);
  assert.equal(get(tools, 'edit_file'), undefined);
  assert.equal(checkCommand(['git', 'status'], false), null);
  assert.match(checkCommand(['git', 'push'], true), /白名单/);
  assert.match(checkCommand(['git', '-c', 'core.pager=x', 'log'], true), /禁止/);
  assert.match(checkCommand(['git', 'rebase', '--abort'], false), /autofix/);
  assert.match(checkCommand(['rm', '-rf', '/'], true), /不在白名单/);
  await assert.rejects(get(tools, 'run_command').run({ argv: ['curl', 'x'] }), /白名单/);
});

test('autofix edits only in main or the session worktree and records actions', async () => {
  const { tools, actions, worktree, root } = fixture(true);
  get(tools, 'edit_file').run({ path: path.join(worktree, 'a.txt'), old: 'world', new: 'doctor' });
  assert.equal(fs.readFileSync(path.join(worktree, 'a.txt'), 'utf8'), 'hello\ndoctor\n');
  // The main checkout is writable too: relative paths are based on it.
  fs.writeFileSync(path.join(root, 'main.js'), 'const a = 1;\n');
  get(tools, 'edit_file').run({ path: 'main.js', old: 'a = 1', new: 'a = 2' });
  assert.equal(fs.readFileSync(path.join(root, 'main.js'), 'utf8'), 'const a = 2;\n');
  // ...but runtime data, sibling worktrees and the .git dir are not.
  fs.mkdirSync(path.join(root, 'chat_history'), { recursive: true });
  fs.writeFileSync(path.join(root, 'chat_history', 's1.json'), '[]');
  assert.throws(() => get(tools, 'edit_file').run({ path: 'chat_history/s1.json', old: '[]', new: 'x' }), /禁止/);
  fs.mkdirSync(path.join(root, '.multicc-worktrees', 'other'), { recursive: true });
  fs.writeFileSync(path.join(root, '.multicc-worktrees', 'other', 'f.js'), 'x');
  assert.throws(() => get(tools, 'edit_file').run({ path: '.multicc-worktrees/other/f.js', old: 'x', new: 'y' }), /禁止/);
  assert.throws(() => get(tools, 'edit_file').run({ path: '../outside.txt', old: 'a', new: 'b' }), /worktree|禁止|只允许/);
  assert.throws(() => get(tools, 'edit_file').run({ path: '.git/config', old: 'a', new: 'b' }), /禁止|不存在|ENOENT/);
  assert.throws(() => get(tools, 'edit_file').run({ path: path.join(worktree, 'a.txt'), old: 'zzz', new: 'b' }), /恰好出现/);
  await get(tools, 'run_command').run({ argv: ['git', 'rebase', '--abort'] });
  assert.deepEqual(actions.map(a => a.kind), ['edit_file', 'edit_file', 'command']);
  await assert.rejects(get(tools, 'kill_process').run({ pid: process.pid }), /拒绝/);
});

const toolDef = [{ name: 'echo', description: 'e', parameters: { type: 'object', properties: {} }, run: a => `got ${a.v}` },
  { name: 'finish', description: 'f', parameters: { type: 'object', properties: {} }, run: () => 'ok' }];

test('doctor reads Responses SSE even when a relay omits or mislabels Content-Type', async t => {
  const http = require('node:http');
  const reply = { output: [{ type: 'function_call', call_id: 'done', name: 'finish', arguments: '{"summary":"ok"}' }] };
  const server = http.createServer((req, res) => {
    req.resume();
    const mode = req.url.slice(1);
    if (mode !== 'missing') res.setHeader('Content-Type', mode === 'sse' ? 'text/event-stream' : 'application/json');
    if (mode === 'json') return res.end(JSON.stringify(reply));
    res.end(`event: response.created\r\ndata: {"type":"response.created"}\r\n\r\n`
      + `event: response.completed\r\ndata: ${JSON.stringify({ type: 'response.completed', response: reply })}\r\n\r\n`);
  });
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  t.after(() => new Promise(resolve => { server.close(resolve); server.closeAllConnections(); }));
  for (const mode of ['missing', 'mislabeled', 'sse', 'json']) {
    const result = await runToolLoop({
      target: { wireApi: 'responses', url: `http://127.0.0.1:${server.address().port}/${mode}`, apiKey: 'test-only' },
      model: 'm', system: 's', user: 'u', tools: toolDef,
    });
    assert.equal(result.finished, true, mode);
    assert.equal(result.report.summary, 'ok', mode);
  }
});

for (const [wire, first, second, expectResultShape] of [
  ['messages',
    { content: [{ type: 'text', text: 'checking' }, { type: 'tool_use', id: 't1', name: 'echo', input: { v: 1 } }] },
    { content: [{ type: 'tool_use', id: 't2', name: 'finish', input: { summary: 'done', rootCause: 'x' } }] },
    msgs => msgs.at(-1).content[0].type === 'tool_result'],
  ['chat_completions',
    { choices: [{ message: { role: 'assistant', content: '', tool_calls: [{ id: 'c1', function: { name: 'echo', arguments: '{"v":1}' } }] } }] },
    { choices: [{ message: { role: 'assistant', content: '', tool_calls: [{ id: 'c2', function: { name: 'finish', arguments: '{"summary":"done","rootCause":"x"}' } }] } }] },
    msgs => msgs.some(m => m.role === 'tool' && m.content === 'got 1')],
  ['responses',
    { output: [{ type: 'function_call', call_id: 'r1', name: 'echo', arguments: '{"v":1}' }] },
    { output: [{ type: 'function_call', call_id: 'r2', name: 'finish', arguments: '{"summary":"done","rootCause":"x"}' }] },
    items => items.some(i => i.type === 'function_call_output' && i.output === 'got 1')],
]) {
  test(`tool loop speaks ${wire}`, async () => {
    const replies = [first, second]; const bodies = [];
    const result = await runToolLoop({ target: { wireApi: wire, url: 'http://x', apiKey: 'k' }, model: 'm', system: 's', user: 'u', tools: toolDef,
      post: async (_t, body) => { bodies.push(JSON.parse(JSON.stringify(body))); return replies.shift(); } });
    assert.equal(result.finished, true);
    assert.equal(result.report.summary, 'done');
    const history = bodies[1].messages || bodies[1].input;
    assert.ok(expectResultShape(history), JSON.stringify(history));
  });
}

test('tool loop has no turn cap by default and trims old tool output', async () => {
  let n = 0; const bodies = [];
  const result = await runToolLoop({ target: { wireApi: 'chat_completions', url: 'http://x', apiKey: 'k' }, model: 'm', system: 's', user: 'u',
    tools: [{ name: 'big', description: 'b', parameters: { type: 'object', properties: {} }, run: () => 'x'.repeat(5000) }, toolDef[1]],
    post: async (_t, body) => {
      bodies.push(JSON.parse(JSON.stringify(body))); n++;
      const call = n < 40 ? { id: `c${n}`, function: { name: 'big', arguments: '{}' } } : { id: 'f', function: { name: 'finish', arguments: '{"summary":"s","rootCause":"r"}' } };
      return { choices: [{ message: { content: '', tool_calls: [call] } }] };
    } });
  assert.equal(result.finished, true);
  assert.equal(result.turns, 40, 'ran well past the old 14-turn cap');
  const tools = bodies.at(-1).messages.filter(m => m.role === 'tool');
  assert.ok(tools.slice(0, 5).every(m => m.content.length < 400), 'old output is trimmed');
  assert.equal(tools.at(-1).content.length, 5000, 'recent output stays whole');
});

test('tool loop reports unknown tools back to the model and stops at maxTurns', async () => {
  const seen = [];
  const result = await runToolLoop({ target: { wireApi: 'chat_completions', url: 'http://x', apiKey: 'k' }, model: 'm', system: 's', user: 'u', tools: toolDef, maxTurns: 2,
    post: async (_t, body) => { seen.push(body); return { choices: [{ message: { content: '', tool_calls: [{ id: 'n', function: { name: 'nope', arguments: '{}' } }] } }] }; } });
  assert.equal(result.exhausted, true);
  assert.match(seen[1].messages.at(-1).content, /未知工具/);
});

test('session doctor diagnoses from the session worktree and exposes the report to its host port', async t => {
  const { tools: _ignore, ...fx } = fixture(false);
  t.after(() => fs.rmSync(fx.root, { recursive: true, force: true }));
  const gitCalls = [];
  const doctor = createDoctorService({
    getSession: id => (id === 's1' ? { id: 's1', worktreePath: fx.worktree } : null), loadHistory: () => [], cwdOf: () => fx.worktree,
    resolveTarget: () => ({ target: { wireApi: 'messages', url: 'http://x', apiKey: 'k' }, model: 'm' }),
    repoRoot: fx.root, dataDir: fx.root, logDirs: [], exec: async (argv, cwd) => {
      gitCalls.push({ argv, cwd });
      return { code: 0, stdout: '## multicc/s1', stderr: '' };
    },
    loop: async ({ user, tools, system }) => {
      assert.match(user, /Preliminary snapshot/);
      assert.match(user, /## multicc\/s1/);
      assert.match(system, /queueState=completed records the latest queue work settlement/);
      assert.ok(!tools.some(t => t.name === 'edit_file'));
      return { finished: true, turns: 2, report: { summary: 'ok', rootCause: 'stale lock' } };
    },
  });
  const missing = doctor.start({ sessionId: 'nope', autofix: false });
  assert.equal(missing.status, 404);
  const started = doctor.start({ sessionId: 's1', autofix: false });
  assert.ok(started.runId);
  await new Promise(r => setTimeout(r, 30));
  const run = doctor.get(started.runId);
  assert.equal(run.status, 'done');
  assert.equal(run.report.rootCause, 'stale lock');
  assert.deepEqual(gitCalls, [{ argv: ['git', 'status', '--short', '--branch'], cwd: fx.worktree }]);
});

test('service refuses politely when Aux is unavailable', () => {
  const doctor = createDoctorService({ getSession: () => ({}), resolveTarget: () => { throw new Error('Aux Provider 不可用'); } });
  const out = doctor.start({ sessionId: 's1' });
  assert.equal(out.ok, false); assert.equal(out.status, 503);
});

test('chat button polls the run and posts one readable report', async () => {
  const { create } = require('../public/chat-doctor');
  const msgs = []; const calls = [];
  let polls = 0;
  const fetchStub = async (url, init) => {
    calls.push([url, init && init.body]);
    if (init && init.method === 'POST') return { ok: true, json: async () => ({ runId: 'doc_1' }) };
    polls++;
    const run = polls < 2 ? { status: 'running', events: [{ type: 'tool', name: 'tail_file' }] }
      : { status: 'done', autofix: true, actions: [{ kind: 'remove_lock', detail: 'x' }], events: [{ type: 'tool', name: 'tail_file' }], report: { summary: 'S', rootCause: 'R', nextSteps: ['restart'] } };
    return { ok: true, json: async () => ({ run }) };
  };
  const doc = { getElementById: () => null };
  const doctor = create({ document: doc, translate: (k, v) => k + JSON.stringify(v || {}), fetch: fetchStub, sleep: async () => {}, getSessionName: () => 's 1', addSystemMsg: m => msgs.push(m), withToken: u => u });
  const out = await doctor.diagnose({ autofix: true });
  assert.equal(out.ok, true);
  assert.match(calls[0][0], /sessions\/s%201\/doctor/);
  assert.equal(JSON.parse(calls[0][1]).autofix, true);
  assert.match(msgs.at(-1), /doctorRootCause\{"cause":"R"\}[\s\S]*remove_lock[\s\S]*restart/);
});

test('offer() puts one diagnose button on an abnormal output and reuses the same flow', () => {
  const { create } = require('../public/chat-doctor');
  const children = [];
  const el = { appendChild: c => children.push(c), querySelector: sel => children.find(c => sel === '.doctor-offer' && c.className === 'doctor-offer') || null };
  const makeBtn = () => ({ listeners: {}, style: {}, addEventListener(t, f) { this.listeners[t] = f; } });
  const doctor = create({ document: { getElementById: () => null, createElement: makeBtn }, translate: k => k, fetch: async () => ({ ok: false, json: async () => ({ error: 'x' }) }),
    getSessionName: () => 's1', addSystemMsg: () => {}, withToken: u => u });
  const button = doctor.offer(el);
  assert.equal(button.textContent, 'doctorOffer');
  assert.equal(doctor.offer(el), null, 'no duplicate button on the same element');
  assert.equal(doctor.offer(null), null);
});

function serviceWith(report, { draftTitle } = {}) {
  const fx = fixture(false);
  const home = os.homedir();
  const doctor = createDoctorService({
    getSession: id => (id === 's1' ? { id: 's1', cli: 'claude', worktreePath: fx.worktree } : null), loadHistory: () => [], cwdOf: () => fx.worktree,
    resolveTarget: () => ({ target: { wireApi: 'messages', url: 'http://x', apiKey: 'k' }, model: 'm' }),
    repoRoot: fx.root, dataDir: fx.root, logDirs: [], exec: async () => ({ code: 0, stdout: '', stderr: '' }),
    loop: async ({ tools }) => {
      if (draftTitle) await tools.find(t => t.name === 'propose_issue').run({ title: draftTitle, body: `卡在 ${home}/x，token=sk-abcdefghijklmnopqrstuvwx` });
      return { finished: true, turns: 3, report };
    },
  });
  return doctor;
}
const settle = async (doctor) => {
  const { runId } = doctor.start({ sessionId: 's1' });
  await new Promise(r => setTimeout(r, 30));
  return doctor.get(runId);
};

test('unsolved run gets a scrubbed GitHub issue draft with a prefilled url, solved run does not', async () => {
  const unsolved = await settle(serviceWith({ summary: '卡死', rootCause: '未确认', fixed: false }, { draftTitle: `标题 ${os.homedir()}` }));
  assert.ok(unsolved.issue, 'issue offered');
  assert.equal(unsolved.issue.repo, 'lsjwzh/MultiCC');
  assert.ok(unsolved.issue.url.startsWith('https://github.com/lsjwzh/MultiCC/issues/new?title='));
  assert.ok(!unsolved.issue.body.includes(os.homedir()) && !unsolved.issue.title.includes(os.homedir()), 'home path scrubbed');
  assert.ok(!/sk-abcdefghijklmnopqrstuvwx/.test(unsolved.issue.body + unsolved.issue.url), 'credentials scrubbed');
  assert.match(unsolved.issue.body, /环境（自动附带）/);
  assert.equal(unsolved.issueDraft, undefined, 'raw draft is not exposed');
  const fallback = await settle(serviceWith({ summary: '没修好', rootCause: '未确认', evidence: ['日志里有 ERR'] }));
  assert.match(fallback.issue.body, /## 现象[\s\S]*没修好[\s\S]*日志里有 ERR/, 'auto-built when the model gave no draft');
  const solved = await settle(serviceWith({ summary: 'ok', rootCause: 'lock', fixed: true }));
  assert.equal(solved.issue, undefined);
});

test('issue button asks for confirmation before anything opens', async () => {
  const { create } = require('../public/chat-doctor');
  const makeBtn = () => ({ style: {}, listeners: {}, addEventListener(t, f) { this.listeners[t] = f; } });
  const opened = []; const msgs = []; const el = { appendChild(c) { this.btn = c; } };
  const issue = { repo: 'o/r', title: 'T', body: 'B', url: 'https://github.com/o/r/issues/new?title=T', truncated: false };
  let answer = false;
  const doctor = create({ document: { getElementById: () => null, createElement: makeBtn }, translate: (k, v) => k + JSON.stringify(v || {}),
    getSessionName: () => 's1', addSystemMsg: m => msgs.push(m), withToken: u => u, confirm: async () => answer, open: u => opened.push(u) });
  const btn = doctor.offerIssue(el, issue);
  const ev = { preventDefault() {}, stopPropagation() {} };
  await btn.listeners.click(ev);
  assert.deepEqual(opened, [], 'declined: nothing opens');
  answer = true;
  await btn.listeners.click(ev);
  assert.deepEqual(opened, [issue.url]);
  assert.match(msgs.at(-1), /doctorIssueOpened/);
});

function fakeDocument() {
  class El {
    constructor(tag) {
      this.tagName = tag; this.children = []; this.textContent = ''; this.className = '';
      const classes = new Set();
      this.classList = {
        set: classes,
        add: (...names) => names.forEach(name => classes.add(name)),
        toggle: (name, force) => force ? classes.add(name) : classes.delete(name),
      };
    }
    appendChild(child) { this.children.push(child); return child; }
    remove() { this.removed = true; }
    setAttribute(name, value) { this.attributes = { ...(this.attributes || {}), [name]: value }; }
    addEventListener() {}
    find(predicate) { return this.children.find(predicate) || null; }
  }
  const body = new El('body');
  return { body, createElement: tag => new El(tag), getElementById: () => null, El };
}

test('diagnosis progress streams into one small panel, only the report reaches the chat', async () => {
  const { create } = require('../public/chat-doctor');
  const doc = fakeDocument();
  const msgs = [];
  let polls = 0;
  const fetchStub = async (url, init) => {
    if (init && init.method === 'POST') return { ok: true, json: async () => ({ runId: 'doc_1' }) };
    polls++;
    const run = polls < 2
      ? { status: 'running', events: [{ type: 'tool', name: 'run_command' }, { type: 'tool', name: 'tail_file' }] }
      : { status: 'done', events: [{ type: 'tool', name: 'run_command' }, { type: 'tool', name: 'tail_file' }], report: { summary: 'S', rootCause: 'R' } };
    return { ok: true, json: async () => ({ run }) };
  };
  const doctor = create({ document: doc, translate: (k, v) => k + JSON.stringify(v || {}), fetch: fetchStub, sleep: async () => {},
    getSessionName: () => 's1', addSystemMsg: m => msgs.push(m), withToken: u => u });
  await doctor.diagnose();

  const panel = doc.body.find(el => el.id === 'doctor-process-panel');
  assert.ok(panel, 'a floating panel is created');
  assert.deepEqual(panel.classList.set.has('done'), true);
  const body = panel.find(el => el.className === 'doctor-panel-body');
  assert.equal(body.children.length, 2, 'start line + one tool batch line');
  assert.match(body.children[1].textContent, /tail_file/);
  assert.equal(msgs.length, 1, 'progress never becomes chat messages');
  assert.match(msgs[0], /doctorReportDone/);
});

// Independent frozen service oracle: only IO tools/HTTP are shared ports.
test('native doctor lifecycle matches the frozen service with synthetic IO', async t => {
  const legacy = require('./helpers/frozen-batch35-platform/load').loadFile(require.resolve('./helpers/frozen-batch30/doctor-service')).createDoctorService;
  const root = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'doctor-native-')));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  async function scenario(create, mode) {
    let clock = 10;
    const trace = [];
    let entered;
    const ready = new Promise(resolve => { entered = resolve; });
    const service = create({
      getSession: id => id === 'missing' ? null : { id, cli: 'claude' },
      loadHistory: () => { if (mode === 'snapshot-error') throw new Error('history unavailable'); return []; },
      cwdOf: () => root, repoRoot: root, dataDir: root, logDirs: [],
      now: () => ++clock,
      resolveTarget: () => { if (mode === 'refuse') throw new Error('offline'); return { target: {}, model: 'm' }; },
      exec: async argv => { trace.push(argv); return { code: 0, stdout: 'clean', stderr: '' }; },
      onChange: run => trace.push([run.status, run.events.length, run.actions.length]),
      loop: async args => {
        const system = args.system.replace(/^- (?:Diagnose the session repository|queueState=completed).*\n/gm, '');
        trace.push([args.user, system, args.maxTurns, args.timeoutMs]);
        entered();
        if (mode === 'cancel') await new Promise((resolve, reject) => {
          args.signal.addEventListener('abort', () => { const e = new Error('cancel'); e.cancelled = true; reject(e); });
        });
        if (mode === 'error') throw new Error('e'.repeat(400));
        for (let i = 0; i < 405; i++) args.onEvent({ type: 'tool', name: i % 2 ? 'chat_tail' : 'session_info', at: -1 });
        if (mode === 'draft') await args.tools.find(t => t.name === 'propose_issue').run({ title: '标题'.repeat(100), body: `${os.homedir()}/x token=sk-abcdefghijklmnopqrstuvwxyz\n` + '正文'.repeat(11000) });
        return { finished: mode !== 'incomplete', turns: 7, ...(mode === 'fallback' ? { text: 'fallback' } : { report: { summary: '结论', rootCause: '未知', fixed: mode === 'fixed', evidence: ['证据'], nextSteps: ['步骤'] } }) };
      },
    });
    assert.equal(Object.isFrozen(service), true);
    assert.equal(service.get('absent'), null);
    assert.equal(service.cancel('absent'), false);
    const missing = service.start({ sessionId: 'missing' });
    const started = service.start({ sessionId: 's1', note: '备注'.repeat(300), autofix: true });
    if (!started.ok) return { missing, started };
    const duplicate = service.start({ sessionId: 's1' });
    assert.deepEqual(duplicate, { ok: true, runId: started.runId, reused: true });
    await ready;
    if (mode === 'cancel') assert.equal(service.cancel(started.runId), true);
    let run;
    for (let i = 0; i < 100; i++) {
      run = service.get(started.runId);
      if (run.status !== 'running') break;
      await new Promise(resolve => setImmediate(resolve));
    }
    assert.notEqual(run.status, 'running');
    assert.equal(service.cancel(started.runId), false);
    assert.equal(service.list('s1').length, 1);
    assert.deepEqual(service.list('other'), []);
    assert.equal(run.issueDraft, undefined);
    return { missing, run: { ...run, id: '<id>' }, trace };
  }
  for (const mode of ['fixed', 'draft', 'fallback', 'incomplete', 'snapshot-error', 'error', 'cancel', 'refuse']) {
    assert.deepEqual(await scenario(createDoctorService, mode), await scenario(legacy, mode), mode);
  }
});

test('native doctor retains running entries and trims completed entries only on start', async t => {
  const legacy = require('./helpers/frozen-batch35-platform/load').loadFile(require.resolve('./helpers/frozen-batch30/doctor-service')).createDoctorService;
  const root = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'doctor-retention-')));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  async function scenario(create) {
    const pending = [];
    const service = create({ getSession: id => ({ id }), loadHistory: () => [], cwdOf: () => root,
      repoRoot: root, dataDir: root, resolveTarget: () => ({}),
      exec: async () => ({ code: 0, stdout: '', stderr: '' }),
      loop: () => new Promise(resolve => pending.push(resolve)),
    });
    const ids = Array.from({ length: 52 }, (_, i) => service.start({ sessionId: `s${i}` }).runId);
    for (let i = 0; i < 100 && pending.length < 52; i++) await new Promise(resolve => setImmediate(resolve));
    assert.equal(pending.length, 52);
    assert.ok(service.get(ids[0]), 'active runs are never evicted');
    pending.forEach(resolve => resolve({ finished: true, turns: 1, report: { fixed: true } }));
    for (let i = 0; i < 100 && service.get(ids[51]).status === 'running'; i++) await new Promise(resolve => setImmediate(resolve));
    assert.ok(service.get(ids[0]), 'completion itself does not trim');
    service.start({ sessionId: 'new' });
    return { retained: ids.map(id => !!service.get(id)), list: service.list().map(r => r.sessionId) };
  }
  assert.deepEqual(await scenario(createDoctorService), await scenario(legacy));
});

test('doctor awaits each filesystem search before sending tool results', async t => {
  const { tools, root, worktree } = fixture(false);
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const events = [];
  const replies = [];
  const result = await runToolLoop({
    target: { wireApi: 'chat_completions', apiKey: 'fixture' },
    model: 'fixture', system: '', user: '', tools: [get(tools, 'search_text')], maxTurns: 2,
    onEvent(event) {
      if (event.type === 'tool' || event.type === 'result') events.push([event.type, event.name]);
    },
    async post(_target, request) {
      const outputs = request.messages.filter(m => m.role === 'tool');
      replies.push(outputs.map(m => [m.tool_call_id, m.content]));
      if (replies.length === 2) return { choices: [{ message: { content: 'done' } }] };
      const calls = ['hello', 'world'].map(pattern => ({
        id: pattern, type: 'function',
        function: { name: 'search_text', arguments: JSON.stringify({ pattern, path: worktree }) },
      }));
      return { choices: [{ message: { role: 'assistant', content: '', tool_calls: calls } }] };
    },
  });
  assert.equal(result.text, 'done');
  assert.deepEqual(replies, [[], [['hello', 'a.txt:1: hello'], ['world', 'a.txt:2: world']]]);
  assert.deepEqual(events, [
    ['tool', 'search_text'], ['result', 'search_text'], ['tool', 'search_text'], ['result', 'search_text'],
  ]);
});

// Batch 34: the oracle is the byte-for-byte pre-migration tool belt. It must
// never load the native implementation (including through the frozen service).
test('doctor tools retain the frozen API, metadata, redaction and command policy', () => {
  const native = require('../src/native/binding').doctorTools;
  const legacy = require('./helpers/frozen-batch34/doctor-tools');
  assert.equal(require('node:crypto').createHash('sha256').update(fs.readFileSync(
    path.join(__dirname, 'helpers/frozen-batch34/doctor-tools.js'))).digest('hex'),
  'cdbe28158a5e99301472edbc43c8064f513c7b2b34bc7e09acc8bcd432af9b9a');
  for (const value of [undefined, null, 1, 'Bearer abcdefghijklmnop', 'token="abcdefgh1234"',
    'sk-abcdefghijklmnop', 'password=abcdefghi, api_key: abcdefghijk', '😀'.repeat(160)]) {
    assert.equal(native.redact(value), legacy.redact(value));
    assert.deepEqual(native.redactObject(value), legacy.redactObject(value));
  }
  const obj = { token: 'x', nested: { ordinary: 'token=123456789', list: Array(25).fill('ok') },
    long: 'token=123456789' + 'x'.repeat(350), deep: { a: { b: { c: { d: { token: 'unchanged' } } } } } };
  assert.deepEqual(native.redactObject(obj), legacy.redactObject(obj));
  for (const argv of [null, [], ['git'], [1], ['git', 'status'], ['git', 'remote', 'add'],
    ['git', '--output=x', 'diff'], ['git', 'worktree', 'list'], ['git', 'stash', 'list'],
    ['git', 'merge', '--abort'], ['git', 'worktree', 'prune', '--expire', 'now'],
    ['node', '--check', 'x'], ['node', '--check', 'x', 'y'], ['ps', '-ef'], ['curl', 'x']]) {
    for (const autofix of [false, true]) assert.equal(native.checkCommand(argv, autofix), legacy.checkCommand(argv, autofix));
  }
});

test('native doctor tools match frozen IO, order, scan bounds and synchronous input errors', async t => {
  const native = require('../src/native/binding').doctorTools;
  const legacy = require('./helpers/frozen-batch34/doctor-tools');
  const root = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'doctor-tools-diff-')));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const wt = path.join(root, 'wt'); fs.mkdirSync(wt);
  const scan = path.join(wt, 'scan'); fs.mkdirSync(scan);
  fs.writeFileSync(path.join(scan, 'a.txt'), '😀 lead\nMATCH token=abcdefghijk\nline 3\n');
  fs.writeFileSync(path.join(scan, 'b.txt'), Array(90).fill('MATCH word word').join('\n'));
  fs.writeFileSync(path.join(scan, '.env'), 'MATCH secret');
  fs.writeFileSync(path.join(scan, 'access-token.json'), 'MATCH secret');
  fs.writeFileSync(path.join(scan, 'large.txt'), 'x'.repeat(1024 * 1024 + 1) + 'MATCH');
  for (const dir of ['.git', 'node_modules']) { fs.mkdirSync(path.join(scan, dir)); fs.writeFileSync(path.join(scan, dir, 'x'), 'MATCH'); }
  fs.symlinkSync(path.join(scan, 'a.txt'), path.join(scan, 'alias.txt'));
  let deep = scan;
  for (let i = 0; i < 10; i++) { deep = path.join(deep, 'deep'); fs.mkdirSync(deep); fs.writeFileSync(path.join(deep, 'x'), 'DEPTH'); }
  const deps = { sessionId: 's', getSession: id => id === 's' ? { id, worktreePath: wt, token: 'secret' } : null,
    loadHistory: () => [{ role: 'assistant', error: true, taskType: 'x', content: { token: 'abcdefghijk' } },
      { role: 'user', content: 'hello' }], cwdOf: () => wt, repoRoot: root, dataDir: root, now: () => 123 };
  for (const autofix of [false, true]) {
    const a = native.createDoctorTools({ ...deps, autofix });
    const b = legacy.createDoctorTools({ ...deps, autofix });
    const metadata = kit => kit.tools.map(({ run, ...definition }) => definition);
    assert.deepEqual(metadata(a), metadata(b));
    for (const [name, args] of [['session_info', {}], ['session_info', { sessionId: 'missing' }],
      ['chat_tail', { count: 1 }], ['list_dir', { path: scan }],
      ['read_file', { path: path.join(scan, 'a.txt'), offset: 0.5, limit: 2 }],
      ['tail_file', { path: path.join(scan, 'a.txt'), filter: '(?<=MA)TCH', lines: 1 }],
      ['search_text', { path: scan, pattern: '(word) \\1|MATCH' }],
      ['search_text', { path: scan, pattern: 'DEPTH' }], ['search_text', { path: scan, pattern: '^absent$' }],
      ['search_text', { path: path.join(scan, 'a.txt'), pattern: '.' }], ['finish', {}]]) {
      const actual = get(a.tools, name).run(args);
      if (name === 'search_text') assert.ok(actual instanceof Promise, 'production scan is asynchronous');
      else assert.ok(!(actual instanceof Promise), `${name} stays synchronous`);
      assert.deepEqual(await actual, await get(b.tools, name).run(args), `${name} ${JSON.stringify(args)}`);
    }
    for (const [name, args] of [['read_file', { path: '' }], ['read_file', { path: '/etc/hosts' }],
      ['read_file', { path: path.join(scan, '.env') }], ['search_text', { path: scan, pattern: '[' }],
      ['search_text', { path: '/etc/hosts', pattern: '[' }], ['propose_issue', { title: '' }]]) {
      let error; try { get(b.tools, name).run(args); } catch (e) { error = e; }
      assert.ok(error); assert.throws(() => get(a.tools, name).run(args), e => e.message === error.message);
    }
  }
});

test('native doctor autofix preserves backups, failed-write audit and async process sequencing', async t => {
  const native = require('../src/native/binding').doctorTools;
  const legacy = require('./helpers/frozen-batch34/doctor-tools');
  const root = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'doctor-write-diff-')));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const wt = path.join(root, 'wt'), backup = path.join(root, 'backup');
  fs.mkdirSync(wt); fs.mkdirSync(path.join(root, '.git'));
  async function scenario(api) {
    const trace = [], drafts = [];
    fs.writeFileSync(path.join(root, 'main.js'), 'alpha beta');
    fs.writeFileSync(path.join(root, '.git/index.lock'), 'lock');
    const kit = api.createDoctorTools({ sessionId: 's', getSession: () => ({ worktreePath: wt }),
      loadHistory: () => [], repoRoot: root, dataDir: root, autofix: true, now: () => 17,
      backupDir: backup, onIssueDraft: draft => drafts.push(draft),
      exec: async (argv, cwd) => { trace.push([argv, cwd]);
        if (argv[0] === 'lsof') return { stdout: 'n/elsewhere', stderr: '', code: 0 };
        return { code: 0, stdout: argv[1] === 'rev-parse' ? '.git\n' : '', stderr: '' }; },
    });
    const run = (name, args) => get(kit.tools, name).run(args);
    assert.throws(() => run('edit_file', { path: 'main.js', old: 'missing', new: 'x' }), /恰好出现/);
    assert.equal(kit.actions.length, 0);
    assert.equal(run('edit_file', { path: 'main.js', old: 'alpha', new: '$&literal' }), 'ok');
    assert.equal(fs.readFileSync(path.join(backup, '17-main.js'), 'utf8'), 'alpha beta');
    assert.equal(fs.readFileSync(path.join(root, 'main.js'), 'utf8'), '$&literal beta');
    // Backup failure must happen before writing and before appending an action.
    fs.rmSync(backup, { recursive: true, force: true }); fs.writeFileSync(backup, 'not a directory');
    assert.throws(() => run('edit_file', { path: 'main.js', old: 'beta', new: 'changed' }));
    assert.equal(fs.readFileSync(path.join(root, 'main.js'), 'utf8'), '$&literal beta');
    assert.equal(kit.actions.length, 1); fs.unlinkSync(backup);
    await run('run_command', { argv: ['git', 'merge', '--abort'], where: 'session' });
    await assert.rejects(run('kill_process', { pid: process.pid }), /拒绝/);
    await assert.rejects(run('kill_process', { pid: 2147483000 }), /cwd/);
    const removed = await run('remove_stale_git_lock', {});
    assert.equal(fs.existsSync(path.join(root, '.git/index.lock')), false);
    assert.equal(await run('remove_stale_git_lock', {}), '没有 index.lock');
    run('propose_issue', { title: 7, body: 'draft' });
    return { actions: kit.actions, trace, drafts, removed };
  }
  assert.deepEqual(await scenario(native), await scenario(legacy));
});

test('doctor tool retirement has native ownership and no production legacy dependency', () => {
  const repo = path.join(__dirname, '..');
  assert.equal(fs.existsSync(path.join(repo, 'src/doctor/tools.js')), false);
  const rust = fs.readFileSync(path.join(repo, 'native/addon/src/doctor_tools.rs'), 'utf8');
  assert.match(rust, /pub fn doctor_tools_api/);
  assert.match(rust, /fn guard_write/);
  assert.match(rust, /fn search_next/);
  assert.match(rust, /get\(c"promises"\)/);
  const ports = fs.readFileSync(path.join(repo, 'native/addon/src/host_bridge_ports/management.rs'), 'utf8');
  assert.match(ports, /expose_lazy\(p, expose, "doctorTools"/);
  assert.match(ports, /"createTools",\s*b\.get\(c"doctorTools"\)\?\s*\.get\(c"createDoctorTools"\)\?/);
  assert.doesNotMatch(ports, /require\(['"].*doctor\/tools/);
  assert.ok(fs.readFileSync(path.join(repo, 'src/native/binding.js'), 'utf8').split('\n').length - 1 <= 3000);
});

test('doctor transport settles a pre-aborted request without an unhandled socket error', async t => {
  const http = require('node:http');
  const { postJson } = require('../src/native/binding').doctorLlmLoop;
  let requests = 0;
  const server = http.createServer((_request, response) => { requests++; response.end('{}'); });
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  t.after(() => new Promise(resolve => server.close(resolve)));
  const signal = AbortSignal.abort();
  const url = 'http://127.0.0.1:' + server.address().port;
  await assert.rejects(postJson({ url }, {}, {}, 1000, signal), { message: 'cancelled', cancelled: true });
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(requests, 0);
});

// Independent pre-retirement oracle, with only its binding import relocated.
test('doctor loop adapters preserve history identity, wire DTOs and UTF-16 compaction', () => {
  const current = require('../src/native/binding').doctorLlmLoop;
  const previous = require('./helpers/frozen-batch34/doctor-llm-loop');
  const frozen = fs.readFileSync(path.join(__dirname, 'helpers/frozen-batch34/doctor-llm-loop.js'), 'utf8')
    .replace("require('../../../src/native/binding')", "require('../native/binding')");
  assert.equal(require('node:crypto').createHash('sha256').update(frozen).digest('hex'),
    '3f1428e477268dc181f06282b6e9a30098c1426befc946148a01a75eeb7cfb46');
  for (const wire of Object.keys(previous.ADAPTERS)) {
    function scenario(api) {
      const a = api.ADAPTERS[wire]('m', 's', toolDef, 'u');
      const before = a.request();
      const out = [];
      for (let i = 0; i < 12; i++) {
        const response = wire === 'messages'
          ? { content: [{ type: 'text', text: 'a' }, { type: 'text', text: 'b' }, { type: 'tool_use', id: i, name: 'echo', input: i % 2 ? '{bad' : { v: i } }] }
          : wire === 'responses'
            ? { output: [{ type: 'reasoning', id: 'drop' }, { type: 'message', content: [{ type: 'output_text', text: 'a' }] }, { type: 'function_call', call_id: i, name: 'echo', arguments: 'null' }] }
            : { choices: [{ message: { content: [{ text: 'a' }, { text: 'b' }], tool_calls: [{ id: i, function: { name: 'echo', arguments: '{bad' } }] } }] };
        out.push(a.absorb(response));
        a.addResults([{ id: i, output: '😀'.repeat(500), error: i % 2 === 0 }]);
        a.compact();
      }
      assert.equal(before.messages || before.input, a.request().messages || a.request().input);
      return { headers: a.headers('key'), request: a.request(), out };
    }
    assert.deepEqual(scenario(current), scenario(previous), wire);
  }
});

test('doctor loop frozen differential covers serial tools, finish ordering and rejected continuations', async () => {
  const legacy = require('./helpers/frozen-batch34/doctor-llm-loop').runToolLoop;
  async function scenario(run, mode) {
    const events = [], sent = [], trace = [];
    const options = {
      target: { wireApi: 'chat_completions', apiKey: 'key' }, model: 'm', system: 's', user: 'u', maxTurns: 2,
      tools: [{ name: 'async', async run(a) { trace.push(['start', a]); await Promise.resolve(); trace.push('end'); return { unicode: '😀', value: 1 }; } },
        { name: 'bad', run() { throw new Error('tool failure'); } },
        { name: 'undefined', run() {} }],
      onEvent(e) { events.push(e); if (mode === 'event-error' && e.type === 'result') throw new Error('event failed'); },
      async post(_t, body, headers, timeout, signal) {
        sent.push(JSON.parse(JSON.stringify({ body, headers, timeout, signal })));
        if (mode === 'post-error') throw new Error('transport failed');
        if (mode === 'no-calls') return { choices: [{ message: { content: 'done' } }] };
        const names = mode === 'undefined' ? ['undefined'] : ['async', 'bad', 'missing', 'finish', 'async'];
        return { choices: [{ message: { content: 'thinking', tool_calls: names.map((name, i) => ({ id: String(i), function: { name,
          arguments: name === 'finish' ? (mode === 'falsy-report' ? 'null' : '{"summary":"done"}') : '{"v":1}' } })) } }] };
      },
    };
    if (mode === 'negative') options.maxTurns = -1;
    if (mode === 'unsupported') options.target.wireApi = 'bad';
    if (mode === 'model') options.model = '';
    let result, error;
    const promise = run(options);
    assert.ok(promise instanceof Promise);
    try { result = await promise; } catch (e) { error = { name: e.name, message: e.message }; }
    return { result, error, sent, events, trace };
  }
  for (const mode of ['normal', 'falsy-report', 'post-error', 'event-error', 'no-calls', 'negative', 'unsupported', 'model', 'undefined']) {
    assert.deepEqual(await scenario(runToolLoop, mode), await scenario(legacy, mode), mode);
  }
});

test('doctor HTTP port retains errors, limits, timeout and cancellation against frozen transport', async t => {
  const http = require('node:http');
  const current = require('../src/native/binding').doctorLlmLoop;
  const previous = require('./helpers/frozen-batch34/doctor-llm-loop');
  const server = http.createServer((req, res) => {
    req.resume();
    if (req.url === '/wait') return;
    if (req.url === '/large') return res.end('x'.repeat(16 * 1024 * 1024 + 1));
    if (req.url === '/disconnect') { res.write('partial'); return setImmediate(() => res.destroy()); }
    if (req.url === '/http') { res.statusCode = 502; return res.end('bad\nrelay'); }
    if (req.url === '/error') { res.statusCode = 400; return res.end('{"error":{"message":"denied"}}'); }
    if (req.url === '/api-error') return res.end('{"error":{"message":"api failure"}}');
    res.end('{bad');
  });
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  t.after(() => new Promise(resolve => { server.close(resolve); server.closeAllConnections(); }));
  async function scenario(api, mode) {
    const controller = new AbortController();
    const abortTimer = mode === 'abort' ? setTimeout(() => controller.abort(), 10) : null;
    const target = { wireApi: 'responses', url: mode === 'url' ? 'invalid' : `http://127.0.0.1:${server.address().port}/${mode === 'abort' ? 'wait' : mode}` };
    try { return await api.postJson(target, {}, {}, mode === 'wait' ? 20 : 2000, controller.signal); }
    catch (e) { return { message: e.message, cancelled: e.cancelled }; }
    finally { if (abortTimer) clearTimeout(abortTimer); }
  }
  for (const mode of ['url', 'http', 'error', 'api-error', 'large', 'disconnect', 'wait', 'abort', 'invalid-json']) {
    assert.deepEqual(await scenario(current, mode), await scenario(previous, mode), mode);
  }
});

test('doctor loop retirement keeps native owner, packaged transport and write anchors', () => {
  const repo = path.join(__dirname, '..');
  assert.equal(fs.existsSync(path.join(repo, 'src/doctor/llm-loop.js')), false);
  const rust = fs.readFileSync(path.join(repo, 'native/addon/src/doctor_llm_loop.rs'), 'utf8');
  for (const anchor of ['pub fn doctor_llm_loop_api', 'fn next_call', 'fn compact', 'fn absorb', 'fn decode']) assert.ok(rust.includes(anchor));
  const ports = fs.readFileSync(path.join(repo, 'native/addon/src/host_bridge_ports/management.rs'), 'utf8');
  assert.match(ports, /expose_lazy\(p, expose, "doctorLlmLoop"/);
  assert.match(ports, /\("loop", b\.get\(c"doctorLlmLoop"\)\?\.get\(c"runToolLoop"\)\?\)/);
  assert.doesNotMatch(ports, /require\(['"].*doctor\/llm-loop/);
  assert.equal(fs.existsSync(path.join(repo, 'src/native/doctor-http-ports.js')), false);
  assert.match(fs.readFileSync(path.join(repo, 'native/addon/src/runtime_bridge_ports/doctor.rs'), 'utf8'), /fn post</);
  const inventory = JSON.parse(fs.readFileSync(path.join(repo, 'governance/runtime-write-inventory.json')));
  function check(value) {
    if (!value || typeof value !== 'object') return;
    if (value.id === 'doctor-autofix-files') for (const source of value.sources) {
      assert.ok(fs.readFileSync(path.join(repo, source.file), 'utf8').includes(source.anchor));
    }
    Object.values(value).forEach(check);
  }
  check(inventory);
});

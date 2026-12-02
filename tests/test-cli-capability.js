'use strict';

// The transport/lifecycle split is only real if it has one home. These tests lock
// the table itself and then lock the thing that actually rots: an inline
// `['claude', 'claude-exp']` array reappearing at a call site and quietly becoming
// a second, differently-maintained answer to "which lane is this CLI in".

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

test('server CLI availability excludes aliases and refreshes executable probes', () => {
  const { hostClientChatClis, hostCliAvailability } = require('../src/native/binding').getNative();
  const supported = ['claude', 'claude-exp', 'codex'];
  const clis = hostClientChatClis(supported, cli => cli === 'claude-exp');
  assert.deepEqual(clis, ['claude', 'codex']);
  assert.ok(Object.isFrozen(clis));
  assert.equal(supported.length, 3);
  const seed = { codex: 'old-codex' };
  let executable = 'old-codex';
  let bundled = null;
  let relay = false;
  const summary = hostCliAvailability({
    clis, isWindows: false, seed, bundledClaudeCodeBinary: () => bundled,
    providers: { hasCliRelayProvider(cli) { assert.equal(cli, 'claude'); return relay; } },
    cliCommands: {
      createCommandResolver(options) {
        assert.deepEqual(options, { isWindows: false, seed });
        return () => ({ codex: executable });
      },
      isCommandAvailable(command, options) {
        assert.deepEqual(options, { isWindows: false });
        return command === 'new-codex';
      },
    },
  });
  assert.deepEqual(summary(), { claude: { available: false }, codex: { available: false } });
  executable = 'new-codex';
  relay = true;
  assert.deepEqual(summary(), { claude: { available: true }, codex: { available: true } });
  relay = false;
  bundled = '/bundled/claude';
  assert.equal(summary().claude.available, true);
});

test('server provider lookup uses the registry current adapter and fallback', () => {
  const { hostCliAdapterFor } = require('../src/native/binding').getNative();
  const registry = { get(cli) { assert.equal(this, registry); return cli ?? 'fallback'; } };
  const provider = hostCliAdapterFor(registry);
  assert.equal(provider({ cli: 'codex' }), 'codex');
  assert.equal(provider(undefined), 'fallback');
});

const {
  CAPABILITIES,
  DEFAULT_CAPABILITY,
  DEFAULT_KINDS,
  DISPLAY,
  cancelStopsProcess,
  capabilityOf,
  deprecationOf,
  displayNameOf,
  engineOf,
  isBundled,
  isDeprecated,
  isResident,
  isResidentSession,
  kindsOf,
  lanesOf,
  offersIn,
  protocolFamilyOf,
  protocolOf,
  transportOf,
  updateOf,
} = require('../src/native/binding').cliCapability;

const ROOT = path.join(__dirname, '..');
// The historical shape of the bug. `turn-engine.js` alone spelled it out at four
// sites, and eight files carried their own copy.
const INLINE_LANE = /\[\s*'claude'\s*,\s*'claude-exp'\s*\]/;

function jsFiles(dir) {
  const found = [];
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      if (entry.name === 'node_modules' || entry.name === 'vendor') continue;
      found.push(...jsFiles(full));
    } else if (entry.name.endsWith('.js')) found.push(full);
  }
  return found;
}

test('the table places each CLI in exactly one lane', () => {
  // codex-exp's protocol (app-server) was always long-lived; the bridge now holds
  // that child across turns, so it moved from the per-turn to the resident lane.
  // Nothing about callers changed — only this table and the runtime that owns the
  // resident child. zcode followed the same way: its engine's app-server keeps the
  // session (and the background tasks it runs) alive across turns.
  for (const cli of ['claude', 'claude-exp', 'codex-exp', 'zcode', 'agy']) {
    assert.equal(isResident(cli), true, `${cli} keeps its child across turns`);
    assert.equal(capabilityOf(cli).lifecycle, 'resident');
  }
  for (const cli of ['codex', 'opencode', 'dsh', 'qoder', 'kimi', 'codebuddy', 'gemini', 'grok']) {
    assert.equal(isResident(cli), false, `${cli} is spawned per turn`);
    assert.equal(capabilityOf(cli).lifecycle, 'per-turn');
  }
});

test('a cancel that reaps the child is distinguished from one that interrupts in place', () => {
  // "The runner has stopped" is the child being gone on a lane whose cancel kills
  // it, and merely "no turn in flight" on a lane whose cancel interrupts and
  // keeps the child. Conflating the two either reports a stopped runner that is
  // still running, or waits for a process that is designed to survive.
  assert.equal(cancelStopsProcess('claude'), false, 'the Agent SDK lane interrupts the turn, not the child');
  assert.equal(cancelStopsProcess('codex-exp'), true);
  assert.equal(cancelStopsProcess('zcode'), true);
  assert.equal(cancelStopsProcess('claude-exp'), false, 'the SDK lane interrupts the turn, not the child');
  assert.equal(cancelStopsProcess('codex'), true);
  assert.equal(cancelStopsProcess('not-a-cli'), true, 'the default lane is a per-turn child');
  assert.equal(capabilityOf('claude-exp').cancel, 'turn');
});

test('a session keeps its CLI lane whatever provider it is routed through', () => {
  // This predicate used to narrow the lane: a codex session on a concrete
  // provider leased its CODEX_HOME per attempt, so it had to stay per-turn or a
  // warm child would outlive the credentials it held. Both provider paths now
  // hold a route that outlives the attempt (claude in the rebuilt ANTHROPIC_* env
  // plus a spawn-contract-scoped capability, codex in a session-scoped
  // CODEX_HOME — src/codex/resident-route.js), so routing no longer changes the
  // answer: a resident CLI's session is resident.
  for (const provider of [
    null, '_default_', 'deepseek',
  ]) {
    assert.equal(isResidentSession('codex-exp', { provider }), true,
      `codex-exp stays resident on provider ${provider === null ? '(none)' : provider}`);
  }
  assert.equal(isResidentSession('codex-exp', {}), true, 'no provider recorded yet = the default lane');
  assert.equal(isResidentSession('codex-exp', { provider: 'deepseek', subagent: { providerId: 'kimi' } }), true);
  assert.equal(isResidentSession('codex-exp', { subagent: { providerId: 'kimi' } }), true);
  assert.equal(isResidentSession('claude', { provider: 'zhipu' }), true);
  assert.equal(isResidentSession('claude-exp', { provider: 'zhipu' }), true);
  // Nothing promotes a per-turn CLI into a resident session — the session can no
  // longer widen a lane either, only report the one the CLI is already on.
  assert.equal(isResidentSession('codex', { provider: null }), false);
  assert.equal(isResidentSession('opencode', {}), false);
  assert.equal(isResidentSession(undefined, {}), false);
});

test('an unknown or malformed CLI falls back to the historical per-turn lane', () => {
  for (const cli of [undefined, null, '', '   ', 'not-a-cli', 42]) {
    assert.equal(capabilityOf(cli), DEFAULT_CAPABILITY);
    assert.equal(isResident(cli), false);
    assert.equal(transportOf(cli), 'cli-process');
    assert.equal(protocolOf(cli), 'cli-once');
  }
  assert.deepEqual(DEFAULT_CAPABILITY, { protocol: 'cli-once', lifecycle: 'per-turn', cancel: 'process' });
});

test('CLI names are matched case- and whitespace-insensitively', () => {
  assert.equal(isResident(' Claude-EXP '), true);
  assert.equal(isResident('CLAUDE'), true);
  assert.equal(protocolOf(' Codex-Exp'), 'codex-app-server');
  assert.equal(protocolFamilyOf('CODEX'), 'openai-responses');
});

test('the wire transport names stay the values a minted provider route expects', () => {
  // A route is only accepted for a turn whose transport matches (turn-request.js),
  // so these two strings are a contract with persisted turns, not cosmetics.
  assert.equal(transportOf('claude'), 'claude-stream');
  assert.equal(transportOf('claude-exp'), 'claude-stream');
  assert.equal(transportOf('codex'), 'cli-process');
  assert.equal(transportOf('codex-exp'), 'claude-stream', 'the resident lane is the streaming wire transport');
});

test('the protocol each lane speaks is described, not inferred from the lane', () => {
  assert.equal(protocolOf('claude'), 'claude-stream-sdk');
  assert.equal(protocolOf('claude-exp'), 'claude-stream-sdk', 'the retired id resolves to the same lane');
  assert.equal(protocolOf('codex-exp'), 'codex-app-server');
  assert.equal(protocolOf('codex'), 'codex-exec-json');
  // ACP is a per-turn local agent protocol: the bridge spawns the agent for the
  // turn and exits with it, so opencode/gemini/grok share one lane.
  for (const cli of ['opencode', 'gemini', 'grok']) {
    assert.equal(protocolOf(cli), 'acp', `${cli} rides the ACP bridge`);
    assert.equal(capabilityOf(cli).cancel, 'process');
    assert.equal(cancelStopsProcess(cli), true);
  }
});

test('protocol family answers both spellings and leaves the fallback to the caller', () => {
  assert.equal(protocolFamilyOf('claude-exp'), 'anthropic-messages');
  assert.equal(protocolFamilyOf('claude-exp', 'api'), 'anthropic');
  assert.equal(protocolFamilyOf('codex'), 'openai-responses');
  assert.equal(protocolFamilyOf('codex-exp', 'api'), 'openai_responses');
  assert.equal(protocolFamilyOf('opencode'), null);
  assert.equal(protocolFamilyOf('gemini'), null);
  assert.equal(protocolFamilyOf('grok'), null);
  assert.equal(protocolFamilyOf(undefined), null);
});

test('the one-shot codex lane is marked as the fallback it now is', () => {
  // 2026-09-24：常驻 app-server 车道（id 仍叫 codex-exp）扶正为产品的「Codex」，
  // 一次性 `codex exec`（id 仍叫 codex）退成兜底，计划淘汰。**id 一个都没动** ——
  // 会话记录、Provider 池、路由都存着 id —— 所以「哪条线路在退役、该换成谁」必须是
  // 表里的一列事实，而不是各选择器各自的判断。
  assert.equal(isDeprecated('codex'), true);
  assert.deepEqual(deprecationOf('codex'), { replacedBy: 'codex-exp' });
  assert.equal(isDeprecated('codex-exp'), false, 'the promoted lane is the replacement, not deprecated');
  assert.equal(displayNameOf('codex'), 'Codex');
  assert.equal(displayNameOf('codex-exp'), 'Codex');
  // 角标跟名字走，且不能撞车：两颗 X 落在同一张任务卡上就分不出是哪条车道。
  assert.equal(CAPABILITIES && DISPLAY.codex.shortMark, 'E');
  assert.equal(DISPLAY['codex-exp'].shortMark, 'X');
  for (const cli of Object.keys(CAPABILITIES)) {
    const plan = deprecationOf(cli);
    if (!plan) continue;
    // 指向不存在、指向自己、或指向另一条也在退役的线路，UI 的「该换成 X」就成了假话。
    assert.notEqual(plan.replacedBy, cli);
    assert.ok(DISPLAY[plan.replacedBy], `${cli} names a lane that exists`);
    assert.equal(isDeprecated(plan.replacedBy), false, `${cli} must not point at another dying lane`);
  }
  // 没听说过的 id 没有淘汰计划；判定不该抛错。
  for (const unknown of ['mystery-cli', '', undefined, null]) {
    assert.equal(deprecationOf(unknown), null, `deprecationOf(${String(unknown)})`);
    assert.equal(isDeprecated(unknown), false, `isDeprecated(${String(unknown)})`);
  }
});

test('the chat lanes are the resident ones, and the terminal keeps the native commands', () => {
  // 2026-09-26：两条常驻车道扶正 —— 大字是产品名、小字是它们底下的引擎；两条一次性
  // 车道退出 chat。`claude -p` 那条 chat 车道已删除：`claude` 的 chat 位置由 Agent
  // SDK 常驻车道接替，同一个 id 在终端仍跑 `claude` 可执行文件；`codex` 是
  // `codex exec`，chat 里没有它的位置，但仍留在终端。
  assert.equal(displayNameOf('claude'), 'Claude');
  assert.equal(engineOf('claude'), 'Claude Agent SDK');
  assert.equal(displayNameOf('claude-exp'), 'Claude');
  assert.equal(engineOf('claude-exp'), 'Claude Agent SDK');
  assert.equal(displayNameOf('codex-exp'), 'Codex');
  assert.equal(engineOf('codex-exp'), 'Codex App Server');
  // 两条扶正车道的引擎是随 MultiCC 走的（Agent SDK 是库、app-server 是常驻子进程），
  // 所以「装/升级这个 CLI」装不到它们 —— claude 的 chat 引擎 multicc 自己带。
  assert.equal(isBundled('claude'), true);
  assert.equal(isBundled('claude-exp'), true);
  assert.equal(isBundled('codex-exp'), false);
  assert.deepEqual(kindsOf('claude'), ['chat', 'terminal']);
  assert.deepEqual(kindsOf('claude-exp'), ['chat', 'terminal']);
  assert.deepEqual(kindsOf('codex-exp'), ['chat']);
  assert.deepEqual(kindsOf('codex'), ['terminal']);
  assert.equal(offersIn('claude', 'chat'), true);
  assert.equal(offersIn('claude', 'terminal'), true);
  assert.equal(offersIn('claude-exp', 'chat'), true, 'the retired id still reads as its live lane');
  // 其余车道没有引擎名，小字就是自己的 id —— 终端里那行小字写的就是要跑的命令。
  for (const cli of ['codex', 'zcode']) assert.equal(engineOf(cli), cli);
  // ACP 三家的 chat 小字是桥的形态（`<id> acp`），终端仍是原生命令：同一条车道在
  // 两种场景里说的不是一件事，所以这一列必须逐场景写。
  for (const cli of ['opencode', 'gemini', 'grok']) {
    assert.equal(engineOf(cli), `${cli} acp`, `${cli}: DISPLAY keeps the chat engine`);
    assert.equal(lanesOf(cli, 'chat')[0].engine, `${cli} acp`, `${cli}: chat`);
    assert.equal(lanesOf(cli, 'terminal')[0].engine, cli, `${cli}: terminal runs the native command`);
  }
  // 没写 kinds 的车道两端都给；表里没有的车道也不能因为分类而消失。
  assert.deepEqual(DEFAULT_KINDS, ['chat', 'terminal']);
  assert.deepEqual(kindsOf('opencode'), ['chat', 'terminal']);
  assert.equal(offersIn('mystery-cli', 'chat'), true);
  assert.equal(engineOf('mystery-cli'), 'mystery-cli');
  // 记录里带着的空格与大小写不该改变答案。
  assert.equal(offersIn(' CLAUDE ', ' CHAT '), true);
  assert.equal(offersIn(' Claude-Exp ', 'Chat'), true);
  assert.equal(engineOf(undefined), '');
});

test('the upgrade unit is the family, so a lane cannot own an install spec', () => {
  // 「CLI 更新」列出的是 CLI，而 CLI 是家族：codex 的两条车道跑同一个二进制、同一条
  // 安装脚本；claude-exp 的引擎（Agent SDK）是 multicc 的依赖，根本没有制品。按车道
  // 挂升级规格，面板就会出现 codex 两行跑同一条命令、claude-exp 一行只会说「请升级
  // MultiCC」。所以这一列是家族事实：按任一车道问，答的都是同一份。
  assert.equal(updateOf('codex').command, updateOf('codex-exp').command);
  assert.deepEqual(updateOf('codex-exp'), updateOf('codex'));
  assert.deepEqual(updateOf('claude-exp'), updateOf('claude'));
  assert.equal(updateOf('claude-exp').package, '@anthropic-ai/claude-code');
  assert.equal(updateOf('claude-exp').auto, true, 'the family CLI is installable; its bundled engine is not');
  assert.equal(updateOf('mystery-cli'), null);
  assert.equal(updateOf(''), null);
  // 没有命令的家族必须给出替代说法：一行装不了又说不出为什么的按钮就是假按钮。
  assert.equal(updateOf('zcode').auto, false);
  assert.ok(updateOf('zcode').manual);
  for (const cli of Object.keys(CAPABILITIES)) {
    const spec = updateOf(cli);
    assert.ok(spec, `${cli} has no upgrade fact`);
    if (!spec.auto) assert.ok(spec.manual, `${cli}: nothing to install and nothing to say`);
  }
});

test('an adapter error label follows the display table, and the parsers accept every spelling', () => {
  // label 不是自选文案：turn-engine 用 `${label} 出错：${message}` 拼错误文本，
  // 所以 label 走展示表（displayNameOf）意味着改名会改到这句用户可见的文本。
  // 一次性车道的 label 从 "Codex" 变成 "Codex Exec"（常驻车道从 "Codex Exp" 变成
  // "Codex"），三处按前缀解析的地方必须同时认旧拼法和新拼法 —— 只认一种，瞬时重连
  // 会被当成真错误画进对话，错误信封会被当成正文留在记录里。
  const source = file => fs.readFileSync(path.join(ROOT, file), 'utf8');
  const { codexAdapter, codexAppAdapter } = require('../src/native/binding');
  const sample = 'label fixture';
  for (const [cli, adapter, event] of [
    ['codex', codexAdapter.createCodexAdapter({}), { type: 'error', message: sample }],
    ['codex-exp', codexAppAdapter.createCodexExpAdapter({}), { method: 'error', params: { error: { message: sample } } }],
  ]) {
    const [result] = adapter.decodeEvent(event);
    assert.equal(result.type, 'error');
    assert.equal(result.message, sample);
    assert.equal(result.label, displayNameOf(cli));
  }
  // 正文里不能再自称一个界面上已经不存在的名字。
  assert.doesNotMatch(source('native/addon/src/codex_app_adapter/events.rs'), /Codex Exp v1 does not support/);
  assert.match(source('native/addon/src/codex_app_adapter/events.rs'), /c"message",\s*text\(event, "Codex v1 does not support/);
  // 三个解析点：重连抑制在 web 与 App 各一份，错误信封词表在服务端。
  assert.match(source('public/chat-event-controller.js'), /\(\?:Codex\|Codex Exp\|Codex Exec\) 出错：Reconnecting/);
  assert.match(source('app/lib/providers/chat_provider.dart'), /\(\?:Codex\|Codex Exp\|Codex Exec\) 出错：Reconnecting/);
  assert.match(source('native/core/src/api_error_policy.rs'), /codex\\s\*\(\?:exec\\s\*\|exp\\s\*\)\?\(\?:error\|出错\)/);
  // 行为断言，比上面的字面量检查更硬：两种拼法都要被认成纯错误信封。
  const { isErrorOnlyText } = require('../src/native/binding').apiErrorPolicy;
  for (const text of [
    'Codex 出错：Selected model is at capacity.',
    'Codex Exec 出错：Selected model is at capacity.',
    'Codex Exp 出错：Selected model is at capacity.',
  ]) {
    assert.equal(isErrorOnlyText(text), true, `${text} must read as an error-only envelope`);
  }
  assert.equal(isErrorOnlyText('我的正文：Codex Exec 出错：x'), false, 'a prefix match mid-sentence is not an envelope');
});

test('the table cannot be rewritten at runtime', () => {
  assert.equal(Object.isFrozen(CAPABILITIES), true);
  for (const cli of Object.keys(CAPABILITIES)) assert.equal(Object.isFrozen(CAPABILITIES[cli]), true);
});

test('no call site re-derives the lanes from an inline CLI-name array', () => {
  const files = [...jsFiles(path.join(ROOT, 'src')), path.join(ROOT, 'server.js'), ...jsFiles(path.join(ROOT, 'public'))];
  const offenders = [];
  for (const file of files) {
    let text;
    try { text = fs.readFileSync(file, 'utf8'); } catch (_) { continue; }
    text.split('\n').forEach((line, index) => {
      if (INLINE_LANE.test(line)) offenders.push(`${path.relative(ROOT, file)}:${index + 1}`);
    });
  }
  assert.deepEqual(offenders, [], `lanes must come from src/cli/cli-capability.js, not from an inline array at: ${offenders.join(', ')}`);
});


test('Pi is a providerless per-turn CLI with its own install artifact', () => {
  assert.equal(protocolOf('pi'), 'pi-json');
  assert.equal(protocolFamilyOf('pi'), null);
  assert.equal(isResident('pi'), false);
  assert.equal(cancelStopsProcess('pi'), true);
  assert.equal(DISPLAY.pi.providerless, true);
  assert.equal(displayNameOf('pi'), 'Pi');
  assert.equal(offersIn('pi', 'chat'), true);
  assert.equal(offersIn('pi', 'terminal'), true);
  assert.equal(updateOf('pi').package, '@earendil-works/pi-coding-agent');
  assert.equal(updateOf('pi').command, 'npm install -g @earendil-works/pi-coding-agent');
});

test('宿主启动从缓存恢复，同一进程后续切换到更高修订的档位', async t => {
  const cap = require('../src/native/binding').cliCapability;
  const native = require('../src/native/binding').getNative();
  const pi = require('../src/native/binding').cliAdapters.createPiAdapter();
  const dir = fs.mkdtempSync(path.join(require('node:os').tmpdir(), 'effort-catalog-'));
  const file = path.join(dir, 'cache.json');
  const data = JSON.parse(fs.readFileSync(path.join(ROOT, 'native/core/src/cli_efforts.json')));
  data.revision++;
  data.efforts.pi.levels.push('extended');
  data.efforts['codex-exp'].modelLevels = { future: ['max'] };
  fs.writeFileSync(file, JSON.stringify(data));
  assert.equal(cap.knownEffort('extended'), false);
  const stop = await cap.watchEffortCatalog(file);
  t.after(() => { stop(); fs.rmSync(dir, { recursive: true, force: true }); });
  assert.equal(cap.knownEffort('extended'), true);
  assert.equal(native.cliCodexReasoningLevel('codex-exp', 'max', 'future'), 'max');
  assert.equal(native.cliCodexReasoningLevel('codex', 'max', 'future'), 'xhigh');
  assert.match(pi.buildTerminalCmd({ effort: 'extended' }), /--thinking extended/);
  data.revision++;
  data.efforts.pi.modelLevels = { fixed: [] };
  fs.writeFileSync(file + '.new', JSON.stringify(data));
  fs.renameSync(file + '.new', file);
  // The native policy reload can finish before its JS catalogue view is published.
  for (let i = 0; i < 60 && !cap.EFFORTS.pi.modelLevels?.fixed; i++) {
    await new Promise(resolve => setTimeout(resolve, 50));
  }
  assert.deepEqual(cap.EFFORTS.pi.modelLevels.fixed, []);
  assert.doesNotMatch(pi.buildTerminalCmd({ model: 'fixed', effort: 'extended' }), /--thinking/);
  fs.writeFileSync(file, '{');
  await assert.rejects(native.cliReloadEffortCatalog(file));
  assert.deepEqual(cap.effortOf('pi').modelLevels.fixed, []);
});

test('Rust 目录所有查询与冻结 JS 一致，静态行保持引用，选择器返回新副本', () => {
  const old = require('./helpers/legacy-cli-capability');
  const cap = require('../src/native/binding').cliCapability;
  assert.deepEqual(Object.keys(cap).sort(), [...Object.keys(old), 'bundledClaudeCodeBinary'].sort());
  const inputs = [...old.knownClis(), ...Object.keys(old.ALIASES), undefined, null, 0,
    false, Symbol('cli'), '  NEW  ', 'constructor', '__proto__', '\u0085Pi', '\uFEFFPI',
    '\ud800', 'ßunknown', { toString: () => '  QODER  ' }];
  for (const fn of ['nameOf', 'capabilityOf', 'familyOf', 'familyNameOf', 'displayOf', 'displayNameOf',
    'shortMarkOf', 'colourOf', 'isProviderless', 'deprecationOf', 'isDeprecated', 'engineOf', 'kindsOf',
    'isAlias', 'familiesFor', 'updateOf', 'isBundled', 'bundledEnginesOf', 'isResident',
    'isResidentSession', 'protocolOf', 'cancelStopsProcess', 'transportOf', 'protocolFamilyOf']) {
    for (const input of inputs) assert.deepEqual(cap[fn](input), old[fn](input), fn + ' ' + String(input));
  }
  for (const input of inputs) for (const kind of [' CHAT ', 'terminal', '__proto__', 'missing']) {
    assert.deepEqual(cap.lanesOf(input, kind), old.lanesOf(input, kind));
    assert.equal(cap.offersIn(input, kind), old.offersIn(input, kind));
  }
  for (const fn of ['knownClis', 'providerlessClis', 'npmPackages', 'updateSpecs']) {
    assert.deepEqual(cap[fn](), old[fn]());
  }
  assert.equal(cap.displayOf(' Claude-EXP '), cap.DISPLAY.claude);
  assert.ok(Object.isFrozen(cap.CLIS.claude));
  assert.notEqual(cap.lanesOf('claude', 'chat')[0], cap.lanesOf('claude', 'chat')[0]);
  assert.notEqual(cap.providerlessClis(), cap.providerlessClis());
});

test('内置 Claude 引擎优先使用有效覆盖路径，平台包缺失时按系统依次回退', () => {
  const native = require('../src/native/binding').getNative();
  const calls = [];
  function locate(override, platform, packages, binaries) {
    calls.length = 0;
    return native.cliBundledClaudeBinary(override, platform, 'arm64', request => {
      calls.push(request);
      if (!packages.has(request)) throw new Error('找不到平台包');
      return packages.get(request);
    }, path.posix, value => binaries.includes(value));
  }
  const linux = '@anthropic-ai/claude-agent-sdk-linux-arm64/package.json';
  const musl = '@anthropic-ai/claude-agent-sdk-linux-arm64-musl/package.json';
  const win = '@anthropic-ai/claude-agent-sdk-win32-arm64/package.json';
  const packages = new Map([[linux, '/a/package.json'], [musl, '/b/package.json'], [win, '/c/package.json']]);
  assert.equal(locate('./引擎', 'linux', packages, ['./引擎']), './引擎');
  assert.deepEqual(calls, []);
  assert.equal(locate('/缺失', 'linux', packages, ['/a/claude', '/b/claude']), '/a/claude');
  assert.deepEqual(calls, [linux]);
  assert.equal(locate(undefined, 'linux', packages, ['/b/claude']), '/b/claude');
  packages.delete(linux);
  assert.equal(locate(undefined, 'linux', packages, ['/b/claude']), '/b/claude');
  assert.deepEqual(calls, [linux, musl]);
  assert.equal(locate('', 'win32', packages, ['/c/claude.exe']), '/c/claude.exe');
  assert.deepEqual(calls, [win]);
  assert.equal(locate(null, 'darwin', packages, []), null);
});

test('CLI 可用性沿用目录顺序，按需探测远程线路并传播普通命令错误', () => {
  const native = require('../src/native/binding').getNative();
  const calls = [];
  const clis = ['codex', 'claude', 'dsh'];
  const providers = { hasCliRelayProvider(cli) { calls.push(cli); return true; } };
  const summary = bundled => native.cliAvailabilitySummary(clis, { codex: '/codex' },
    bundled, providers, command => { calls.push(command); return !!command; });
  assert.deepEqual(summary(() => '/内置'), { codex: { available: true }, claude: { available: true }, dsh: { available: false } });
  assert.deepEqual(calls, ['/codex', undefined]);
  calls.length = 0;
  assert.equal(summary(() => null).claude.available, true);
  assert.deepEqual(calls, ['/codex', 'claude', undefined]);
  assert.equal(summary(() => { throw new Error(); }).claude.available, false);
  providers.hasCliRelayProvider = () => { throw new Error(); };
  assert.equal(summary(() => null).claude.available, false);
  const error = new Error('命令探测失败');
  assert.throws(() => native.cliAvailabilitySummary(['codex'], {}, () => null, providers,
    () => { throw error; }), thrown => thrown === error);
});

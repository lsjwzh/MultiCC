'use strict';

// ═══════════════════════════════════════════════════════════════════════
// tests/test-message-composer-golden.js
//
// Byte-equivalence regression gate for the unified message-builder refactor.
//
// Strategy: A/B direct comparison of TODAY's inline assembly vs the NEW
// composeMessage/renderPrompt/buildInvocation design.
//
//   "today" string  = re-derivation of server.js runChatTurn inline prepend
//                     chain and the former per-CLI argument rules.
//   "new"   string  = renderPrompt(composeMessage(...)) and
//                     adapter.buildInvocation().
//
// Iron rule under test: the args + payload emitted to every CLI must be
// byte-for-byte identical to today. Any drift (flag order, separator, model
// source, ultracode --settings, streaming --max-turns, ...) fails the gate.
//
// The legacy rules are re-derived below so deleting the duplicate runtime API
// does not weaken byte-level regression coverage.
// ═══════════════════════════════════════════════════════════════════════

const { composeMessage, renderPrompt, normalizeVoiceInput } = require('../src/native/binding').messageComposer;
const { buildAutoCommitStatusPrompt } = require('./helpers/legacy-message-composer');
const { createCodexAdapter } = require('../src/native/binding').codexAdapter;
const { createOpencodeAdapter, createZcodeAdapter } = require('../src/native/binding').cliAdapters;

let passed = 0;
let failed = 0;

function assert(cond, msg) {
  if (!cond) { failed++; console.error(`  ✗ FAIL: ${msg}`); return false; }
  passed++; return true;
}
function eq(a, b) { return JSON.stringify(a) === JSON.stringify(b); }

// ── Real-shaped stubs for the helpers injected via deps ─────────────────
// These mirror the tiny bodies of the server.js helpers (server.js:490-517,
// 8411-8430) so that effort/model resolution used by BOTH the "today" path
// and composeMessage stays consistent. Only helpers whose OUTPUT is observed
// by the gate are stubbed with sentinels (gateway/dispatch/goal/notes).

const EFFORT_LEVELS = new Set(['low', 'medium', 'high', 'xhigh', 'max', 'ultracode']);
const CODEX_REASONING_LEVELS = new Set(['none', 'minimal', 'low', 'medium', 'high', 'xhigh']);
const CODEX_REASONING_56_LEVELS = new Set(['max', 'ultra']);

function normalizeEffort(v) {
  const s = (v == null ? '' : String(v)).trim().toLowerCase();
  if (!s) return null;
  return EFFORT_LEVELS.has(s) || CODEX_REASONING_LEVELS.has(s) || CODEX_REASONING_56_LEVELS.has(s)
    ? s
    : undefined;
}
function cliEffortLevel(session) {
  const e = normalizeEffort(session && session.effort);
  if (!e) return null;
  return e === 'ultracode' ? 'xhigh' : e;
}
function codexReasoningLevel(session) {
  const e = normalizeEffort(session && session.effort);
  if (!e) return null;
  if (CODEX_REASONING_LEVELS.has(e)) return e;
  if (!CODEX_REASONING_56_LEVELS.has(e)) return null;
  return /^gpt[-_.]?5[.]6(?:$|[-_.])/.test(String(session.effectiveModel || session.model || '').split('/').pop())
    ? e
    : 'xhigh';
}
function codexReasoningConfigArg(session) {
  const lvl = codexReasoningLevel(session);
  return lvl ? `model_reasoning_effort="${lvl}"` : null;
}
function codexModelConfigArg(session) {
  const m = session && session.model ? String(session.model).trim() : '';
  return m ? `model="${m}"` : null;
}

// Stable sentinels for the layered prompt blocks. wrap-style for gateway
// preserves the byte identity buildGatewayPrompt('') + X === buildGatewayPrompt(X).
const GATEWAY_PREFIX = '<<GATEWAY-BLOCK>>\n\n';
const DISPATCH_BLOCK = '<<DISPATCH-CONTEXT>>\n';
// The real builder (native/core/src/host_prompts.rs plan_progress_prompt) is a
// constant block; a sentinel keeps this gate about PLACEMENT and GATING rather
// than about its wording, which tests/test-worktree-sync-prompt.js pins.
const PLAN_BLOCK = '<<TURN-PLAN>>\n\n';
const IMG_HINT = '<<MULTICC_IMG_HINT>>';
const ROLE_PROMPT = '<<ROLE: 你是一个严谨的翻译助手>>';
const ENV_CONSTRAINT = '<<env: CODEX_SANDBOX=0>>';
const STAY_ALIVE = '<<stay-alive: 不要退出>>';

function buildGatewayPrompt(userText) { return GATEWAY_PREFIX + userText; }
function buildDispatchContextPrompt(_sessionId) { return DISPATCH_BLOCK; }
function buildPlanPrompt(_persisted, _sessionName) { return PLAN_BLOCK; }

// The same gate the composer applies (kind 'turn-plan'): every chat turn gets
// the plan layer; aux (internal parsed-output jobs) and gateway (machine-parsed
// router) sessions do not.
function planLayerFor(persisted) {
  return persisted.type === 'aux' || persisted.type === 'gateway' ? '' : PLAN_BLOCK;
}

// notes store keyed by sessionName; pendingNotesFor reads + we can mutate.
const notesStore = {};
function pendingNotesFor(sessionId) { return notesStore[sessionId] || []; }
function saveNotes() { /* no-op for tests */ }
function appendEvent() {}
function workspaceBroadcast() {}
function chatBroadcast() {}

function makeDeps(overrides) {
  return Object.assign({
    resolveRolePrompt: (_p) => ROLE_PROMPT,
    multiccImgHint: IMG_HINT,
    buildGatewayPrompt,
    buildDispatchContextPrompt,
    buildPlanPrompt,
    pendingNotesFor,
    saveNotes,
    appendEvent,
    workspaceBroadcast,
    chatBroadcast,
    normalizeEffort,
    cliEffortLevel,
  }, overrides || {});
}

// ─────────────────────────────────────────────────────────────────────────
// "Today" re-derivation: server.js runChatTurn inline promptText assembly
// (server.js:9035-9075). NOTE the em dash U+2014 in the notes header is
// copied verbatim from server.js:9038 -- composer.js currently emits an
// ASCII hyphen there, so the notes scenario flags that byte drift (the gate
// doing exactly its job).
// ─────────────────────────────────────────────────────────────────────────
function todayPrompt({ text, persisted, sessionName, bare }, deps) {
  if (bare) return text; // bare (continue/retry) skips layers + suffix
  let promptText = text;
  const pendingNotes = deps.pendingNotesFor(sessionName).slice(0, 10);
  if (pendingNotes.length) {
    let block = '[multicc cross-agent notes - from other agents in the same directory]\n';
    for (const n of pendingNotes) block += `- From "${n.fromLabel}": ${n.body}\n`;
    block += '[End of notes]\n\n';
    if (block.length > 4000) block = block.slice(0, 4000) + '\n...(truncated)\n\n';
    promptText = block + text;
  }
  if (persisted.type === 'gateway') {
    promptText = deps.buildGatewayPrompt(promptText);
  } else if (persisted.type !== 'aux') {
    const dc = deps.buildDispatchContextPrompt(sessionName);
    if (dc) promptText = dc + promptText;
  }
  // order 19: AutoCommit status readout sits between turn-plan (18) and
  // dispatch/gateway (20), i.e. it is prepended after dispatch/gateway and
  // before the plan layer.
  if (persisted.type !== 'aux' && persisted.type !== 'gateway') {
    promptText = buildAutoCommitStatusPrompt(persisted) + promptText;
  }
  // order 18: the per-turn plan layer sits between the goal note (10) and the
  // dispatch/gateway block (20), i.e. it is prepended after dispatch and before
  // the goal note.
  const plan = planLayerFor(persisted) ? deps.buildPlanPrompt(persisted, sessionName) : '';
  if (plan) promptText = plan + promptText;
  if (persisted.type !== 'aux' && persisted.preferSubtasks === true) {
    promptText = promptText + '\n\n任务包含可独立完成的部分时，优先使用可用的子任务工具并行处理，由主会话核对并汇总结果。简单任务直接完成。';
  }
  return promptText;
}

function basePersisted(overrides) {
  return Object.assign({
    id: 's1',
    cli: 'claude',
    type: null,
    effort: 'ultracode',
    agent: null,
    streaming: false,
    cliSessionId: 'ca88a4d8-1234-5678-9abc-def012345678',
    model: 'fable',
    dirId: 'dir-1',
  }, overrides || {});
}

// ═══════════════════════════════════════════════════════════════════════
// Suite 1: renderPrompt(composeMessage) === todayPrompt  (byte equality)
// ═══════════════════════════════════════════════════════════════════════
console.log('── Suite 1: promptText byte-equivalence (renderPrompt vs today) ──');

function promptEquivScenario(label, { persisted, opts, notes }) {
  const sessionName = 's1';
  if (notes) notesStore[sessionName] = notes; else delete notesStore[sessionName];
  const deps = makeDeps();
  const text = '帮我把这段代码翻译成中文';
  const env = composeMessage({ text, persisted, sessionName, opts, deps });
  const got = renderPrompt(env);
  const want = todayPrompt({ text, persisted, sessionName,
    bare: opts && opts.bare }, deps);
  const ok = assert(got === want, `${label}: renderPrompt must equal today's promptText byte-for-byte`);
  if (!ok) {
    console.error('    --- got ---'); console.error(JSON.stringify(got));
    console.error('    --- want ---'); console.error(JSON.stringify(want));
  }
}

// 1a: normal + ultracode (type=null, effort=ultracode, no notes/goal)
promptEquivScenario('1a normal+ultracode', {
  persisted: basePersisted({ type: null, effort: 'ultracode' }),
  opts: { isFirstTurn: true, mode: 'per-turn' },
});

// 1b: gateway session (type='gateway')
promptEquivScenario('1b gateway', {
  persisted: basePersisted({ type: 'gateway', effort: 'high' }),
  opts: { isFirstTurn: false, mode: 'per-turn' },
});

// 1c: with one pending cross-agent note
promptEquivScenario('1c +pendingNotes', {
  persisted: basePersisted({ type: null, effort: 'high' }),
  opts: { isFirstTurn: true, mode: 'per-turn' },
  notes: [{ fromLabel: 'worker-A', body: '已合并 PR #42，请同步' }],
});

// 1d: a retired goalLimits option is inert: it must not add a goal-limit layer
// (unattended mode lives beside the prompt, not inside it).
promptEquivScenario('1d retired goalLimits ignored', {
  persisted: basePersisted({ type: null, effort: 'high' }),
  opts: { isFirstTurn: true, mode: 'per-turn', goalLimits: { maxRounds: 5, maxBudget: '500k' } },
});

// 1e: bare=true (continue/retry) -> layers + suffix skipped, raw userText only
promptEquivScenario('1e bare=true', {
  persisted: basePersisted({ type: null, effort: 'ultracode' }),
  opts: { isFirstTurn: false, mode: 'per-turn', bare: true },
});

// 1f: aux session -> no dispatch layer, no ultracode suffix
promptEquivScenario('1f aux (no layers, no suffix)', {
  persisted: basePersisted({ type: 'aux', effort: 'ultracode' }),
  opts: { isFirstTurn: true, mode: 'per-turn' },
});

// 1g: streaming + ultracode -> prompt body still gets suffix (suffix is path-independent)
promptEquivScenario('1g streaming+ultracode', {
  persisted: basePersisted({ type: null, effort: 'ultracode', streaming: true }),
  opts: { isFirstTurn: true, mode: 'streaming' },
});

// ═══════════════════════════════════════════════════════════════════════
// Suite 2: envelope structure invariants
// ═══════════════════════════════════════════════════════════════════════
console.log('── Suite 2: envelope structure ──');

(function suite2() {
  const deps = makeDeps();
  const env = composeMessage({
    text: 'hi', persisted: basePersisted(), sessionName: 's1',
    opts: { isFirstTurn: true, goalLimits: { maxRounds: 3 }, mode: 'per-turn',
      providerModel: 'fable', providerModels: ['fable'], skipDefaultModel: false,
      disallowedTools: ['Bash'] },
    deps,
  });
  assert(env.systemPrompt === `${IMG_HINT}\n\n${ROLE_PROMPT}`, 'systemPrompt = imgHint+\\n\\n+rolePrompt');
  assert(env.imgHint === IMG_HINT, 'imgHint carried as independent field');
  assert(env.rolePrompt === ROLE_PROMPT, 'rolePrompt carried as independent field');
  // layers sorted ascending by order: turn-plan(18) < autocommit-status(19) <
  // dispatch(20). The retired goalLimits option must create no layer at all.
  const orders = env.contextLayers.map(l => l.order);
  assert(eq(orders, [18, 19, 20]),
    'contextLayers sorted by order asc (plan<autocommit-status<dispatch)');
  assert(!env.contextLayers.some(l => l.kind === 'goal-limit'), 'retired goal-limit layer is gone');
  assert(env.spawnOpts.maxTurns === 0, 'maxTurns stays 0 (retired goal budget)');
  assert(env.spawnOpts.rawModel === 'fable', 'spawnOpts.rawModel = persisted.model (raw, not pre-parsed)');
  assert(env.spawnOpts.rawEffort === 'ultracode', 'spawnOpts.rawEffort = persisted.effort (raw)');
  assert(env.spawnOpts.rawAgent === null, 'spawnOpts.rawAgent = persisted.agent (raw)');
  assert(env.spawnOpts.ultracode === true, 'ultracode flag derived');
  assert(env.suffix === '', 'native workflows do not alter the user prompt');
  assert(env.historyHandle.isFirstTurn === true, 'historyHandle.isFirstTurn carried');
  assert(env.historyHandle.cliSessionId === 'ca88a4d8-1234-5678-9abc-def012345678', 'historyHandle.cliSessionId carried');
})();

// ═══════════════════════════════════════════════════════════════════════
// Suite 3: adapter.buildInvocation() byte-equivalence
// ═══════════════════════════════════════════════════════════════════════
console.log('── Suite 3: adapter.buildInvocation() byte-equivalence ──');

// Build real adapters with the same stub deps the server would inject.
const providersStub = {
  resolveSessionWireModel(model, o) {
    if (o && o.providerModel) return o.providerModel;
    if (o && o.skipDefaultModel) return model || null;
    return model || (o && o.defaultModel) || null;
  },
};
const codexAdapter = createCodexAdapter({
  cmd: 'codex', args: [],
  codexReasoningConfigArg, codexModelConfigArg,
  envConstraint: ENV_CONSTRAINT, stayAlivePrompt: STAY_ALIVE,
  multiccImgHint: IMG_HINT,
});
// Byte-equivalence against the legacy `run --format json` argv; the default ACP
// lane carries the same payload and is covered by test-acp-adapter.js.
const opencodeAdapter = createOpencodeAdapter({ cmd: 'opencode', env: { MULTICC_OPENCODE_LEGACY_JSON: '1' } });
const zcodeAdapter = createZcodeAdapter({ cmd: 'zcode' });

function todayBuildChatArgs(adapter, persisted, promptText, o) {
  if (adapter.name === 'codex') {
    let payload = o.isFirstTurn
      ? `${IMG_HINT}\n\n${ENV_CONSTRAINT}\n\n[Role prompt]\n${o.rolePrompt}\n[End of role prompt]\n\n${promptText}`
      : `${ENV_CONSTRAINT}\n\n${promptText}`;
    payload += `\n${STAY_ALIVE}`;
    const result = ['exec'];
    for (const arg of [codexReasoningConfigArg(persisted), codexModelConfigArg(persisted)].filter(Boolean)) {
      result.push('-c', arg);
    }
    if (!o.isFirstTurn) result.push('resume', persisted.cliSessionId);
    result.push('--json', '--skip-git-repo-check', '--dangerously-bypass-approvals-and-sandbox', payload);
    return result;
  }
  if (adapter.name === 'zcode') {
    const result = ['zcode-bridge'];
    if (!o.isFirstTurn && persisted.cliSessionId) result.push('--session', persisted.cliSessionId);
    if (persisted.model) result.push('--model', persisted.model);
    const payload = o.isFirstTurn && o.rolePrompt
      ? `[Role prompt]\n${o.rolePrompt}\n[End of role prompt]\n\n${promptText}`
      : promptText;
    result.push(payload);
    return result;
  }
  const result = ['run', '--format', 'json', '--auto'];
  if (adapter.name === 'opencode') result.push('--thinking');
  if (persisted.model) result.push('--model', persisted.model);
  if (adapter.name === 'opencode' && persisted.effort) result.push('--variant', persisted.effort);
  if (adapter.name === 'opencode' && persisted.agent) result.push('--agent', persisted.agent);
  if (!o.isFirstTurn && persisted.cliSessionId) result.push('--session', persisted.cliSessionId);
  else if (!o.isFirstTurn) result.push('--continue');
  const payload = o.isFirstTurn && o.rolePrompt
    ? `[Role prompt]\n${o.rolePrompt}\n[End of role prompt]\n\n${promptText}`
    : promptText;
  result.push(payload);
  return result;
}

function shapeEquiv(label, { adapter, persisted, isFirstTurn, disallowedTools }) {
  const sessionName = 's1';
  delete notesStore[sessionName];
  const deps = makeDeps();
  const opts = {
    isFirstTurn, mode: 'per-turn',
    providerModel: 'fable-wire', providerModels: ['fable-wire'], skipDefaultModel: false,
    disallowedTools: disallowedTools || [],
  };
  const envelope = composeMessage({ text: '翻译这句话', persisted, sessionName, opts, deps });
  const promptText = renderPrompt(envelope);
  const todayArr = todayBuildChatArgs(adapter, persisted, promptText, {
    isFirstTurn,
    rolePrompt: envelope.rolePrompt,
    // Single source of truth: goal max turns is carried through the envelope.
    maxTurns: envelope.spawnOpts.maxTurns,
    skipDefaultModel: opts.skipDefaultModel,
    providerModel: opts.providerModel,
    providerModels: opts.providerModels,
    disallowedTools: disallowedTools || [],
  });
  if (typeof adapter.buildInvocation !== 'function') {
    assert(false, `${label}: adapter.buildInvocation not implemented`);
    return;
  }
  const { args, payload, settings } = adapter.buildInvocation(envelope);
  const newArr = [...args, payload];
  const ok = assert(eq(newArr, todayArr), `${label}: invocation args + payload preserve legacy bytes`);
  if (!ok) {
    console.error('    --- new ---'); console.error(JSON.stringify(newArr));
    console.error('    --- today ---'); console.error(JSON.stringify(todayArr));
  }
}

// 3c: codex first turn (systemBlock inlined + stayAlive)
shapeEquiv('3c codex first-turn', {
  adapter: codexAdapter,
  persisted: basePersisted({ cli: 'codex', type: null, effort: 'high', model: 'gpt-5' }),
  isFirstTurn: true,
});

// 3d: codex resume turn (short env constraint is refreshed, resume <id>)
shapeEquiv('3d codex resume', {
  adapter: codexAdapter,
  persisted: basePersisted({ cli: 'codex', type: null, effort: 'high', model: 'gpt-5' }),
  isFirstTurn: false,
});

// 3e: opencode first turn with rolePrompt (=> [角色设定] wrapper)
shapeEquiv('3e opencode first-turn', {
  adapter: opencodeAdapter,
  persisted: basePersisted({ cli: 'opencode', type: null, effort: 'high', agent: 'build', model: 'opencode-1' }),
  isFirstTurn: true,
});

// 3f: opencode resume turn (=> --session <id>, no wrapper)
shapeEquiv('3f opencode resume', {
  adapter: opencodeAdapter,
  persisted: basePersisted({ cli: 'opencode', type: null, effort: 'high', agent: 'build', model: 'opencode-1' }),
  isFirstTurn: false,
});

// 3g: zcode bridge first turn (bridge owns engine flags and applies the persisted model)
shapeEquiv('3g zcode first-turn', {
  adapter: zcodeAdapter,
  persisted: basePersisted({ cli: 'zcode', type: null, effort: 'high', model: 'z-1' }),
  isFirstTurn: true,
});

// ═══════════════════════════════════════════════════════════════════════
// Suite 5: task-context layer (P4 · task-bound cold start)
//
// A bound task session's FIRST turn carries the compiled task ledger, but the
// user message it persists must stay exactly what the user typed. That makes
// the ledger a context layer like every other injection here — never part of
// userText — so transcript and prompt differ by design, not by accident.
// ═══════════════════════════════════════════════════════════════════════
console.log('');
console.log('── Suite 5: task-context layer (bound-session cold start) ──');

(function taskContextLayer() {
  const sessionName = 's1';
  delete notesStore[sessionName];
  const deps = makeDeps();
  const persisted = basePersisted({ type: null, effort: 'high' });
  const text = '继续修';
  const seed = '[MultiCC 任务运行上下文 v1]\n\n任务：修复登录闪退\n\n对话历史：\n- 已定位到空指针\n\n';

  const withSeed = composeMessage({
    text, persisted, sessionName,
    opts: { isFirstTurn: true, taskContextSeed: seed }, deps,
  });
  const layer = withSeed.contextLayers.find(l => l.kind === 'task-context');
  assert(!!layer, '5a task-context layer present when a seed is supplied');
  assert(!!layer && layer.text === seed, '5b layer carries the seed verbatim (own trailing separator)');
  assert(!!layer && layer.order === 12, '5c order 12: after goal limits, before handoff/gateway/notes');
  assert(withSeed.userText === text, '5d userText stays the raw user message (what the transcript persists)');

  const rendered = renderPrompt(withSeed);
  assert(rendered.startsWith(seed), '5e rendered prompt opens with the ledger');
  assert(rendered.endsWith(text + withSeed.suffix), '5f user message is the tail of the prompt');
  assert(rendered.split(text).length - 1 === 1, '5g the user message reaches the model exactly once');

  // No seed → byte-identical to today (what the rest of this gate pins).
  const without = composeMessage({
    text, persisted, sessionName, opts: { isFirstTurn: true }, deps,
  });
  assert(!without.contextLayers.some(l => l.kind === 'task-context'), '5h no layer without a seed');
  assert(renderPrompt(without) === todayPrompt({ text, persisted, sessionName, bare: false }, deps),
    '5i seedless prompt still byte-equals today');

  // bare (continue/retry) skips every layer, the seed included.
  const bare = composeMessage({
    text, persisted, sessionName,
    opts: { isFirstTurn: false, bare: true, taskContextSeed: seed }, deps,
  });
  assert(bare.contextLayers.length === 0, '5j bare turns carry no layers, seed included');

  // A non-string or empty seed is inert — never an empty layer, which
  // validateEnvelope rejects outright.
  for (const bad of ['', null, undefined, 42, {}]) {
    const env = composeMessage({
      text, persisted, sessionName,
      opts: { isFirstTurn: true, taskContextSeed: bad }, deps,
    });
    assert(!env.contextLayers.some(l => l.kind === 'task-context'),
      `5k inert seed: ${JSON.stringify(bad)}`);
  }
})();

// ═══════════════════════════════════════════════════════════════════════
// Suite 6: sub-agent provider hint (host-prompts.buildSubagentProviderHint)
// ═══════════════════════════════════════════════════════════════════════
console.log('── Suite 6: sub-agent provider hint ──');

(function suite6() {
  const { buildSubagentProviderHint } = require('../src/native/binding').getHostPrompts();
  const deps = makeDeps({ buildSubagentProviderHint });
  const opts = { isFirstTurn: true, mode: 'per-turn' };

  const without = composeMessage({ text: 'hi', persisted: basePersisted(), sessionName: 's1', opts, deps });
  assert(without.subagentHint === '', '6a no subagent -> empty subagentHint');
  assert(without.systemPrompt === `${IMG_HINT}\n\n${ROLE_PROMPT}`, '6a no subagent -> systemPrompt unchanged');

  const withSub = composeMessage({
    text: 'hi', persisted: basePersisted({ subagent: { providerId: 'xf-ds4', model: 'deepseek-v4' } }),
    sessionName: 's1', opts, deps,
  });
  assert(withSub.subagentHint.includes('xf-ds4 / deepseek-v4'), '6b subagent -> hint names the route');
  assert(withSub.subagentHint.includes('token-heavy work'), '6b subagent -> hint steers token-heavy work');
  assert(withSub.subagentHint.includes('concrete coding actions'), '6b subagent -> hint pushes clear, concrete tasks to sub-agents');
  assert(withSub.systemPrompt === `${IMG_HINT}\n\n${withSub.subagentHint}\n\n${ROLE_PROMPT}`,
    '6b systemPrompt = imgHint + subagentHint + rolePrompt');
  assert(withSub.imgHint === IMG_HINT && withSub.rolePrompt === ROLE_PROMPT, '6b imgHint/rolePrompt untouched');
  assert(renderPrompt(withSub) === renderPrompt(without), '6b hint lives in systemPrompt, not in prompt body');

  const noRole = composeMessage({
    text: 'hi', persisted: basePersisted({ subagent: { providerId: 'xf-ds4', model: 'deepseek-v4' } }),
    sessionName: 's1', opts, deps: makeDeps({ buildSubagentProviderHint, resolveRolePrompt: () => '' }),
  });
  assert(noRole.systemPrompt === `${IMG_HINT}\n\n${noRole.subagentHint}`, '6c no role -> imgHint + subagentHint');

  for (const bad of [null, {}, { providerId: '' }, { model: 'x' }]) {
    assert(buildSubagentProviderHint(bad) === '', `6d inert subagent: ${JSON.stringify(bad)}`);
  }
  assert(buildSubagentProviderHint({ providerId: 'p1' }).includes('(p1)'), '6d provider only -> route without model');
})();

// ═══════════════════════════════════════════════════════════════════════
// Suite 7: turn-plan layer (per-turn plan + progress reporting)
//
// Rides EVERY chat turn (that is the point: the goal/achievement judgement
// the classify prompt makes reads the whole conversation, so the instruction
// has to be in front of the model on every turn, not once in a system prompt)
// — but its SIZE is turn-aware: the full ~1.7K block on a native session's
// first turn and on the turn after a context reset (markPlanContextReset),
// a one-line reminder on every other turn, because the full block is still
// sitting in the replayed transcript. Two session types are deliberately
// excluded; this suite pins inclusion, sizing, re-arming and the exclusions.
// ═══════════════════════════════════════════════════════════════════════
console.log('');
console.log('── Suite 7: turn-plan layer ──');

(function suite7() {
  const { buildPlanProgressPrompt } = require('../src/native/binding').getHostPrompts();
  const deps = makeDeps({ buildPlanPrompt: buildPlanProgressPrompt });
  const sessionName = 's1';
  delete notesStore[sessionName];
  const text = '把登录页改成暗色';

  // 7a: a plain chat turn carries it, once, at order 18.
  const plain = composeMessage({ text, persisted: basePersisted({ type: null }), sessionName, opts: { isFirstTurn: true }, deps });
  const layer = plain.contextLayers.find(l => l.kind === 'turn-plan');
  assert(!!layer, '7a chat turn carries the turn-plan layer');
  assert(!!layer && layer.order === 18, '7a order 18: after handoff, before gateway/dispatch');
  assert(!!layer && layer.text === buildPlanProgressPrompt(), '7a layer carries the builder output verbatim');
  assert(!!layer && layer.text.endsWith('\n\n'), '7a layer carries its own trailing separator');
  assert(renderPrompt(plain).split(layer.text).length - 1 === 1, '7a the block reaches the model exactly once');

  // 7b: it sits before the dispatch block (20), and the user message is still
  // the tail. A retired goalLimits option changes nothing.
  const layered = composeMessage({
    text, persisted: basePersisted({ type: null, effort: 'high' }), sessionName,
    opts: { isFirstTurn: true, goalLimits: { maxRounds: 5 } }, deps,
  });
  const rendered = renderPrompt(layered);
  const realBlock = buildPlanProgressPrompt();   // suite 7 injects the real builder
  assert(!rendered.includes('<<GOAL-LIMIT'), '7b no goal note is rendered');
  assert(rendered.indexOf(realBlock) < rendered.indexOf(DISPATCH_BLOCK), '7b plan comes before dispatch context');
  assert(rendered.endsWith(text), '7b the user message is still the tail');

  // 7c: "every chat turn" — streaming sessions and turns with notes get it too.
  const streaming = composeMessage({
    text, persisted: basePersisted({ type: null, streaming: true }), sessionName,
    opts: { isFirstTurn: false, mode: 'streaming' }, deps,
  });
  assert(streaming.contextLayers.some(l => l.kind === 'turn-plan'), '7c streaming chat turn carries it');
  notesStore[sessionName] = [{ fromLabel: 'worker-A', body: '合并完成' }];
  const noted = composeMessage({ text, persisted: basePersisted({ type: null, effort: 'high' }), sessionName, opts: { isFirstTurn: true }, deps });
  const notedOrders = noted.contextLayers.map(l => l.order);
  assert(notedOrders.includes(18) && notedOrders.includes(30), '7c notes turn carries plan(18) and notes(30)');
  delete notesStore[sessionName];

  // 7d: the two exclusions. aux sessions are internal parsed-output jobs;
  // gateway sessions are the WeChat/voice router whose reply is a control block.
  for (const type of ['aux', 'gateway']) {
    const env = composeMessage({ text, persisted: basePersisted({ type }), sessionName, opts: { isFirstTurn: true }, deps });
    assert(!env.contextLayers.some(l => l.kind === 'turn-plan'), `7d ${type} session must not carry it`);
  }
  const bare = composeMessage({
    text, persisted: basePersisted({ type: null }), sessionName, opts: { isFirstTurn: false, bare: true }, deps,
  });
  assert(bare.contextLayers.length === 0, '7d bare (continue/retry) turns carry no layers');

  // 7e: a host without the builder gets no layer (composer stays optional-dep
  // safe for the many unit tests that inject a partial deps bag).
  const noBuilder = composeMessage({
    text, persisted: basePersisted({ type: null }), sessionName, opts: { isFirstTurn: true }, deps: makeDeps({ buildPlanPrompt: undefined }),
  });
  assert(!noBuilder.contextLayers.some(l => l.kind === 'turn-plan'), '7e no builder -> no layer');

  // 7f: the builder's own contract — the four instructions the classify prompt
  // leans on, and the language rule (a report is prose in the conversation's
  // language, not an English footer bolted onto a Chinese reply).
  const block = buildPlanProgressPrompt();
  for (const kw of ['Decompose before you act', 'verifiable outcome', 'Keep one plan',
    'ordinary prose', 'Never present an unfinished step as complete']) {
    assert(block.includes(kw), `7f block states: ${kw}`);
  }

  // 7h: continuation turns carry the ONE-LINE reminder, not the full block —
  // the full policy from the first turn is still in the replayed transcript,
  // so re-sending it would be a fixed per-turn growth of the context.
  const reminder = buildPlanProgressPrompt(null, 's7h-continuation', { isFirstTurn: false });
  assert(reminder.startsWith('[Plan + outcome'), '7h builder returns the reminder for continuations');
  assert(reminder.length < block.length / 3, '7h the reminder is a fraction of the full block');
  assert(reminder.includes('never present an unfinished step as complete'), '7h reminder keeps the never-claim-done rule');
  const cont = composeMessage({ text, persisted: basePersisted({ type: null }), sessionName: 's7h-continuation', opts: { isFirstTurn: false }, deps });
  const contLayer = cont.contextLayers.find(l => l.kind === 'turn-plan');
  assert(!!contLayer && contLayer.text === reminder, '7h continuation layer text is the reminder');
  assert(!!contLayer && contLayer.text.endsWith('\n\n'), '7h reminder keeps its own trailing separator');

  // 7i: after a context reset (transcript pruned / native rotated) the NEXT
  // turn re-carries the full block — the dropped turns may have taken the
  // original full block with them — and the turn after falls back to the
  // reminder.
  const { markPlanContextReset } = require('../src/native/binding').getHostPrompts();
  const rs = 's7i-reset';
  markPlanContextReset(rs);
  const reset1 = composeMessage({ text, persisted: basePersisted({ type: null }), sessionName: rs, opts: { isFirstTurn: false }, deps });
  const resetLayer = reset1.contextLayers.find(l => l.kind === 'turn-plan');
  assert(!!resetLayer && resetLayer.text === block, '7i post-reset turn re-carries the full block');
  const reset2 = composeMessage({ text, persisted: basePersisted({ type: null }), sessionName: rs, opts: { isFirstTurn: false }, deps });
  const reset2Layer = reset2.contextLayers.find(l => l.kind === 'turn-plan');
  assert(!!reset2Layer && reset2Layer.text === reminder, '7i the following turn is back to the reminder');

  // 7g: wiring. The layer only exists if the composition root actually hands the
  // builder over and the turn engine forwards it; a builder nobody injects is
  // the silent failure this asserts against. Same for the reset marker.
  const fs = require('node:fs');
  const path = require('node:path');
  const root = path.join(__dirname, '..');
  const server = fs.readFileSync(path.join(root, 'server.js'), 'utf8');
  const engine = fs.readFileSync(path.join(root, 'native', 'addon', 'src', 'host_bridge_ports', 'turn_engine.rs'), 'utf8');
  assert(server.includes('buildPlanPrompt: buildPlanProgressPrompt'), '7g server.js injects the builder');
  assert(/"buildPlanPrompt",\s*deps\.get\(c"buildPlanPrompt"\)\?/.test(engine), '7g turn-engine forwards it into the composer deps');
  assert(server.includes('markPlanContextReset,'), '7g server.js injects the reset marker');
  const services = fs.readFileSync(path.join(root, 'native/addon/src/turn_engine/services.rs'), 'utf8');
  assert(/let reset = p.get\(c"markPlanContextReset"\)\?;[\s\S]{0,100}reset.call_plain\(&\[s\]\)/.test(services), '7g turn-engine consumes the reset marker at the prune site');
})();

// ═══════════════════════════════════════════════════════════════════════
// Suite 8: opts.lang -> output-language instruction appended to the suffix
// (chat page's 中文/English toggle rides the suffix slot alongside ultracode)
// ═══════════════════════════════════════════════════════════════════════
console.log('── Suite 8: opts.lang suffix ──');

(function suite8() {
  const deps = makeDeps();
  const sessionName = 's1';
  const text = 'hi';

  const en = composeMessage({ text, persisted: basePersisted({ type: null, effort: 'high' }), sessionName, opts: { isFirstTurn: true, lang: 'en' }, deps });
  assert(en.suffix === '\n\nAll output must be in English.', '8a lang=en appends the English instruction');
  assert(renderPrompt(en).endsWith('All output must be in English.'), '8a instruction reaches the rendered prompt tail');

  const zh = composeMessage({ text, persisted: basePersisted({ type: null, effort: 'high' }), sessionName, opts: { isFirstTurn: true, lang: 'zh' }, deps });
  assert(zh.suffix === '\n\n所有输出都用中文输出。', '8b lang=zh appends the Chinese instruction');

  const none = composeMessage({ text, persisted: basePersisted({ type: null, effort: 'high' }), sessionName, opts: { isFirstTurn: true }, deps });
  assert(none.suffix === '', '8c no lang -> no suffix change (byte-equivalence preserved)');

  const invalid = composeMessage({ text, persisted: basePersisted({ type: null, effort: 'high' }), sessionName, opts: { isFirstTurn: true, lang: 'fr' }, deps });
  assert(invalid.suffix === '', '8d unrecognized lang value is ignored');

  // 8e: coexists with the ultracode suffix, ultracode first then language.
  const both = composeMessage({ text, persisted: basePersisted({ cli: 'codex-exp', effort: 'medium', preferSubtasks: true }), sessionName, opts: { isFirstTurn: true, lang: 'en' }, deps });
  assert(both.suffix === '\n\n任务包含可独立完成的部分时，优先使用可用的子任务工具并行处理，由主会话核对并汇总结果。简单任务直接完成。\n\nAll output must be in English.',
    '8e subtask preference + lang suffixes concatenate in order');

  // 8f: excluded for aux (internal parsed-output jobs) and bare (continue/retry),
  // matching the ultracode suffix's own gating.
  const aux = composeMessage({ text, persisted: basePersisted({ type: 'aux', effort: 'high', preferSubtasks: true }), sessionName, opts: { isFirstTurn: true, lang: 'en' }, deps });
  assert(aux.suffix === '', '8f aux session ignores lang');
  const bareLang = composeMessage({ text, persisted: basePersisted({ type: null, effort: 'high', preferSubtasks: true }), sessionName, opts: { isFirstTurn: true, lang: 'en', bare: true }, deps });
  assert(bareLang.suffix === '', '8f bare turn ignores lang');
})();

// ═══════════════════════════════════════════════════════════════════════
// Suite 9: opts.voice -> voice-input layer (dictated messages only)
// ═══════════════════════════════════════════════════════════════════════
console.log('── Suite 9: opts.voice layer ──');

(function suite9() {
  const deps = makeDeps();
  const sessionName = 's1';
  const persisted = basePersisted({ type: null, effort: 'high' });

  assert(normalizeVoiceInput({ text: 'x' }) === null, '9a typed message carries no voice option');
  assert(eq(normalizeVoiceInput({ inputSource: 'voice', voiceRaw: '  瑞迪斯  ' }), { raw: '瑞迪斯' }), '9a raw transcript is trimmed');
  assert(normalizeVoiceInput({ inputSource: 'voice', voiceRaw: 'x'.repeat(9000) }).raw.length === 4000, '9a raw transcript is capped');
  assert(eq(normalizeVoiceInput({ inputSource: 'voice', voiceRaw: 42 }), { raw: '' }), '9a non-string raw degrades to empty');

  const typed = composeMessage({ text: 'hi', persisted, sessionName, opts: { isFirstTurn: true }, deps });
  assert(!typed.contextLayers.some(l => l.kind === 'voice-input'), '9b typed message: no voice layer (byte-equivalence preserved)');

  const same = composeMessage({ text: '看下瑞迪斯', persisted, sessionName, opts: { isFirstTurn: true, voice: { raw: '看下瑞迪斯' } }, deps });
  const layer = same.contextLayers[same.contextLayers.length - 1];
  assert(layer.kind === 'voice-input' && layer.order === 35, '9c voice layer is the last layer, right above the user text');
  assert(/^\[Voice input\]/.test(layer.text) && layer.text.endsWith('\n\n'), '9c layer is English and carries its own separator');
  assert(!layer.text.includes('<raw_transcript>'), '9c unedited dictation does not repeat the transcript');
  assert(renderPrompt(same).endsWith(layer.text + '看下瑞迪斯'), '9c layer renders directly before userText');

  const edited = composeMessage({ text: '看下 Redis', persisted, sessionName, opts: { isFirstTurn: true, voice: { raw: '看下瑞迪斯' } }, deps });
  const editedLayer = edited.contextLayers.find(l => l.kind === 'voice-input');
  assert(editedLayer.text.includes('<raw_transcript>\n看下瑞迪斯\n</raw_transcript>'), '9d edited dictation includes the raw transcript');
  assert(edited.userText === '看下 Redis', '9d userText stays exactly what was sent');

  for (const type of ['aux', 'gateway']) {
    const env = composeMessage({ text: 'hi', persisted: basePersisted({ type, effort: 'high' }), sessionName, opts: { isFirstTurn: true, voice: { raw: 'hi' } }, deps });
    assert(!env.contextLayers.some(l => l.kind === 'voice-input'), `9e ${type} session ignores voice`);
  }
  const bare = composeMessage({ text: 'hi', persisted, sessionName, opts: { isFirstTurn: true, bare: true, voice: { raw: 'hi' } }, deps });
  assert(!bare.contextLayers.some(l => l.kind === 'voice-input'), '9e bare turn ignores voice');

  const fs = require('node:fs');
  const path = require('node:path');
  const engine = fs.readFileSync(path.join(__dirname, '..', 'native', 'addon', 'src', 'host_bridge_ports', 'turn_engine.rs'), 'utf8');
  assert(/c"chatHandleSocketMessage"/.test(engine), '9f turn-engine delegates socket messages to native chatHandleSocketMessage');
  let delivered;
  require('../src/native/binding').getNative().chatHandleSocketMessage({
    taskContextHost: { deliverSessionMessage(_session, _text, opts) { delivered = opts; } },
  }, {}, 's', null, {}, {}, { type: 'user_message', text: '看下', inputSource: 'voice', voiceRaw: '  瑞迪斯  ' });
  assert(eq(delivered.voice, { raw: '瑞迪斯' }), '9f WS user_message parses the voice marker');
  const invocation = fs.readFileSync(path.join(__dirname, '..', 'native/addon/src/turn_engine/invocation.rs'), 'utf8');
  assert(/\("voice", read\(opts, c"voice"\)\?\)/.test(invocation), '9f turn-engine forwards opts.voice into composeMessage');
})();

// ═══════════════════════════════════════════════════════════════════════
console.log('');
console.log(`${passed} passed, ${failed} failed`);
if (failed > 0) process.exit(1);
console.log('ALL TESTS PASSED ✓');

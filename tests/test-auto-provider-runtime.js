'use strict';

const assert = require('node:assert/strict');
const test = require('node:test');
const { createAutoProviderRuntime } = require('../src/native/binding').autoProviderRuntime;
const { createAutoProviderRouting } = require("../src/native/binding").autoProviderRouting;
const { selectionKey } = require('../src/native/binding').autoProviderConfig;
const { failoverSafety } = require('../src/native/binding').getAutoProviderPolicy();
const { decideApiErrorPolicy: evaluateApiError } = require('../src/native/binding').apiErrorPolicy;

function fixture({
  emptyFetchedAt = 0, thirdFetchedAt = null, maxAttempts = 3, backgroundActive = false,
} = {}) {
  const now = 1_000_000;
  const clock = { now };
  const catalog = [
    { id: 'empty', name: 'Empty', appType: 'claude', apiFormat: 'anthropic', compatibleClis: ['claude'], model: 'empty-model', modelOptions: ['empty-model'] },
    { id: 'backup', name: 'Backup', appType: 'claude', apiFormat: 'anthropic', compatibleClis: ['claude'], model: 'backup-model', modelOptions: ['backup-model'] },
    { id: 'third', name: 'Third', appType: 'claude', apiFormat: 'anthropic', compatibleClis: ['claude'], model: 'third-model', modelOptions: ['third-model'] },
    { id: 'official', name: 'Official', appType: 'claude', apiFormat: 'anthropic', compatibleClis: ['claude'], isOfficial: true, model: 'official-model', modelOptions: ['official-model'] },
  ];
  const limits = new Map([
    ['empty', {
      status: 'ok', kind: 'balance', fetchedAt: emptyFetchedAt,
      summary: { kind: 'balance', available: false, total: -0.05 },
      summaryText: '余额不足',
    }],
  ]);
  if (thirdFetchedAt != null) {
    limits.set('third', {
      status: 'ok', kind: 'window', fetchedAt: thirdFetchedAt,
      summary: { kind: 'window', status: 'rejected', usedPercentage: 90 },
      summaryText: '5h 0%',
    });
  }
  const events = [];
  const providers = {
    appTypeForCli: () => 'claude',
    listProviders: () => catalog,
    providerSupportsCli: (provider, cli) => provider.compatibleClis.includes(cli),
    modelValidForProvider: (_appType, providerId, model) => catalog.some(item => item.id === providerId && item.model === model),
  };
  const runtime = createAutoProviderRuntime({
    providers,
    providerLimitCache: { get: (_appType, id) => limits.get(id) || null },
    limitCacheStaleMs: 60_000,
    now: () => clock.now,
    emit: (_sessionId, event) => events.push(event),
    hasLiveBackgroundTasks: () => backgroundActive,
  });
  const session = {
    id: 's1', cli: 'claude', provider: 'legacy-concrete',
    providerSelection: {
      version: 1, mode: 'auto', protocol: 'anthropic', maxAttempts, sticky: true,
      candidates: [
        { providerId: 'empty', priority: 1 },
        { providerId: 'backup', priority: 2 },
        { providerId: 'third', priority: 3 },
      ],
    },
  };
  return { runtime, session, events, limits, providers, clock };
}

// A pool that spans two lanes needs a catalog whose answer depends on the lane:
// which providers exist, which protocol they speak and which CLI they serve.
function laneProviders() {
  const laneCatalog = {
    claude: [
      { id: 'claude-a', name: 'Claude A', appType: 'claude', apiFormat: 'anthropic', compatibleClis: ['claude'], model: 'claude-a-model', modelOptions: ['claude-a-model'] },
      { id: 'claude-b', name: 'Claude B', appType: 'claude', apiFormat: 'anthropic', compatibleClis: ['claude'], model: 'claude-b-model', modelOptions: ['claude-b-model'] },
    ],
    codex: [
      { id: 'codex-a', name: 'Codex A', appType: 'codex', apiFormat: 'openai_responses', compatibleClis: ['codex'], model: 'codex-a-model', modelOptions: ['codex-a-model'] },
      { id: 'codex-b', name: 'Codex B', appType: 'codex', apiFormat: 'openai_responses', compatibleClis: ['codex'], model: 'codex-b-model', modelOptions: ['codex-b-model'] },
    ],
  };
  return {
    laneCatalog,
    providers: {
      appTypeForCli: cli => (cli.startsWith('codex') ? 'codex' : 'claude'),
      appTypesForCli: cli => [cli.startsWith('codex') ? 'codex' : 'claude'],
      listProviders: appType => laneCatalog[appType] || [],
      providerSupportsCli: (provider, cli) => provider.compatibleClis.includes(cli),
      modelValidForProvider: (appType, providerId, model) => (laneCatalog[appType] || [])
        .some(provider => provider.id === providerId && provider.modelOptions.includes(model)),
    },
  };
}

function exhaust(limits, ids, now = 1_000_000) {
  for (const id of ids) {
    limits.set(id, {
      status: 'ok', kind: 'balance', fetchedAt: now,
      summary: { kind: 'balance', available: false, total: 0 },
      summaryText: '余额不足',
    });
  }
}

function crossFixture({
  cli = 'claude', cliSwitch = 'failover', maxAttempts = 2, exhausted = [], candidates = null,
  routingStore = null, selectionRouting = null,
} = {}) {
  const now = 1_000_000;
  const { providers } = laneProviders();
  const limits = new Map();
  exhaust(limits, exhausted);
  const events = [];
  const state = { disabledCli: null };
  const runtime = createAutoProviderRuntime({
    providers,
    providerLimitCache: { get: (_appType, id) => limits.get(id) || null },
    limitCacheStaleMs: 60_000,
    now: () => now,
    emit: (_sessionId, event) => events.push(event),
    hasLiveBackgroundTasks: () => false,
    isCliAvailable: lane => lane !== state.disabledCli,
    ...(routingStore ? { routing: routingStore } : {}),
  });
  const session = {
    id: 's-lanes', cli, provider: 'legacy-concrete',
    providerSelection: {
      version: 1, mode: 'auto', protocol: 'anthropic', maxAttempts, sticky: true, cliSwitch,
      candidates: candidates || [
        { providerId: 'claude-a', priority: 2, cli: 'claude' },
        { providerId: 'claude-b', priority: 3, cli: 'claude' },
        { providerId: 'codex-a', priority: 5, cli: 'codex' },
        { providerId: 'codex-b', priority: 1, cli: 'codex' },
      ],
      ...(selectionRouting ? { routing: selectionRouting } : {}),
    },
  };
  return { runtime, session, events, limits, state, providers };
}

function quotaDecision() {
  return {
    action: 'wait_reset', reason: 'quota_reset_required', delayMs: 60_000,
    error: {
      category: 'billing_quota', phase: 'before_first_token',
      partialOutput: false, sideEffects: false,
    },
  };
}

function openAttempt(providerId = 'empty') {
  return {
    providerId,
    replayFence: 'none',
    visibleOutputObserved: false,
    toolIntentObserved: false,
    sideEffectObserved: false,
  };
}

test('stale zero balance is probed first, then quota failure switches to the next provider', () => {
  const { runtime, session, events } = fixture({ emptyFetchedAt: 900_000 });
  const turn = runtime.beginTurn({ session, turnId: 'turn-1' });
  assert.deepEqual(turn.initial(), {
    providerId: 'empty', model: 'empty-model', reasonCode: 'auto_initial_selection',
  });
  const next = turn.failover(quotaDecision(), openAttempt());
  assert.equal(next.invocationOptions.providerId, 'backup');
  assert.equal(next.decision.action, 'retry');
  assert.equal(next.decision.reason, 'provider_failover');
  assert.deepEqual(next.decision.providerFailover, {
    fromProviderId: 'empty', toProviderId: 'backup',
    fromTrustDomain: 'user-managed', toTrustDomain: 'user-managed',
    category: 'billing_quota',
  });
  assert.deepEqual(events.map(event => event.routePhase), ['selected', 'switched']);
  assert.deepEqual(events.map(event => [event.trustDomain, event.fromTrustDomain]), [
    ['user-managed', null],
    ['user-managed', 'user-managed'],
  ]);
});

test('an explicitly authorized mixed pool switches from user-managed to Official and audits both trust domains', () => {
  const { runtime, session, events } = fixture({ emptyFetchedAt: 900_000, maxAttempts: 2 });
  session.providerSelection = {
    version: 1, mode: 'auto', protocol: 'anthropic', maxAttempts: 2,
    sticky: true, allowCrossTrust: true,
    candidates: [
      { providerId: 'empty', priority: 1 },
      { providerId: 'official', priority: 2 },
    ],
  };
  const turn = runtime.beginTurn({ session, turnId: 'turn-cross-trust' });

  assert.equal(turn.initial().providerId, 'empty');
  const next = turn.failover(quotaDecision(), openAttempt());
  assert.equal(next.invocationOptions.providerId, 'official');
  assert.deepEqual(next.decision.providerFailover, {
    fromProviderId: 'empty',
    toProviderId: 'official',
    fromTrustDomain: 'user-managed',
    toTrustDomain: 'official',
    category: 'billing_quota',
  });
  assert.equal(events[0].trustDomain, 'user-managed');
  assert.equal(events[0].fromTrustDomain, null);
  assert.equal(events[1].trustDomain, 'official');
  assert.equal(events[1].fromTrustDomain, 'user-managed');
});

test('fresh known exhausted provider is skipped before the physical attempt', () => {
  const { runtime, session, events } = fixture({ emptyFetchedAt: 990_000 });
  const turn = runtime.beginTurn({ session, turnId: 'turn-1' });
  assert.equal(turn.initial().providerId, 'backup');
  assert.deepEqual(events[0].skipped, [{ providerId: 'empty', reason: 'fresh_limit_exhausted' }]);
});

test('a fresh terminal cache status is skipped even without a balance summary', () => {
  const { limitState } = require('../src/native/binding').getAutoProviderPolicy();
  assert.deepEqual(limitState({ status: 'quota_exhausted', fetchedAt: 990_000 }, {
    now: 1_000_000, staleAfterMs: 60_000,
  }), { state: 'exhausted', reason: 'fresh_limit_exhausted', usedPercent: null });
});

test('a fresh rejected window summary is exhausted even below 100 percent', () => {
  const { limitState } = require('../src/native/binding').getAutoProviderPolicy();
  assert.deepEqual(limitState({
    status: 'ok', fetchedAt: 990_000,
    summary: { kind: 'window', status: 'rejected', usedPercentage: 90 },
    summaryText: '5h 0%',
  }, { now: 1_000_000, staleAfterMs: 60_000 }), {
    state: 'exhausted', reason: 'fresh_limit_exhausted', usedPercent: 90,
  });
});

test('an active provider cooldown is skipped and expiry permits a fresh probe', () => {
  const { limitState } = require('../src/native/binding').getAutoProviderPolicy();
  const entry = {
    status: 'ok', fetchedAt: 990_000,
    summary: {
      kind: 'availability', status: 'rejected', category: 'rate_limit',
      httpStatus: 429, blockedUntilMs: 1_010_000, observedAtMs: 990_000,
    },
  };
  assert.deepEqual(limitState(entry, { now: 1_000_000, staleAfterMs: 60_000 }), {
    state: 'exhausted', reason: 'provider_cooldown_active', usedPercent: null,
  });
  assert.deepEqual(limitState(entry, { now: 1_020_000, staleAfterMs: 60_000 }), {
    state: 'stale', reason: 'provider_cooldown_expired', usedPercent: null,
  });
});

// An exhausted line is skipped, so it produces no new readings: nothing would
// ever mark it available again. Once the full window's reset time has passed
// the old reading is the only evidence there is, and it is enough to offer the
// line back — unless a window that is still running is itself nearly spent.
test('a full window whose reset has passed is offered back and reclaims its place', () => {
  const { limitState, chooseCandidate } = require('../src/native/binding').getAutoProviderPolicy();
  const entry = week => ({
    status: 'ok', fetchedAt: 1_000,
    summary: { windows: [{ usedPercent: 100, resetMs: 10_000_000 }, { usedPercent: week, resetMs: 90_000_000 }] },
  });
  const read = week => limitState(entry(week), { now: 20_000_000, staleAfterMs: 60_000 });
  assert.deepEqual(read(40), { state: 'stale', reason: 'limit_window_reset_elapsed', usedPercent: null });
  assert.equal(read(95).reason, 'limit_stale');
  assert.equal(limitState(entry(40), { now: 5_000_000, staleAfterMs: 60_000 }).state, 'exhausted');

  const line = (providerId, priority, limit) => ({
    providerId, priority, index: priority, enabled: true, limitState: limit.state, limitReason: limit.reason,
  });
  const fallback = line('fallback', 1, { state: 'available', reason: 'fresh_limit_available' });
  const pick = week => chooseCandidate({
    candidates: [line('first', 0, read(week)), fallback], stickyProviderId: 'fallback',
  }).candidate.providerId;
  assert.equal(pick(40), 'first');
  assert.equal(pick(95), 'fallback');
});

// Revocation is not a cooldown: it does not lapse, because nothing multicc can
// do repairs it — only a human logging in does. The flag must therefore outrank
// the timestamp, or a clock change would quietly hand Auto back an account the
// server has already killed.
test('a revoked credential never returns to the pool on a timer', () => {
  const { limitState } = require('../src/native/binding').getAutoProviderPolicy();
  const entry = {
    status: 'ok', fetchedAt: 990_000,
    summary: {
      kind: 'availability', status: 'rejected', category: 'authentication_permission',
      httpStatus: 401, revoked: true, blockedUntilMs: Number.MAX_SAFE_INTEGER, observedAtMs: 990_000,
    },
  };
  assert.deepEqual(limitState(entry, { now: 1_000_000, staleAfterMs: 60_000 }), {
    state: 'exhausted', reason: 'provider_credential_revoked', usedPercent: null,
  });
  assert.equal(limitState(entry, { now: 4_000_000_000_000, staleAfterMs: 60_000 }).state, 'exhausted',
    'skipped for as long as the grant is dead, not until a timer lapses');
  const backdated = { ...entry, summary: { ...entry.summary, blockedUntilMs: 1 } };
  assert.equal(limitState(backdated, { now: 1_000_000, staleAfterMs: 60_000 }).state, 'exhausted',
    'the revoked flag outranks the timestamp');
});

test('an active cooldown overrides a sticky provider selection', () => {
  const { runtime, session, limits } = fixture({ emptyFetchedAt: 900_000 });
  const first = runtime.beginTurn({ session, turnId: 'sticky-source' });
  assert.equal(first.initial().providerId, 'empty');
  first.recordSuccess({ providerId: 'empty' });
  limits.set('empty', {
    status: 'ok', kind: 'availability', fetchedAt: 999_000,
    summary: {
      kind: 'availability', status: 'rejected', category: 'rate_limit',
      httpStatus: 429, blockedUntilMs: 1_100_000, observedAtMs: 999_000,
    },
  });
  assert.equal(runtime.beginTurn({ session, turnId: 'sticky-cooled' }).initial().providerId, 'backup');
});

// A per-model 429 ("usage credits are required for this model", a model's own
// weekly bucket) is not an account-wide park. Auto must keep the account for
// every other model, and only skip it when the candidate would request the
// blocked one.
function modelScopedFixture({ blockedModel = 'claude-fable-5-1', proModel = 'claude-sonnet-4-5' } = {}) {
  const now = 1_000_000;
  const catalog = [
    { id: 'pro', name: 'Pro', appType: 'claude', apiFormat: 'anthropic', compatibleClis: ['claude'], model: 'claude-sonnet-4-5', modelOptions: ['claude-sonnet-4-5', 'claude-fable-5-1', 'fable'] },
    { id: 'backup', name: 'Backup', appType: 'claude', apiFormat: 'anthropic', compatibleClis: ['claude'], model: 'claude-sonnet-4-5', modelOptions: ['claude-sonnet-4-5'] },
  ];
  const parked = {
    status: 'ok', kind: 'availability', fetchedAt: now - 1_000,
    summary: {
      kind: 'availability', status: 'rejected', scope: 'model', model: blockedModel,
      category: 'rate_limit', httpStatus: 429, blockedUntilMs: now + 3600_000, observedAtMs: now - 1_000,
    },
  };
  const runtime = createAutoProviderRuntime({
    providers: {
      appTypeForCli: () => 'claude',
      listProviders: () => catalog,
      providerSupportsCli: (provider, cli) => provider.compatibleClis.includes(cli),
      modelValidForProvider: (_appType, providerId, model) => catalog.some(item => (
        item.id === providerId && item.modelOptions.includes(model))),
    },
    providerLimitCache: { get: (_appType, id) => (id === 'pro' ? parked : null) },
    limitCacheStaleMs: 60_000,
    now: () => now,
    isCliAvailable: () => true,
  });
  const session = {
    id: 's1', cli: 'claude', provider: 'legacy',
    providerSelection: {
      version: 1, mode: 'auto', protocol: 'anthropic', maxAttempts: 2, sticky: true,
      candidates: [
        { providerId: 'pro', priority: 1, model: proModel },
        { providerId: 'backup', priority: 2 },
      ],
    },
  };
  return { runtime, session };
}

test('a model-scoped cooldown skips the line for that model only', () => {
  const blocked = modelScopedFixture({ proModel: 'fable' });
  const turn = blocked.runtime.beginTurn({ session: blocked.session, turnId: 'alias' });
  assert.equal(turn.initial().providerId, 'backup', 'a bare alias matches the blocked wire model');

  const other = modelScopedFixture({ proModel: 'claude-sonnet-4-5' });
  assert.equal(other.runtime.beginTurn({ session: other.session, turnId: 'other' }).initial().providerId, 'pro',
    'the same account stays eligible for a different model');
});

test('a model-scoped cooldown with an unknown candidate model stays conservative', () => {
  // Neither the candidate nor its provider names a model, so the candidate
  // cannot prove it avoids the blocked one and must be skipped.
  const catalog = [
    { id: 'pro', name: 'Pro', appType: 'claude', apiFormat: 'anthropic', compatibleClis: ['claude'], model: null },
    { id: 'backup', name: 'Backup', appType: 'claude', apiFormat: 'anthropic', compatibleClis: ['claude'], model: 'backup-model' },
  ];
  const runtime = createAutoProviderRuntime({
    providers: {
      appTypeForCli: () => 'claude',
      listProviders: () => catalog,
      providerSupportsCli: () => true,
      modelValidForProvider: () => true,
    },
    providerLimitCache: { get: (_appType, id) => (id === 'pro' ? {
      status: 'ok', kind: 'availability', fetchedAt: 999_000,
      summary: {
        kind: 'availability', status: 'rejected', scope: 'model', model: 'claude-fable-5-1',
        category: 'rate_limit', httpStatus: 429, blockedUntilMs: 1_360_000, observedAtMs: 999_000,
      },
    } : null) },
    limitCacheStaleMs: 60_000,
    now: () => 1_000_000,
    isCliAvailable: () => true,
  });
  const session = {
    id: 's-unknown-model', cli: 'claude', provider: 'legacy',
    providerSelection: {
      version: 1, mode: 'auto', protocol: 'anthropic', maxAttempts: 2, sticky: true,
      candidates: [
        { providerId: 'pro', priority: 1 },
        { providerId: 'backup', priority: 2 },
      ],
    },
  };
  assert.equal(runtime.beginTurn({ session, turnId: 'unknown-model' }).initial().providerId, 'backup',
    'no model on either side means the candidate stays conservatively skipped');
});

test('OpenCode runtime discovers Codex-pool candidates and reads their own quota namespace', () => {
  const now = 1_000_000;
  const getCalls = [];
  const catalogByApp = {
    claude: [],
    codex: [
      { id: 'codex-empty', name: 'Codex Empty', appType: 'codex', apiFormat: 'openai_responses', compatibleClis: ['opencode'], model: 'empty-model', modelOptions: ['empty-model'] },
      { id: 'codex-backup', name: 'Codex Backup', appType: 'codex', apiFormat: 'openai_responses', compatibleClis: ['opencode'], model: 'backup-model', modelOptions: ['backup-model'] },
    ],
  };
  const providers = {
    appTypeForCli: () => 'claude',
    listProviders: appType => catalogByApp[appType] || [],
    providerSupportsCli: (provider, cli) => provider.compatibleClis.includes(cli),
    modelValidForProvider: (appType, providerId, model) => (
      (catalogByApp[appType] || []).some(provider => provider.id === providerId && provider.model === model)
    ),
  };
  const runtime = createAutoProviderRuntime({
    providers,
    providerLimitCache: {
      get(appType, providerId) {
        getCalls.push([appType, providerId]);
        if (providerId !== 'codex-empty') return null;
        return {
          status: 'ok', kind: 'balance', fetchedAt: now - 1_000,
          summary: { kind: 'balance', available: false, total: 0 },
        };
      },
    },
    limitCacheStaleMs: 60_000,
    now: () => now,
  });
  const turn = runtime.beginTurn({
    session: {
      id: 'opencode-session', cli: 'opencode',
      providerSelection: {
        version: 1, mode: 'auto', protocol: 'openai_responses', maxAttempts: 2,
        candidates: [
          { providerId: 'codex-empty', priority: 1 },
          { providerId: 'codex-backup', priority: 2 },
        ],
      },
    },
    turnId: 'opencode-turn',
  });

  assert.equal(turn.initial().providerId, 'codex-backup');
  assert.deepEqual(getCalls, [
    ['codex', 'codex-empty'],
    ['codex', 'codex-backup'],
  ]);
});

test('OpenCode and ZCode fail over across API dialects after a pool is saved and reloaded', () => {
  const { validateProviderSelection, providerSelectionDto } = require('../src/native/binding').autoProviderConfig;
  for (const cli of ['opencode', 'zcode']) {
    const catalog = [
      { id: 'anthropic-route', appType: 'claude', apiFormat: 'anthropic', model: 'claude-model' },
      { id: 'responses-route', appType: 'codex', apiFormat: 'openai_responses', model: 'gpt-model' },
    ];
    const providers = {
      appTypeForCli: () => 'claude',
      appTypesForCli: () => ['claude', 'codex'],
      listProviders: appType => catalog.filter(provider => provider.appType === appType),
      providerSupportsCli: (_provider, lane) => lane === cli,
    };
    for (const explicit of [false, true]) {
      const saved = validateProviderSelection({
        mode: 'auto', sticky: false, candidates: catalog.map(provider => ({
          providerId: provider.id, ...(explicit ? { cli } : {}),
        })),
      }, { cli, providers });
      assert.equal(saved.ok, true, saved.error);
      const events = [];
      const runtime = createAutoProviderRuntime({
        providers, emit: (_sessionId, event) => events.push(event),
      });
      const turn = runtime.beginTurn({
        session: { id: `${cli}-${explicit}`, cli, providerSelection: providerSelectionDto(saved.value) },
        turnId: 'mixed-dialect',
      });
      assert.deepEqual(turn.initial(), {
        providerId: 'anthropic-route', model: 'claude-model', reasonCode: 'auto_initial_selection',
      });
      const next = turn.failover(quotaDecision(), openAttempt());
      assert.equal(next.decision.action, 'retry');
      assert.equal(next.invocationOptions.providerId, 'responses-route');
      assert.equal(next.invocationOptions.model, 'gpt-model');
      assert.deepEqual(events.map(event => event.protocol), ['anthropic', 'openai_responses']);
    }
  }
});

test('observable output and non-provider failures close the cross-provider replay boundary', () => {
  const { runtime, session, events } = fixture({ emptyFetchedAt: 900_000 });
  const turn = runtime.beginTurn({ session, turnId: 'turn-1' });
  turn.initial();
  assert.equal(turn.failover(quotaDecision(), { ...openAttempt(), replayFence: 'visible_output' }), null);
  assert.equal(events.at(-1).reasonCode, 'provider_replay_fence_closed');

  const second = runtime.beginTurn({ session: { ...session, id: 's2' }, turnId: 'turn-2' });
  second.initial();
  assert.equal(second.failover({
    error: { category: 'context_token_limit', phase: 'before_first_token', partialOutput: false, sideEffects: false },
  }, openAttempt()), null);
  assert.equal(events.at(-1).reasonCode, 'category_not_failoverable');
});

test('failover is a blocklist: only local or request-shaped failures stay on the line', () => {
  const blocked = ['cancel_shutdown', 'context_token_limit', 'tool_protocol'];
  for (const category of blocked) {
    for (const httpStatus of [undefined, 400, 499]) {
      const { runtime, session, events } = fixture({ emptyFetchedAt: 900_000 });
      const turn = runtime.beginTurn({ session, turnId: `blocked-${category}-${httpStatus}` });
      turn.initial();
      assert.equal(turn.failover({
        action: 'fail_fast',
        error: { category, httpStatus, phase: 'before_first_token', partialOutput: false, sideEffects: false },
      }, openAttempt()), null, `${category} / ${httpStatus}`);
      assert.equal(events.at(-1).reasonCode, 'category_not_failoverable');
    }
  }
  // Everything else — including an opaque failure with no classified decision
  // and a provider-specific configuration/spawn failure — switches.
  const allowed = {
    adapter_configuration: 'failover_adapter_configuration',
    invalid_request_model: 'failover_invalid_request_model',
    provider_transient: 'failover_provider_transient',
    rate_limit: 'failover_rate_limit',
    billing_quota: 'failover_billing_quota',
    network: 'failover_network',
    timeout: 'failover_timeout',
    authentication_permission: 'failover_authentication_permission',
  };
  for (const [category, reason] of Object.entries(allowed)) {
    const { runtime, session } = fixture({ emptyFetchedAt: 900_000 });
    const turn = runtime.beginTurn({ session, turnId: `allowed-${category}` });
    turn.initial();
    const next = turn.failover({
      action: 'fail_fast',
      error: { category, phase: 'before_first_token', partialOutput: false, sideEffects: false },
    }, openAttempt());
    assert.equal(next.invocationOptions.providerId, 'backup', category);
    assert.equal(next.decision.providerFailover.category, category);
    assert.deepEqual(failoverSafety({ error: { category, phase: 'before_first_token' } }, openAttempt()),
      { ok: true, reason }, category);
  }
  // A missing category is treated as unknown, not as "not failoverable".
  assert.deepEqual(failoverSafety({ error: { phase: 'before_first_token' } }, openAttempt()),
    { ok: true, reason: 'failover_unknown' });
  // A failure that reached Auto with no api-error decision at all (opaque
  // crash, non-zero exit, watchdog kill) still switches to the next line.
  const opaque = fixture({ emptyFetchedAt: 900_000 });
  const opaqueTurn = opaque.runtime.beginTurn({ session: opaque.session, turnId: 'opaque' });
  opaqueTurn.initial();
  const switched = opaqueTurn.failover(null, openAttempt());
  assert.equal(switched.invocationOptions.providerId, 'backup');
});

// Regression: the classifier reads `code: provider_error` and returns
// 'unknown' for this wording. Under the old allowlist that alone kept Auto on
// the full line; under the blocklist an unclassified provider error switches.
test('the OpenCode capacity refusal fails over even though it classifies as unknown', () => {
  const decision = evaluateApiError({
    source: 'opencode_event', provider: 'opencode', code: 'provider_error',
    message: 'AI_APICallError: Upstream request failed: [prefill_cap_refused] the cell is at capacity; retry shortly (after 5 s)',
  }, { source: 'opencode_event', provider: 'opencode', phase: 'before_first_token' });
  assert.ok(['unknown', 'provider_transient'].includes(decision.error.category), decision.error.category);
  assert.equal(failoverSafety(decision, openAttempt()).ok, true);
});

test('a server respawn kill is a local cancellation, never a failover trigger', () => {
  const decision = evaluateApiError({
    source: 'process_stderr', provider: 'opencode', code: 'restart_spawn', message: 'turn cancelled',
  }, { source: 'process_stderr', provider: 'opencode', phase: 'before_first_token' });
  assert.equal(decision.error.category, 'cancel_shutdown');
  assert.equal(failoverSafety(decision, openAttempt()).ok, false);
});

test('unsafe replay reserves a different provider for exactly one fresh handoff turn', () => {
  const { runtime, session, events } = fixture({ emptyFetchedAt: 900_000 });
  session.providerSelection.sticky = false;
  const first = runtime.beginTurn({ session, turnId: 'turn-side-effect' });
  assert.equal(first.initial().providerId, 'empty');
  const attempt = { ...openAttempt(), replayFence: 'side_effect', sideEffectObserved: true };
  assert.equal(first.failover(quotaDecision(), attempt), null,
    'the original logical turn must never be replayed');
  const reservation = first.prepareHandoff(quotaDecision(), attempt);
  assert.equal(reservation.providerId, 'backup');
  assert.equal(events.at(-1).routePhase, 'handoff_pending');

  const handoff = runtime.beginTurn({ session, turnId: 'turn-handoff' });
  assert.equal(handoff.initial().providerId, 'backup');
  const later = runtime.beginTurn({ session, turnId: 'turn-later' });
  assert.equal(later.initial().providerId, 'empty', 'the reservation is one-shot');
});

test('unsafe replay does not prepare a handoff while background work is live', () => {
  const { runtime, session } = fixture({ emptyFetchedAt: 900_000, backgroundActive: true });
  const turn = runtime.beginTurn({ session, turnId: 'turn-background-handoff' });
  turn.initial();
  const attempt = { ...openAttempt(), replayFence: 'side_effect', sideEffectObserved: true };
  assert.equal(turn.prepareHandoff(quotaDecision(), attempt), null);
});

test('handoff stops when every alternate provider is attempted or unavailable', () => {
  const { runtime, session } = fixture({ emptyFetchedAt: 900_000, thirdFetchedAt: 990_000 });
  const turn = runtime.beginTurn({ session, turnId: 'turn-no-alternate' });
  turn.initial();
  assert.equal(turn.failover(quotaDecision(), openAttempt()).invocationOptions.providerId, 'backup');
  const fenced = { ...openAttempt('backup'), replayFence: 'visible_output', visibleOutputObserved: true };
  assert.equal(turn.failover(quotaDecision(), fenced), null);
  assert.equal(turn.prepareHandoff(quotaDecision(), fenced), null);
});

test('every upstream HTTP 4xx can switch providers before output or side effects', () => {
  for (const httpStatus of [400, 401, 402, 403, 404, 405, 408, 409, 410, 422, 429, 451, 499]) {
    const { runtime, session } = fixture({ emptyFetchedAt: 900_000 });
    const turn = runtime.beginTurn({ session, turnId: `turn-${httpStatus}` });
    turn.initial();
    const next = turn.failover({
      action: 'fail_fast',
      error: {
        category: 'invalid_request_model', httpStatus,
        phase: 'before_first_token', partialOutput: false, sideEffects: false,
      },
    }, openAttempt());
    assert.equal(next.invocationOptions.providerId, 'backup', `HTTP ${httpStatus}`);
  }
});

test('HTTP 4xx still cannot cross visible-output, side-effect, or local-cancel fences', () => {
  const decision = {
    action: 'fail_fast',
    error: {
      category: 'invalid_request_model', httpStatus: 418,
      phase: 'before_first_token', partialOutput: false, sideEffects: false,
    },
  };
  const visible = fixture({ emptyFetchedAt: 900_000 });
  const visibleTurn = visible.runtime.beginTurn({ session: visible.session, turnId: 'visible' });
  visibleTurn.initial();
  assert.equal(visibleTurn.failover(decision, { ...openAttempt(), replayFence: 'visible_output' }), null);

  const cancelled = fixture({ emptyFetchedAt: 900_000 });
  const cancelledTurn = cancelled.runtime.beginTurn({ session: cancelled.session, turnId: 'cancelled' });
  cancelledTurn.initial();
  assert.equal(cancelledTurn.failover({
    ...decision, error: { ...decision.error, category: 'cancel_shutdown', httpStatus: 499 },
  }, openAttempt()), null);
});

test('a legacy maxAttempts no longer limits switching: every candidate is tried once', () => {
  // The stored value says 2, but the pool has three lines. The turn must try
  // all three before it reports the pool exhausted, and never retry a line.
  const { runtime, session, events } = fixture({ emptyFetchedAt: 900_000, maxAttempts: 2 });
  const turn = runtime.beginTurn({ session, turnId: 'turn-budget' });
  assert.equal(turn.initial().providerId, 'empty');
  assert.equal(turn.failover(quotaDecision(), openAttempt()).invocationOptions.providerId, 'backup');
  assert.equal(turn.failover(quotaDecision(), openAttempt('backup')).invocationOptions.providerId, 'third');
  const exhausted = turn.failover(quotaDecision(), openAttempt('third'));
  assert.equal(exhausted.terminal, true);
  assert.equal(exhausted.invocationOptions, null);
  assert.equal(exhausted.decision.action, 'fail_fast');
  // Terminal only after the third line failed; the name says the pool, not a
  // legacy per-turn budget.
  assert.equal(exhausted.decision.reason, 'auto_candidate_pool_exhausted');
  assert.deepEqual(events.map(event => event.routePhase), ['selected', 'switched', 'switched', 'exhausted']);
  assert.deepEqual(events.map(event => event.providerId), ['empty', 'backup', 'third', 'third']);
});

test('five candidates: four differently-classified failures reach the fifth, all five exhaust the pool', () => {
  const now = 1_000_000;
  const ids = ['pa', 'pb', 'pc', 'pd', 'pe'];
  const catalog = ids.map((id, index) => ({
    id, name: id.toUpperCase(), appType: 'claude', apiFormat: 'anthropic',
    compatibleClis: ['claude'], model: `m${index}`, modelOptions: [`m${index}`],
  }));
  const providers = {
    appTypeForCli: () => 'claude',
    listProviders: () => catalog,
    providerSupportsCli: provider => provider.compatibleClis.includes('claude'),
    modelValidForProvider: (_appType, providerId, model) => catalog
      .some(item => item.id === providerId && item.model === model),
  };
  const make = () => {
    const events = [];
    const runtime = createAutoProviderRuntime({
      providers,
      providerLimitCache: { get: () => null },
      limitCacheStaleMs: 60_000,
      now: () => now,
      emit: (_sessionId, event) => events.push(event),
    });
    const session = {
      id: 's-five', cli: 'claude', provider: 'legacy',
      providerSelection: {
        version: 1, mode: 'auto', protocol: 'anthropic',
        // Legacy value; the enabled pool (five) governs.
        maxAttempts: 2, sticky: true,
        candidates: ids.map((providerId, index) => ({ providerId, priority: index + 1 })),
      },
    };
    return { runtime, session, events };
  };
  const fail = (category, httpStatus) => ({
    action: 'fail_fast',
    error: { category, httpStatus, phase: 'before_first_token', partialOutput: false, sideEffects: false },
  });
  const failures = [
    fail('rate_limit', 429),
    fail('billing_quota'),
    fail('network'),
    fail('invalid_request_model', 400),
  ];

  const first = make();
  const turn = first.runtime.beginTurn({ session: first.session, turnId: 'five-success' });
  assert.equal(turn.initial().providerId, 'pa');
  for (const [index, decision] of failures.entries()) {
    const next = turn.failover(decision, openAttempt(ids[index]));
    assert.equal(next.invocationOptions.providerId, ids[index + 1], `after ${decision.error.category}`);
  }
  // The fifth line is the turn's route: no terminal, no sixth attempt.
  assert.deepEqual(first.events.map(event => event.providerId), ['pa', 'pb', 'pc', 'pd', 'pe']);
  turn.recordSuccess({ providerId: 'pe' });
  assert.equal(first.events.at(-1).routePhase, 'succeeded');

  const second = make();
  const all = second.runtime.beginTurn({ session: second.session, turnId: 'five-fail' });
  assert.equal(all.initial().providerId, 'pa');
  for (let index = 0; index < ids.length - 1; index += 1) {
    assert.equal(all.failover(fail('network'), openAttempt(ids[index]))
      .invocationOptions.providerId, ids[index + 1]);
  }
  const exhausted = all.failover(fail('network'), openAttempt('pe'));
  assert.equal(exhausted.terminal, true);
  assert.equal(exhausted.decision.reason, 'auto_candidate_pool_exhausted');
  // Exactly one physical attempt per candidate, in order, then the terminal.
  assert.deepEqual(second.events.map(event => event.providerId), [...ids, 'pe']);
  assert.deepEqual(second.events.map(event => event.attemptNo), [1, 2, 3, 4, 5, 5]);
});

test('candidate pool exhaustion is terminal when remaining routes are freshly exhausted', () => {
  const { runtime, session } = fixture({ emptyFetchedAt: 900_000, thirdFetchedAt: 990_000 });
  const turn = runtime.beginTurn({ session, turnId: 'turn-pool' });
  turn.initial();
  turn.failover(quotaDecision(), openAttempt());
  const exhausted = turn.failover(quotaDecision(), openAttempt('backup'));
  assert.equal(exhausted.terminal, true);
  assert.equal(exhausted.decision.action, 'fail_fast');
  assert.equal(exhausted.decision.reason, 'auto_candidate_pool_exhausted');
});

test('pool exhaustion preserves retry intent when the original decision was retryable', () => {
  const { runtime, session } = fixture({ emptyFetchedAt: 900_000, thirdFetchedAt: 990_000 });
  const turn = runtime.beginTurn({ session, turnId: 'turn-pool-retry' });
  turn.initial();
  const retryableDecision = {
    action: 'retry', reason: 'bounded_backoff', delayMs: 1200, attempt: 1,
    error: { category: 'network', phase: 'before_first_token', partialOutput: false, sideEffects: false },
  };
  turn.failover(retryableDecision, openAttempt());
  const exhausted = turn.failover(retryableDecision, openAttempt('backup'));
  assert.equal(exhausted.terminal, true);
  assert.equal(exhausted.decision.action, 'fail_fast');
  assert.equal(exhausted.decision.reason, 'auto_candidate_pool_exhausted');
  assert.equal(exhausted.decision.poolExhausted, true, 'retryable origin must be marked');
  assert.equal(exhausted.decision.error.category, 'network', 'original error category preserved');
});

test('live background tasks fail closed before a provider route switch', () => {
  const { runtime, session, events } = fixture({
    emptyFetchedAt: 900_000, backgroundActive: true,
  });
  const turn = runtime.beginTurn({ session, turnId: 'turn-background' });
  turn.initial();
  const blocked = turn.failover(quotaDecision(), openAttempt());
  assert.equal(blocked.terminal, true);
  assert.equal(blocked.invocationOptions, null);
  assert.equal(blocked.decision.action, 'fail_fast');
  assert.equal(blocked.decision.reason, 'auto_background_tasks_active');
  assert.equal(events.at(-1).routePhase, 'blocked');
  assert.equal(events.at(-1).reasonCode, 'background_tasks_active');
});

test('a successful fallback becomes sticky on the next turn', () => {
  const { runtime, session } = fixture({ emptyFetchedAt: 900_000 });
  const first = runtime.beginTurn({ session, turnId: 'turn-1' });
  first.initial();
  const next = first.failover(quotaDecision(), openAttempt());
  first.recordSuccess({ providerId: next.invocationOptions.providerId });
  const second = runtime.beginTurn({ session, turnId: 'turn-2' });
  assert.equal(second.initial().providerId, 'backup');
});

test('a sticky fallback hands the pool back to an earlier line once its quota recovers', () => {
  const { runtime, session, limits, clock } = fixture({ emptyFetchedAt: 990_000 });
  const first = runtime.beginTurn({ session, turnId: 'turn-1' });
  assert.equal(first.initial().providerId, 'backup');
  first.recordSuccess({ providerId: 'backup' });
  // No fresh reading yet: the aged-out exhaustion verdict still keeps line 1
  // behind the route that actually worked.
  clock.now += 61_000;
  assert.equal(runtime.beginTurn({ session, turnId: 'unmeasured' }).initial().providerId, 'backup');
  // The reset landed and the cache observed it: line 1 is first again.
  limits.set('empty', {
    status: 'ok', kind: 'balance', fetchedAt: clock.now,
    summary: { kind: 'balance', available: true, total: 20 },
    summaryText: '余额 20',
  });
  assert.equal(runtime.beginTurn({ session, turnId: 'recovered' }).initial().providerId, 'empty');
});

test('a recovered line that is still near its limit does not reclaim the route', () => {
  const { runtime, session, limits } = fixture({ emptyFetchedAt: 990_000 });
  const first = runtime.beginTurn({ session, turnId: 'turn-1' });
  assert.equal(first.initial().providerId, 'backup');
  first.recordSuccess({ providerId: 'backup' });
  limits.set('empty', {
    status: 'ok', kind: 'window', fetchedAt: 1_000_000,
    summary: { kind: 'window', windows: [{ usedPercent: 95, resetMs: 2_000_000 }] },
  });
  assert.equal(runtime.beginTurn({ session, turnId: 'nearly-full' }).initial().providerId, 'backup');
});

test('a fallback remains current across cloned selections and expired quota readings until it is exhausted', () => {
  const { runtime, session, limits, clock } = fixture({ emptyFetchedAt: 1_000_000 });
  const first = runtime.beginTurn({ session, turnId: 'initial-backup' });
  assert.equal(first.initial().providerId, 'backup');
  first.recordSuccess({ providerId: 'backup' });
  // The old exhausted reading ages out while the current account nears its
  // limit. Neither of these is a reason to retry the first account.
  for (const usedPercent of [89, 93, 99]) {
    clock.now += 61_000;
    limits.set('backup', {
      status: 'ok', fetchedAt: clock.now,
      summary: { windows: [{ usedPercent }] },
    });
    session.providerSelection = JSON.parse(JSON.stringify(session.providerSelection));
    const turn = runtime.beginTurn({ session, turnId: `usage-${usedPercent}` });
    assert.equal(turn.initial().providerId, 'backup');
    turn.recordSuccess({ providerId: 'backup' });
  }
  exhaust(limits, ['empty', 'backup'], clock.now);
  const final = runtime.beginTurn({ session, turnId: 'backup-exhausted' });
  assert.equal(final.initial().providerId, 'third');
});

test('a selected fallback survives a continuation without a successful turn outcome', () => {
  const { runtime, session } = fixture();
  const first = runtime.beginTurn({ session, turnId: 'partial-turn' });
  assert.equal(first.initial().providerId, 'empty');
  assert.equal(first.failover(quotaDecision(), openAttempt()).invocationOptions.providerId, 'backup');
  session.providerSelection = JSON.parse(JSON.stringify(session.providerSelection));
  assert.equal(runtime.beginTurn({ session, turnId: 'continuation' }).initial().providerId, 'backup');
});

test('a runtime restart restores only a last route whose policy signature still matches', () => {
  const { session, providers } = fixture();
  session.autoProviderLastRoute = {
    providerId: 'backup', cli: 'claude', selectionKey: selectionKey(session.providerSelection),
  };
  const restarted = createAutoProviderRuntime({ providers });
  assert.equal(restarted.beginTurn({ session, turnId: 'restored' }).initial().providerId, 'backup');

  session.providerSelection = {
    ...session.providerSelection,
    candidates: session.providerSelection.candidates.map(candidate => ({ ...candidate,
      priority: candidate.providerId === 'third' ? 1 : candidate.priority + 1,
    })),
  };
  const changed = createAutoProviderRuntime({ providers });
  assert.equal(changed.beginTurn({ session, turnId: 'changed-pool' }).initial().providerId, 'third');
  // The same policy change also invalidates a live runtime's sticky route.
  assert.equal(restarted.beginTurn({ session, turnId: 'changed-live' }).initial().providerId, 'third');
});

test('an unsigned legacy last route restores only an enabled line on its current lane and model', () => {
  const cases = [
    { label: 'valid', expected: 'backup' },
    { label: 'old-model', route: { model: 'removed-model' }, expected: 'empty' },
    { label: 'wrong-cli', route: { cli: 'codex' }, expected: 'empty' },
    { label: 'missing-provider', route: { providerId: 'removed' }, expected: 'empty' },
    { label: 'disabled', disable: true, expected: 'empty' },
    { label: 'sticky-off', sticky: false, expected: 'empty' },
  ];
  for (const item of cases) {
    const { session, providers } = fixture({ maxAttempts: 2 });
    session.autoProviderLastRoute = { providerId: 'backup', model: 'backup-model', ...item.route };
    if (item.disable) session.providerSelection.candidates[1].enabled = false;
    if (item.sticky === false) session.providerSelection.sticky = false;
    const runtime = createAutoProviderRuntime({ providers });
    assert.equal(runtime.beginTurn({ session, turnId: item.label }).initial().providerId,
      item.expected, item.label);
  }
});

test('a legacy auto-model route must match a model currently served by that provider', () => {
  for (const model of ['backup-alternate', 'removed-model', 'empty-model']) {
    const { session, providers } = fixture();
    providers.listProviders().find(provider => provider.id === 'backup').modelOptions.push('backup-alternate');
    session.providerSelection.candidates = session.providerSelection.candidates.map(candidate => ({
      ...candidate, tier: candidate.providerId === 'third' ? 'strong' : 'weak',
      ...(candidate.providerId === 'backup' ? { autoModel: true } : {}),
    }));
    session.providerSelection.routing = { provider: 'jev', tiers: ['weak', 'strong'], onUnknown: 'priority' };
    session.autoProviderLastRoute = { providerId: 'backup', model };
    const runtime = createAutoProviderRuntime({ providers, priceTable: null });
    const expected = model === 'backup-alternate' ? 'backup' : 'empty';
    assert.equal(runtime.beginTurn({ session, turnId: model }).initial().providerId, expected, model);
  }
});

test('a present null or wrong signature cannot use legacy route recovery', () => {
  for (const key of [null, 'another-pool', '']) {
    const { session, providers } = fixture();
    session.autoProviderLastRoute = {
      providerId: 'backup', model: 'backup-model', cli: 'claude', selectionKey: key,
    };
    const runtime = createAutoProviderRuntime({ providers });
    assert.equal(runtime.beginTurn({ session, turnId: `key-${key}` }).initial().providerId, 'empty');
  }
});

test('cloning a cross-CLI selection preserves a pending handoff reservation', () => {
  const { runtime, session } = crossFixture();
  const turn = runtime.beginTurn({ session, turnId: 'source' });
  assert.equal(turn.initial().providerId, 'claude-a');
  turn.failover(quotaDecision(), openAttempt('claude-a'));
  const pending = turn.prepareHandoff(quotaDecision(), openAttempt('claude-b'));
  assert.equal(pending.cli, 'codex');
  session.providerSelection = JSON.parse(JSON.stringify(session.providerSelection));
  assert.throws(() => runtime.beginTurn({ session, turnId: 'handoff-before-switch' }), {
    code: 'AUTO_PROVIDER_CLI_SWITCH_REQUIRED',
  });
  assert.deepEqual(runtime.pendingCliSwitch(session.id, session.cli), pending);
  for (let retry = 0; retry < 12; retry += 1) {
    assert.equal(runtime.planTurn({ session, text: '继续' }).cli, 'codex');
  }
  session.cli = 'codex';
  session.providerSelection = JSON.parse(JSON.stringify(session.providerSelection));
  const next = runtime.beginTurn({ session, turnId: 'target' });
  assert.equal(next.initial().providerId, pending.providerId);
});

test('sticky=false re-enters priority order on every turn and after runtime restart', () => {
  const { runtime, session } = fixture({ emptyFetchedAt: 900_000 });
  session.providerSelection = { ...session.providerSelection, sticky: false };
  const first = runtime.beginTurn({ session, turnId: 'turn-1' });
  assert.equal(first.initial().providerId, 'empty');
  const fallback = first.failover(quotaDecision(), openAttempt());
  assert.equal(fallback.invocationOptions.providerId, 'backup');
  first.recordSuccess({ providerId: 'backup' });
  assert.equal(runtime.beginTurn({ session, turnId: 'turn-2' }).initial().providerId, 'empty');

  const restarted = fixture({ emptyFetchedAt: 900_000 });
  restarted.session.providerSelection = { ...restarted.session.providerSelection, sticky: false };
  assert.equal(restarted.runtime.beginTurn({
    session: restarted.session, turnId: 'turn-after-restart',
  }).initial().providerId, 'empty');
});

test('replacing or clearing the selection resets in-memory stickiness and route state', () => {
  const { runtime, session } = fixture({ emptyFetchedAt: 900_000 });
  const first = runtime.beginTurn({ session, turnId: 'turn-1' });
  first.initial();
  const next = first.failover(quotaDecision(), openAttempt());
  first.recordSuccess({ providerId: next.invocationOptions.providerId });
  assert.equal(runtime.snapshot(session.id).providerId, 'backup');

  runtime.beginTurn({ session: { ...session, providerSelection: null }, turnId: 'manual' });
  assert.equal(runtime.snapshot(session.id), null);

  const replaced = runtime.beginTurn({
    session: { ...session, providerSelection: { ...session.providerSelection } },
    turnId: 'turn-2',
  });
  assert.equal(replaced.initial().providerId, 'empty');
});

// ── planning a lane switch (cross-CLI pools) ─────────────────────────────────

test('a failover pool stays on its lane while any line there is usable', () => {
  const { runtime, session, events } = crossFixture();
  assert.equal(runtime.planTurn({ session, text: '继续' }), null);
  assert.deepEqual(events, []);
});

test('a failover pool switches lanes once its own lane is spent', () => {
  const { runtime, session, events } = crossFixture({ exhausted: ['claude-a', 'claude-b'] });
  const planned = runtime.planTurn({ session, text: '继续' });
  assert.deepEqual(planned, {
    cli: 'codex', fromCli: 'claude', providerId: 'codex-b', providerName: 'Codex B',
    model: 'codex-b-model', reasonCode: 'auto_cli_failover',
  });
  assert.equal(events.length, 1);
  assert.equal(events[0].type, 'provider_auto_route');
  assert.equal(events[0].routePhase, 'cli_switch_planned');
  assert.equal(events[0].cli, 'codex');
  assert.equal(events[0].fromCli, 'claude');
  assert.equal(events[0].providerId, 'codex-b');
  assert.equal(events[0].reasonCode, 'auto_cli_failover');
  assert.equal(events[0].tier, null);
  assert.equal(events[0].routing, null);
  // Nothing was priced: a planned lane switch carries no price fields.
  assert.equal('price' in events[0], false);
  // Re-planning is idempotent while the reservation stands.
  assert.deepEqual(runtime.planTurn({ session, text: '继续' }), planned);
});

test('an unapplied CLI switch rejects the old lane and preserves the reservation for recovery', () => {
  const { runtime, session, events } = crossFixture({ exhausted: ['claude-a', 'claude-b'] });
  session.providerSelection.candidates.find(row => row.providerId === 'codex-b').effort = 'minimal';
  assert.equal(runtime.pendingCliSwitch(session.id, session.cli), null);
  const planned = runtime.planTurn({ session, text: '继续' });
  const pending = runtime.pendingCliSwitch(session.id, session.cli);
  assert.equal(pending.cli, planned.cli);
  assert.equal(pending.providerId, planned.providerId);
  assert.equal(Object.isFrozen(pending), true);
  assert.equal(runtime.pendingCliSwitch(session.id, planned.cli), null);
  assert.equal(runtime.pendingCliSwitch('unknown-session', session.cli), null);
  const before = runtime.snapshot(session.id);
  const eventCount = events.length;

  for (let attempt = 0; attempt < 2; attempt += 1) {
    assert.throws(() => runtime.beginTurn({ session, turnId: 'wrong-lane' }), {
      name: 'AutoProviderError', code: 'AUTO_PROVIDER_CLI_SWITCH_REQUIRED',
    });
    assert.deepEqual(runtime.pendingCliSwitch(session.id, session.cli), pending);
    assert.deepEqual(runtime.snapshot(session.id), before);
    assert.equal(events.length, eventCount, 'a deferred switch must not narrate pool exhaustion');
  }

  session.cli = planned.cli;
  const recovered = runtime.beginTurn({ session, turnId: 'recovered' });
  const invocation = recovered.initial();
  assert.equal(invocation.providerId, planned.providerId);
  assert.equal(invocation.effort, 'minimal');
  assert.equal(runtime.pendingCliSwitch(session.id, 'claude'), null, 'selection consumes the reservation');
});

const TIERED_CANDIDATES = [
  { providerId: 'claude-a', priority: 1, tier: 'strong', cli: 'claude' },
  { providerId: 'claude-b', priority: 2, tier: 'strong', cli: 'claude' },
  { providerId: 'codex-a', priority: 3, tier: 'weak', cli: 'codex' },
  { providerId: 'codex-b', priority: 4, tier: 'weak', cli: 'codex' },
];

function weakVerdictStore() {
  return createAutoProviderRouting({
    jev: { classify: async () => ({ ok: true, tier: 'weak', reasonCode: 'jev_choice' }) },
    now: () => 1_000_000,
    ttlMs: 60_000,
  });
}

test('a routing pool follows a verdict that lives on another lane', async () => {
  const { runtime, session, events, providers } = crossFixture({
    cliSwitch: 'routing',
    candidates: TIERED_CANDIDATES,
    selectionRouting: { provider: 'jev', tiers: ['weak', 'strong'] },
    routingStore: weakVerdictStore(),
  });
  await runtime.prepareTurn({ session, text: '简单的问题', providers });
  // The verdict is what picks the lane: a routing pool does not wait for its
  // own lane to run dry the way a failover pool does.
  const planned = runtime.planTurn({ session, text: '简单的问题' });
  assert.equal(planned.cli, 'codex');
  assert.equal(planned.providerId, 'codex-a');
  assert.equal(planned.reasonCode, 'auto_cli_routing');
  assert.equal(events[0].routePhase, 'cli_switch_planned');
  assert.equal(events[0].reasonCode, 'auto_cli_routing');
});

test('a failover pool ignores a verdict from another lane while its own is usable', async () => {
  const { runtime, session, events, providers } = crossFixture({
    candidates: TIERED_CANDIDATES,
    selectionRouting: { provider: 'jev', tiers: ['weak', 'strong'] },
    routingStore: weakVerdictStore(),
  });
  await runtime.prepareTurn({ session, text: '简单的问题', providers });
  // The same verdict on a failover pool: the claude lane still has a line, and
  // switching lanes costs a handoff, so the weaker-but-local line wins.
  assert.equal(runtime.planTurn({ session, text: '简单的问题' }), null);
  assert.deepEqual(events, []);
});

test('a tie under routing policy stays on the lane the session already runs on', () => {
  const { runtime, session, events } = crossFixture({
    cliSwitch: 'routing',
    candidates: [
      { providerId: 'claude-a', priority: 1, cli: 'claude' },
      { providerId: 'claude-b', priority: 11, cli: 'claude' },
      { providerId: 'codex-a', priority: 1, cli: 'codex' },
      { providerId: 'codex-b', priority: 11, cli: 'codex' },
    ],
  });
  // Leaving the lane costs a handoff, so an equal pick must not.
  assert.equal(runtime.planTurn({ session, text: '随便看看' }), null);
  assert.deepEqual(events, []);
});

test('an unavailable lane is not newly planned and an existing reservation survives until recovery', () => {
  const { runtime, session, events, state } = crossFixture({
    exhausted: ['claude-a', 'claude-b'],
  });
  state.disabledCli = 'codex';
  assert.equal(runtime.planTurn({ session, text: '继续' }), null);
  assert.deepEqual(events, []);
  // The lane was up when the plan was made; temporary unavailability must
  // defer configuration admission without dropping its destination.
  state.disabledCli = null;
  assert.equal(runtime.planTurn({ session, text: '继续' }).cli, 'codex');
  state.disabledCli = 'codex';
  assert.equal(runtime.planTurn({ session, text: '继续' }), null);
  assert.equal(runtime.pendingCliSwitch(session.id, session.cli).cli, 'codex');
  assert.throws(() => runtime.beginTurn({ session, turnId: 'unapplied' }), {
    code: 'AUTO_PROVIDER_CLI_SWITCH_REQUIRED',
  });
  state.disabledCli = null;
  for (let retry = 0; retry < 12; retry += 1) {
    assert.equal(runtime.planTurn({ session, text: '继续' }).cli, 'codex');
  }
  session.cli = 'codex';
  const recovered = runtime.beginTurn({ session, turnId: 'recovered' });
  assert.equal(recovered.initial().providerId, 'codex-b');
  assert.equal(runtime.pendingCliSwitch(session.id, 'claude'), null);
});

test('the hop budget caps lane switches and a successful turn resets it', () => {
  // Count actual new reservations, not repeated reads while a switch is busy.
  // The four-line pool allows four lane switches without a successful turn.
  const { runtime, session, limits } = crossFixture({
    exhausted: ['claude-a', 'claude-b'], maxAttempts: 2,
  });
  for (let hop = 0; hop < 4; hop += 1) {
    limits.clear();
    exhaust(limits, session.cli === 'claude' ? ['claude-a', 'claude-b'] : ['codex-a', 'codex-b']);
    const planned = runtime.planTurn({ session, text: '继续' });
    assert.equal(planned.cli, session.cli === 'claude' ? 'codex' : 'claude');
    for (let retry = 0; retry < 6; retry += 1) {
      assert.deepEqual(runtime.planTurn({ session, text: '继续' }), planned);
    }
    session.cli = planned.cli;
    const switched = runtime.beginTurn({ session, turnId: `hop-${hop}` });
    assert.equal(switched.initial().providerId, planned.providerId);
  }
  // Four switches is the whole pool: a pool with every lane failing would
  // otherwise hand the session back and forth forever.
  limits.clear();
  exhaust(limits, ['claude-a', 'claude-b']);
  assert.equal(runtime.planTurn({ session, text: '继续' }), null);

  limits.clear();
  const turn = runtime.beginTurn({ session, turnId: 'turn-lane', promptText: '继续' });
  assert.equal(turn.initial().providerId, 'claude-a');
  turn.recordSuccess({ providerId: 'claude-a' });
  exhaust(limits, ['claude-a', 'claude-b']);
  assert.equal(runtime.planTurn({ session, text: '继续' }).cli, 'codex');
});

test('an independent scheduled delivery has a fresh hop budget after a failed chain', () => {
  const { runtime, session, limits } = crossFixture({});
  const plan = (clientMsgId, extra = {}) => runtime.planTurn({
    session, text: 'run', turnOptions: { clientMsgId, ...extra },
  });
  for (let hop = 0; hop < 4; hop++) {
    limits.clear();
    exhaust(limits, session.cli === 'claude' ? ['claude-a', 'claude-b'] : ['codex-a', 'codex-b']);
    const next = hop === 0 ? plan('scheduled-1') : plan('handoff-' + hop, { originContinue: true });
    session.cli = next.cli;
    assert.equal(runtime.beginTurn({ session, turnId: 'turn-' + hop }).initial().providerId, next.providerId);
  }
  limits.clear();
  exhaust(limits, ['claude-a', 'claude-b']);
  assert.equal(plan('scheduled-1'), null);
  assert.equal(plan('background', { bgTaskIds: ['task'] }), null);
  assert.equal(plan('handoff-last', { originContinue: true }), null);
  assert.equal(plan('scheduled-2').cli, 'codex');
});

test('a background notification never moves to an unrelated CLI', () => {
  const { runtime, session, events } = crossFixture({ exhausted: ['claude-a', 'claude-b'] });
  // A background report belongs to the CLI whose tools it reports on: an
  // empty claude lane does not send it to codex.
  assert.equal(runtime.planTurn({ session, text: '任务完成', turnOptions: { bgTaskIds: ['bg-1'] } }), null);
  assert.equal(runtime.planTurn({ session, text: '任务完成', turnOptions: { bgToolUseIds: ['tool-1'] } }), null);
  assert.deepEqual(events, []);
});

test('a background notification falls back to the sibling adapter when its lane is empty', () => {
  const candidates = [
    { providerId: 'codex-b', priority: 1, cli: 'codex' },
    { providerId: 'claude-a', priority: 2, cli: 'claude' },
    { providerId: 'claude-b', priority: 3, cli: 'claude-exp' },
  ];
  const fixture = crossFixture({ candidates });
  fixture.providers.listProviders('claude').find(item => item.id === 'claude-b').compatibleClis.push('claude-exp');
  // The lane still has a usable line: the notification stays home.
  assert.equal(fixture.runtime.planTurn({
    session: fixture.session, text: '任务完成', turnOptions: { bgTaskIds: ['bg-1'] },
  }), null);
  assert.deepEqual(fixture.events, []);
  // The incident: the only claude-lane line is out of quota. Without a
  // fallback every redelivery of the notification found an empty pool.
  exhaust(fixture.limits, ['claude-a']);
  const planned = fixture.runtime.planTurn({
    session: fixture.session, text: '任务完成', turnOptions: { bgTaskIds: ['bg-1'] },
  });
  assert.equal(planned.cli, 'claude-exp');
  assert.equal(planned.providerId, 'claude-b');
  assert.equal(planned.reasonCode, 'auto_cli_background_fallback');
  assert.equal(fixture.events[0].routePhase, 'cli_switch_planned');
});

test('a background notification does not consume the next message\'s routing verdict', async () => {
  const { runtime, session, providers } = crossFixture({
    cliSwitch: 'routing',
    candidates: TIERED_CANDIDATES,
    selectionRouting: { provider: 'jev', tiers: ['weak', 'strong'] },
    routingStore: weakVerdictStore(),
  });
  await runtime.prepareTurn({ session, text: '简单的问题', providers });
  assert.equal(runtime.planTurn({
    session, text: '简单的问题', turnOptions: { bgTaskIds: ['bg-1'] },
  }), null);
  const planned = runtime.planTurn({ session, text: '简单的问题' });
  assert.equal(planned.cli, 'codex');
  assert.equal(planned.reasonCode, 'auto_cli_routing');
});

test('a continuation stays on its lane while that lane still has a usable line', () => {
  const { runtime, session, events } = crossFixture();
  assert.equal(runtime.planTurn({ session, text: '继续', turnOptions: { originContinue: true } }), null);
  assert.deepEqual(events, []);
  // One line left on the lane is enough to keep the continuation home.
  const partial = crossFixture({ exhausted: ['claude-b'] });
  assert.equal(partial.runtime.planTurn({
    session: partial.session, text: '继续', turnOptions: { originContinue: true },
  }), null);
  assert.deepEqual(partial.events, []);
});

test('a continuation escapes its lane once every line there is exhausted', () => {
  // Staying would only fail at preparation and be re-admitted forever, so the
  // continuation earns the cross-lane escape a fresh turn already has.
  const { runtime, session, events } = crossFixture({ exhausted: ['claude-a', 'claude-b'] });
  const planned = runtime.planTurn({ session, text: '继续', turnOptions: { originContinue: true } });
  assert.equal(planned.cli, 'codex');
  assert.deepEqual(events.map(event => event.routePhase), ['cli_switch_planned']);
  // Still a continuation on the next call: the reservation is what carries it.
  assert.equal(runtime.planTurn({ session, text: '继续', turnOptions: { originContinue: true } }).cli, 'codex');
});

test('a message the user sent is not held back by the continuation rule', () => {
  const { runtime, session } = crossFixture({ exhausted: ['claude-a', 'claude-b'] });
  assert.equal(runtime.planTurn({
    session, text: '继续', turnOptions: { originContinue: true, directUserInput: true },
  }).cli, 'codex');
});

test('the turn after a plan starts on the reserved line of the new lane', () => {
  // codex-b is the lane's first pick but is momentarily out of quota when the
  // plan is made, so the reservation is for codex-a.
  const { runtime, session, events, limits } = crossFixture({
    exhausted: ['claude-a', 'claude-b', 'codex-b'],
  });
  const planned = runtime.planTurn({ session, text: '继续' });
  assert.equal(planned.cli, 'codex');
  assert.equal(planned.providerId, 'codex-a');

  limits.clear();
  session.cli = 'codex'; // the switch runtime moved the session before the turn
  const turn = runtime.beginTurn({ session, turnId: 'turn-lane', promptText: '继续' });
  // Priority order would start on codex-b now that it is back; the reservation
  // outranks it, because the plan was made for this turn.
  assert.deepEqual(turn.initial(), {
    providerId: 'codex-a', model: 'codex-a-model', reasonCode: 'auto_initial_selection',
  });
  const selected = events.filter(event => event.routePhase === 'selected').at(-1);
  assert.equal(selected.providerId, 'codex-a');
  assert.equal(selected.cli, 'codex');
  assert.equal('price' in selected, false);
  // After the reservation is consumed, the selected route remains current.
  const later = runtime.beginTurn({ session, turnId: 'turn-next', promptText: '继续' });
  assert.equal(later.initial().providerId, 'codex-a');
});

test('a legacy single-lane pool never plans a switch and keeps its event shape', () => {
  const { runtime, session, events } = fixture({ emptyFetchedAt: 900_000 });
  assert.equal(runtime.planTurn({ session, text: '你好' }), null);
  const turn = runtime.beginTurn({ session, turnId: 'turn-legacy' });
  assert.equal(turn.initial().providerId, 'empty');
  assert.ok(events.length > 0);
  for (const event of events) {
    assert.equal('cli' in event, false);
    assert.equal('price' in event, false);
    assert.equal('priceSource' in event, false);
  }
});

// ── price-tiered pools ───────────────────────────────────────────────────────

const PRICE_NOW = 3_000_000;

// Each spec is one route: its models are its own, and a plain line runs on the
// first of them. `ladder` stands in for the ladder the runtime derives from the
// price table (they are asserted to agree through the tier a turn lands on).
function pricePool({ specs, ladder, verdictTier = null, maxAttempts = 2 }) {
  const prices = {};
  const catalog = specs.map(spec => {
    const models = Object.keys(spec.prices);
    Object.assign(prices, spec.prices);
    return {
      id: spec.id, name: spec.id, appType: 'claude', apiFormat: 'anthropic',
      compatibleClis: ['claude'], model: models[0], modelOptions: models,
    };
  });
  const providers = {
    appTypeForCli: () => 'claude',
    appTypesForCli: () => ['claude'],
    listProviders: () => catalog,
    providerSupportsCli: (provider, cli) => provider.compatibleClis.includes(cli),
    modelValidForProvider: () => true,
  };
  const events = [];
  const routing = createAutoProviderRouting({
    jev: {
      classify: async () => ({
        ok: true, tier: verdictTier || ladder[0], reasonCode: 'jev_choice', latencyMs: 4,
      }),
    },
    now: () => PRICE_NOW,
    ttlMs: 60_000,
    resolveLadder: ({ selection }) => (
      selection.routing.tiering === 'price' ? ladder : selection.routing.tiers
    ),
  });
  const runtime = createAutoProviderRuntime({
    providers,
    routing,
    priceTable: {
      lookup: model => (model in prices
        ? { blended: prices[model], input: 0, output: 0, model, source: 'stub' }
        : null),
    },
    providerLimitCache: { get: () => null },
    limitCacheStaleMs: 60_000,
    now: () => PRICE_NOW,
    emit: (_sessionId, event) => events.push(event),
    hasLiveBackgroundTasks: () => false,
  });
  const session = {
    id: 's-price', cli: 'claude', provider: 'legacy-concrete',
    providerSelection: {
      version: 1, mode: 'auto', protocol: 'anthropic', maxAttempts, sticky: false,
      candidates: specs.map(spec => ({
        providerId: spec.id, priority: spec.priority, enabled: true,
        ...(spec.autoModel ? { autoModel: true } : {}),
      })),
      routing: { provider: 'jev', tiering: 'price' },
    },
  };
  return { runtime, session, events, providers };
}

async function priceTurn(pool, text = '改个 typo', turnId = 't1') {
  await pool.runtime.prepareTurn({ session: pool.session, text, providers: pool.providers });
  return pool.runtime.beginTurn({ session: pool.session, turnId, promptText: text });
}

test('a price-tiered turn runs on the line its ladder judged, and audits the price', async () => {
  const specs = [
    { id: 'cheap', priority: 1, prices: { 'cheap-m': 1 } },
    { id: 'pricey', priority: 2, prices: { 'pricey-m': 10 } },
  ];
  const easy = pricePool({ specs, ladder: ['p1', 'p2'], verdictTier: 'p1' });
  const easyTurn = await priceTurn(easy);
  assert.deepEqual(easyTurn.initial(), {
    providerId: 'cheap', model: 'cheap-m', reasonCode: 'auto_initial_selection',
  });
  assert.equal(easyTurn.routing.source, 'jev');
  assert.equal(easyTurn.routing.tier, 'p1');
  assert.equal(easyTurn.routing.tierCount, 2);
  const selected = easy.events.at(-1);
  assert.equal(selected.routePhase, 'selected');
  assert.equal(selected.tier, 'p1');
  assert.equal(selected.preferredTier, 'p1');
  assert.equal(selected.price, 1);
  assert.equal(selected.priceSource, 'stub');
  // Still one lane: no lane field on the event.
  assert.equal('cli' in selected, false);

  const hard = pricePool({ specs, ladder: ['p1', 'p2'], verdictTier: 'p2' });
  const hardTurn = await priceTurn(hard, '重构整个 provider 层', 't2');
  assert.equal(hardTurn.initial().providerId, 'pricey');
  assert.equal(hard.events.at(-1).price, 10);
});

test('inside one price tier the cheaper line wins, and priority only breaks its ties', async () => {
  // Six distinct prices over four rungs: the two cheapest share p1.
  const pool = pricePool({
    ladder: ['p1', 'p2', 'p3', 'p4'],
    verdictTier: 'p1',
    specs: [
      { id: 'p2-cheap', priority: 1, prices: { 'p2-cheap-m': 2 } },
      { id: 'p1-cheap', priority: 9, prices: { 'p1-cheap-m': 1 } },
      { id: 'p3', priority: 3, prices: { 'p3-m': 3 } },
      { id: 'p4', priority: 4, prices: { 'p4-m': 4 } },
      { id: 'p5', priority: 5, prices: { 'p5-m': 5 } },
      { id: 'p6', priority: 6, prices: { 'p6-m': 6 } },
    ],
  });
  const turn = await priceTurn(pool);
  // Priority would start on p2-cheap; the ladder says both are p1, and inside a
  // rung the cheaper line goes first.
  assert.equal(turn.initial().providerId, 'p1-cheap');
  assert.equal(turn.routing.tierCount, 4);
  assert.equal(pool.events.at(-1).price, 1);
});

// ── manual tiering with an auto-model line ───────────────────────────────────

function manualPool({ candidates, prices = {}, verdictTier = 'simple', catalog = null, tiers = null }) {
  const now = 1_000_000;
  const list = catalog || [
    { id: 'flex', name: 'Flex', appType: 'claude', apiFormat: 'anthropic', compatibleClis: ['claude'], model: 'flex-cheap', modelOptions: ['flex-cheap', 'flex-pricey'] },
    { id: 'fixed', name: 'Fixed', appType: 'claude', apiFormat: 'anthropic', compatibleClis: ['claude'], model: 'fixed-m', modelOptions: ['fixed-m'] },
    { id: 'heavy', name: 'Heavy', appType: 'claude', apiFormat: 'anthropic', compatibleClis: ['claude'], model: 'heavy-m', modelOptions: ['heavy-m'] },
  ];
  const providers = {
    appTypeForCli: () => 'claude',
    appTypesForCli: () => ['claude'],
    listProviders: () => list,
    providerSupportsCli: (provider, cli) => provider.compatibleClis.includes(cli),
    modelValidForProvider: () => true,
  };
  const events = [];
  const routing = createAutoProviderRouting({
    jev: { classify: async () => ({ ok: true, tier: verdictTier, reasonCode: 'jev_choice' }) },
    now: () => now,
    ttlMs: 60_000,
  });
  const runtime = createAutoProviderRuntime({
    providers,
    routing,
    // The manual ladder needs prices only as a sort key, so a stub keeps the
    // shared table (and its background refresh) out of the test.
    priceTable: { lookup: model => (model in prices
      ? { blended: prices[model], input: 0, output: 0, model, source: 'stub' } : null) },
    providerLimitCache: { get: () => null },
    limitCacheStaleMs: 60_000,
    now: () => now,
    emit: (_sessionId, event) => events.push(event),
    hasLiveBackgroundTasks: () => false,
  });
  const session = {
    id: 's-manual', cli: 'claude', provider: 'legacy-concrete',
    providerSelection: {
      version: 1, mode: 'auto', maxAttempts: 2, sticky: false, candidates,
      routing: { provider: 'jev', tiers: tiers || [...new Set(candidates.map(c => c.tier))] },
    },
  };
  return { runtime, session, providers, events };
}

test('a manual ladder expands an auto-model line and tries its cheapest model first', async () => {
  const pool = manualPool({
    prices: { 'flex-cheap': 1, 'flex-pricey': 9 },
    candidates: [
      { providerId: 'flex', priority: 1, autoModel: true, tier: 'simple' },
      { providerId: 'fixed', priority: 2, model: 'fixed-m', tier: 'complex' },
    ],
  });
  await pool.runtime.prepareTurn({ session: pool.session, text: '改个 typo', providers: pool.providers });
  const turn = pool.runtime.beginTurn({ session: pool.session, turnId: 't-manual', promptText: '改个 typo' });
  // The verdict lands on 'simple'; both variants of flex keep that tier, and the
  // cheaper one is tried first even though it is not the provider's default.
  assert.deepEqual(turn.initial(), {
    providerId: 'flex', model: 'flex-cheap', reasonCode: 'auto_initial_selection',
  });
  assert.equal(turn.routing.tier, 'simple');
  // The price that ordered the variants is an internal sort key: a manual pool
  // never reports one, unlike a price-tiered pool whose event audits it.
  const selected = pool.events.at(-1);
  assert.equal('price' in selected, false);
  assert.equal('priceSource' in selected, false);
});

test('a manual auto-model variant with no known price still runs, ranked last in its tier', async () => {
  const pool = manualPool({
    prices: { 'fixed-m': 2 },
    candidates: [
      { providerId: 'flex', priority: 1, autoModel: true, tier: 'simple' },
      { providerId: 'fixed', priority: 9, model: 'fixed-m', tier: 'simple' },
      { providerId: 'heavy', priority: 50, model: 'heavy-m', tier: 'complex' },
    ],
  });
  await pool.runtime.prepareTurn({ session: pool.session, text: '改个 typo', providers: pool.providers });
  // Both lines are hand-tagged 'simple', so the tier cannot separate them. The
  // auto-model line's models have no price, which only ranks them *last* inside
  // the tier — the line is still eligible, and never dropped for being unpriced.
  const turn = pool.runtime.beginTurn({ session: pool.session, turnId: 't-manual-noprice', promptText: '改个 typo' });
  const first = turn.initial();
  assert.equal(first.providerId, 'fixed');
  assert.equal(first.model, 'fixed-m');
});

// ── OpenCode native pool candidates ──────────────────────────────────────────

function opencodeProviders() {
  return {
    appTypeForCli: cli => (cli === 'codex' ? 'codex' : 'claude'),
    appTypesForCli: () => ['claude', 'codex'],
    listProviders: () => [],
    providerSupportsCli: () => true,
    modelValidForProvider: () => true,
  };
}

test('a native OpenCode line is a pool candidate whose models come from the opencode cache', async () => {
  const { _setCacheForTest, _resetCacheForTest } = require('../src/native/binding').openCodeModels;
  _setCacheForTest(Date.now(), [
    { provider: 'opencode', model: 'big-pickle', label: 'opencode/big-pickle' },
    { provider: 'opencode', model: 'grok-code', label: 'opencode/grok-code' },
    { provider: 'opencodego', model: 'kimi-k2', label: 'opencodego/kimi-k2' },
  ]);
  try {
    const providers = opencodeProviders();
    const routing = createAutoProviderRouting({
      jev: { classify: async () => ({ ok: true, tier: 'simple', reasonCode: 'jev_choice' }) },
      now: () => 1_000_000,
      ttlMs: 60_000,
    });
    const runtime = createAutoProviderRuntime({
      providers,
      routing,
      priceTable: { lookup: () => null },
      providerLimitCache: { get: () => null },
      limitCacheStaleMs: 60_000,
      now: () => 1_000_000,
      emit: () => {},
      hasLiveBackgroundTasks: () => false,
    });
    const session = {
      id: 's-native', cli: 'opencode', provider: 'legacy-concrete',
      providerSelection: {
        version: 1, mode: 'auto', maxAttempts: 2, sticky: false,
        candidates: [
          { providerId: 'opencode-native:opencode', cli: 'opencode', autoModel: true, priority: 1, tier: 'simple' },
          { providerId: 'opencode-native:opencodego', cli: 'opencode', model: 'opencodego/kimi-k2', priority: 2, tier: 'complex' },
        ],
        routing: { provider: 'jev', tiers: ['simple', 'complex'] },
      },
    };
    await runtime.prepareTurn({ session, text: '改个 typo', providers });
    const turn = runtime.beginTurn({ session, turnId: 't-native', promptText: '改个 typo' });
    // The auto-model native line expands over the cache's `<id>/<model>` ids for
    // the id it names, and the verdict picks one of them.
    assert.deepEqual(turn.initial(), {
      providerId: 'opencode-native:opencode', model: 'opencode/big-pickle',
      reasonCode: 'auto_initial_selection',
    });
  } finally {
    _resetCacheForTest();
  }
});

test('a native OpenCode line without a cached model list still routes on its default', () => {
  const { _resetCacheForTest } = require('../src/native/binding').openCodeModels;
  _resetCacheForTest();
  const providers = opencodeProviders();
  const events = [];
  const runtime = createAutoProviderRuntime({
    providers,
    priceTable: { lookup: () => null },
    providerLimitCache: { get: () => null },
    limitCacheStaleMs: 60_000,
    now: () => 1_000_000,
    emit: (_sessionId, event) => events.push(event),
    hasLiveBackgroundTasks: () => false,
  });
  const session = {
    id: 's-native-cold', cli: 'opencode',
    providerSelection: {
      version: 1, mode: 'auto', maxAttempts: 2, sticky: false,
      candidates: [
        { providerId: 'opencode-native:opencode', cli: 'opencode', priority: 1 },
        { providerId: 'opencode-native:opencodego', cli: 'opencode', model: 'opencodego/kimi-k2', priority: 2 },
      ],
    },
  };
  const turn = runtime.beginTurn({ session, turnId: 't-native-cold' });
  // No cache, no modelOptions: the line keeps a null model, so OpenCode runs its
  // own default rather than a fabricated one.
  assert.deepEqual(turn.initial(), {
    providerId: 'opencode-native:opencode', model: null, reasonCode: 'auto_initial_selection',
  });
  assert.equal(events[0].providerName, 'OpenCode Zen');
});

test('an auto-model line is expanded, and the judged tier picks the model', async () => {
  const specs = [
    { id: 'flex', priority: 1, autoModel: true, prices: { 'flex-cheap': 1, 'flex-pricey': 9 } },
    { id: 'fixed', priority: 2, prices: { 'fixed-m': 20 } },
  ];
  const easy = pricePool({ specs, ladder: ['p1', 'p2', 'p3'], verdictTier: 'p1' });
  const easyTurn = await priceTurn(easy);
  assert.deepEqual(easyTurn.initial(), {
    providerId: 'flex', model: 'flex-cheap', reasonCode: 'auto_initial_selection',
  });
  assert.equal(easyTurn.routing.tierCount, 3);

  const hard = pricePool({ specs, ladder: ['p1', 'p2', 'p3'], verdictTier: 'p2' });
  const hardTurn = await priceTurn(hard, '重构整个 provider 层', 't2');
  assert.deepEqual(hardTurn.initial(), {
    providerId: 'flex', model: 'flex-pricey', reasonCode: 'auto_initial_selection',
  });

  // The ladder spans every line of the pool, the unexpanded route included.
  const fixed = pricePool({ specs, ladder: ['p1', 'p2', 'p3'], verdictTier: 'p3' });
  const fixedTurn = await priceTurn(fixed, '更难的活', 't3');
  assert.equal(fixedTurn.initial().providerId, 'fixed');
  assert.equal(fixed.events.at(-1).price, 20);
});

// ── Official accounts: one provider per signed-in login, steered by quota ──

const frozenAutoPolicy = require('./helpers/frozen-file-batch25/auto-provider-policy');
function autoPolicyOutcome(api, method, make) {
  const events = [], sentinel = new RangeError('policy sentinel');
  const { args, anchors = [] } = make(events, sentinel);
  try {
    const result = api[method](...args);
    assert.ok(Object.isFrozen(result));
    if (method === 'chooseCandidate') {
      assert.ok(Object.isFrozen(result.skipped));
      return { result: { ...result, candidate: result.candidate == null ? result.candidate : anchors.indexOf(result.candidate) }, events };
    }
    return { result, events };
  } catch (error) { return { name: error.name, message: error.message, identity: error === sentinel, events }; }
}

test('auto policy facade matches frozen requests and returns the original candidate', () => {
  const current = require('../src/native/binding').getAutoProviderPolicy();
  const { exercise } = require('./helpers/auto-policy-fixture');
  for (const method of ['limit', 'choose', 'failover']) for (const used of [null, 20, 85, 100]) for (const mode of [0, 1, 2]) for (const byQuota of [false, true]) {
    const input = { method, used, mode, byQuota };
    assert.deepEqual(exercise(current, input), exercise(frozenAutoPolicy, input));
  }
  assert.deepEqual(Object.keys(current), Object.keys(frozenAutoPolicy));
  for (const name of ['chooseCandidate', 'failoverSafety', 'limitState']) {
    assert.equal(current[name].name, frozenAutoPolicy[name].name);
    assert.equal(current[name].length, frozenAutoPolicy[name].length);
  }
  for (const name of ['NON_FAILOVER_CATEGORIES', 'SAFE_PHASES']) {
    assert.deepEqual([...current[name]], [...frozenAutoPolicy[name]]);
    current[name].add('fixture'); assert.ok(current[name].has('fixture')); current[name].delete('fixture');
  }
  assert.equal(current.NEAR_LIMIT_PERCENT, frozenAutoPolicy.NEAR_LIMIT_PERCENT);
});

test('auto policy encoder preserves special values, coercion failures and getter order', () => {
  const current = require('../src/native/binding').getAutoProviderPolicy();
  const compare = (method, make) => assert.deepEqual(autoPolicyOutcome(current, method, make), autoPolicyOutcome(frozenAutoPolicy, method, make), method);
  for (const value of [undefined, null, false, true, 0, -0, NaN, Infinity, -Infinity, 1n, Symbol('value'), '', '\ud800', [], {}]) {
    compare('limitState', () => ({ args: [{ status: value, fetchedAt: value, summary: { kind: 'window', total: value, usedPercentage: value } }, { now: 1000, staleAfterMs: value, model: value }] }));
    compare('failoverSafety', () => ({ args: [{ reason: value, error: { category: value, httpStatus: value, phase: value } }, { replayFence: value, sideEffectObserved: value }] }));
  }
  compare('limitState', (events, sentinel) => {
    const value = { [Symbol.toPrimitive](hint) { events.push(hint); if (hint === 'string') throw sentinel; return 500; } };
    const entry = new Proxy({ fetchedAt: value, status: 'ok', summary: { kind: 'balance', model: value, available: value, total: value } }, {
      get(target, key) { events.push(String(key)); return target[key]; },
    });
    return { args: [entry, { now: value, model: value }] };
  });
  compare('chooseCandidate', events => {
    const watch = (name, value) => new Proxy(value, { get(target, key, receiver) { events.push([name, String(key)]); return Reflect.get(target, key, receiver); } });
    const candidate = watch('candidate', { providerId: 'a', model: 'm', enabled: true, limitState: 'available', price: watch('price', { blended: 1 }) });
    const candidates = [candidate];
    const ladder = []; ladder.length = 2; ladder[1] = 'a';
    return { args: [watch('options', { candidates, attempted: new Set(), pinned: { providerId: 'a' }, ladder, byPrice: true })], anchors: candidates };
  });
  compare('limitState', events => {
    let reads = 0;
    return { args: [{ status: 'ok', fetchedAt: 1, summary: { get windows() { events.push('windows'); return ++reads === 1 ? [] : null; } } }, { now: 1 }] };
  });
  compare('chooseCandidate', (events, sentinel) => ({ args: [{ candidates: [{ enabled: true, get providerId() { events.push('id'); throw sentinel; } }] }] }));
  for (const value of [null, false, 0, 1n, Symbol('options')]) {
    compare('limitState', () => ({ args: [null, value] }));
    compare('chooseCandidate', () => ({ args: [value] }));
  }
});

test('auto policy mapping retains sparse ladders, iterator failures and callback shapes', () => {
  const current = require('../src/native/binding').getAutoProviderPolicy();
  function capture(api) {
    const shapes = [], previous = Array.from;
    Array.from = function (source, callback) { shapes.push([callback.name, callback.length]); return previous.call(this, source, callback); };
    try {
      const candidates = [{ providerId: 'a', enabled: true, limitState: 'available', priority: 0 }];
      const ladder = new Array(2); ladder[1] = 'a';
      const result = api.chooseCandidate({ candidates, attempted: new Set(), ladder });
      assert.equal(result.candidate, candidates[0]);
      api.limitState({ status: 'ok', summary: { windows: [{ usedPercent: 20 }] } }, { now: 1 });
      return shapes;
    } finally { Array.from = previous; }
  }
  assert.deepEqual(capture(current), capture(frozenAutoPolicy));
  const make = (events, sentinel) => ({ args: [{ candidates: [], attempted: { [Symbol.iterator]() { events.push('iterator'); throw sentinel; } } }] });
  assert.deepEqual(autoPolicyOutcome(current, 'chooseCandidate', make), autoPolicyOutcome(frozenAutoPolicy, 'chooseCandidate', make));
});

test('per-account usage windows feed limitState: fullest live window, reset windows ignored, 100% is exhausted', () => {
  const { limitState } = require('../src/native/binding').getAutoProviderPolicy();
  const entry = windows => ({ status: 'ok', fetchedAt: 990_000, summary: { kind: 'claude', status: 'ok', windows } });
  assert.deepEqual(limitState(entry([{ window: '5h', usedPercent: 40, resetMs: 2_000_000 }, { window: '7d', usedPercent: 72, resetMs: 9_000_000 }]),
    { now: 1_000_000, staleAfterMs: 60_000 }), { state: 'available', reason: 'fresh_limit_available', usedPercent: 72 });
  assert.equal(limitState(entry([{ window: '5h', usedPercent: 99, resetMs: 999_000 }, { window: '7d', usedPercent: 10 }]),
    { now: 1_000_000, staleAfterMs: 60_000 }).usedPercent, 10, 'a window past its reset no longer binds');
  assert.equal(limitState(entry([{ window: '5h', usedPercent: 100, resetMs: 2_000_000 }]),
    { now: 1_000_000, staleAfterMs: 60_000 }).state, 'exhausted');
  const stale = limitState(entry([{ window: '5h', usedPercent: 55 }]), { now: 990_000 + 10 * 60_000, staleAfterMs: 60_000 });
  assert.equal(stale.state, 'stale');
  assert.equal(stale.usedPercent, 55, 'a sweeper reading stays a steering hint after it stops being a verdict');
  assert.equal(limitState(entry([{ window: '5h', usedPercent: 55 }]), { now: 990_000 + 31 * 60_000, staleAfterMs: 60_000 }).usedPercent, null);
});

test('chooseCandidate steers between official accounts by headroom without bouncing a sticky session', () => {
  const { chooseCandidate } = require('../src/native/binding').getAutoProviderPolicy();
  const line = (providerId, usedPercent, index, extra = {}) => ({
    providerId, index, priority: 0, enabled: true, trustDomain: 'official', limitState: 'available', usedPercent, ...extra,
  });
  // No sticky route: the account with more headroom wins over pool order.
  assert.equal(chooseCandidate({ candidates: [line('acct-a', 70, 0), line('acct-b', 15, 1)] }).candidate.providerId, 'acct-b');
  // Within the same 20-point band, pool order stands.
  assert.equal(chooseCandidate({ candidates: [line('acct-a', 30, 0), line('acct-b', 25, 1)] }).candidate.providerId, 'acct-a');
  // Sticky wins while the account is usable, including near its limit.
  assert.equal(chooseCandidate({ candidates: [line('acct-a', 70, 0), line('acct-b', 15, 1)], stickyProviderId: 'acct-a' }).candidate.providerId, 'acct-a');
  assert.equal(chooseCandidate({ candidates: [line('acct-a', 93, 0), line('acct-b', 15, 1)], stickyProviderId: 'acct-a' }).candidate.providerId, 'acct-a');
  assert.equal(chooseCandidate({ candidates: [line('acct-a', 100, 0, { limitState: 'exhausted' }), line('acct-b', 15, 1)], stickyProviderId: 'acct-a' }).candidate.providerId, 'acct-b');
  // Unknown usage is never treated as headroom or pressure.
  assert.equal(chooseCandidate({ candidates: [line('acct-a', null, 0), line('acct-b', 15, 1)] }).candidate.providerId, 'acct-a');
  // Jev's tier verdict still comes first: quota only orders inside the preferred tier.
  assert.equal(chooseCandidate({
    candidates: [line('acct-a', 80, 0, { tier: 'strong' }), line('acct-b', 5, 1, { tier: 'weak' })],
    preferredTier: 'strong', stickyProviderId: 'acct-b',
  }).candidate.providerId, 'acct-a');
  // Non-official pools keep their legacy order regardless of usage.
  assert.equal(chooseCandidate({ candidates: [line('relay-a', 70, 0, { trustDomain: 'relay' }), line('relay-b', 5, 1, { trustDomain: 'relay' })] }).candidate.providerId, 'relay-a');
});

test('preferMaxQuota (byQuota) only intervenes when a line runs low on quota', () => {
  const { chooseCandidate } = require('../src/native/binding').getAutoProviderPolicy();
  const line = (providerId, usedPercent, index, extra = {}) => ({
    providerId, index, priority: index, enabled: true, limitState: 'available', usedPercent, ...extra,
  });
  // Healthy on both sides: quota never reorders — priority and stickiness stand.
  const healthy = [line('prio-first', 70, 0), line('roomy', 15, 1, { trustDomain: 'relay' })];
  assert.equal(chooseCandidate({ candidates: healthy, byQuota: true }).candidate.providerId, 'prio-first');
  assert.equal(chooseCandidate({ candidates: healthy, stickyProviderId: 'prio-first', byQuota: true }).candidate.providerId, 'prio-first');
  // Under a fifth of the window left (usage over 80%): the draining line yields
  // to any measured line with more than that — even as the sticky route.
  const draining = [line('draining', 85, 0), line('spare', 40, 1)];
  assert.equal(chooseCandidate({ candidates: draining, byQuota: true }).candidate.providerId, 'spare');
  assert.equal(chooseCandidate({ candidates: draining, stickyProviderId: 'draining', byQuota: true }).candidate.providerId, 'spare');
  // Off: the same draining route is kept until it dies — the interruption the
  // option exists to avoid.
  assert.equal(chooseCandidate({ candidates: draining, stickyProviderId: 'draining' }).candidate.providerId, 'draining');
  // Both draining (neither near-limit yet): the roomier one answers; a sticky
  // draining route does not churn against another draining line.
  const both = [line('worse', 88, 0), line('less-bad', 82, 1)];
  assert.equal(chooseCandidate({ candidates: both, byQuota: true }).candidate.providerId, 'less-bad');
  assert.equal(chooseCandidate({ candidates: both, stickyProviderId: 'worse', byQuota: true }).candidate.providerId, 'worse');
  // An unmeasured line is never judged tight.
  assert.equal(chooseCandidate({ candidates: [line('blind', null, 0), line('draining', 85, 1)], stickyProviderId: 'blind', byQuota: true }).candidate.providerId, 'blind');
});

test('official account usage sweeper records every signed-in codex account under its own provider id', async () => {
  const { createOfficialAccountUsageSweeper, claudeUsageWindows } = require('../src/native/binding').officialUsage;
  assert.deepEqual(claudeUsageWindows({ five_hour: { utilization: 42, resets_at: null }, seven_day: { utilization: null } }),
    [{ window: '5h', label: 'Current session', usedPercent: 42, resetMs: null }]);
  const recorded = [];
  const polls = [];
  const A = 'aaaaaaaaaaaaaaaa', B = 'bbbbbbbbbbbbbbbb', C = 'cccccccccccccccc';
  const sweeper = createOfficialAccountUsageSweeper({
    accounts: {
      // Signed in and deliberately ignored: Claude is manual-only now (the
      // sweeper has no Claude fetcher at all — that is the point of this test).
      listClaudeAccounts: () => [{ id: A, loggedIn: true }, { id: B, loggedIn: true }],
      listCodexAccounts: () => [{ id: C, loggedIn: true }, { id: B, loggedIn: true }, { id: A, loggedIn: false }],
      codexDir: id => `/tmp/codex/${id}`,
    },
    recorder: { recordOfficialWindows: (appType, providerId, data) => recorded.push([appType, providerId, data.windows[0].usedPercent]) },
    pollCodex: async ({ authFile }) => {
      polls.push(authFile);
      if (authFile.endsWith(`/${B}/auth.json`)) throw Object.assign(new Error('rate limited'), { status: 429, retryAfterMs: 60_000 });
      return { utilization: 0.12 }; // codex reports a fraction, windows carry percent
    },
    logger: { warn() {} },
    now: () => 1_000_000,
  });
  assert.equal(await sweeper.sweepOnce(), 1);
  assert.deepEqual(recorded, [['codex', `codex-official-${C}`, 12]]);
  recorded.length = 0;
  polls.length = 0;
  await sweeper.sweepOnce();
  assert.deepEqual(recorded, [['codex', `codex-official-${C}`, 12]]);
  assert.deepEqual(polls, [`/tmp/codex/${C}/auth.json`], 'a throttled account is backed off, not hammered');
});

// ── pool memory: a fresh session starts on the line the pool last finished on ──

function poolMemoryFixture({ remembered, exhausted = [], ownRoute = null } = {}) {
  const base = fixture({ emptyFetchedAt: 1_000_000 });
  exhaust(base.limits, exhausted);
  const key = selectionKey(base.session.providerSelection);
  const asked = [];
  const runtime = createAutoProviderRuntime({
    providers: base.providers,
    providerLimitCache: { get: (_appType, id) => base.limits.get(id) || null },
    limitCacheStaleMs: 60_000,
    now: () => base.clock.now,
    emit: Object.assign((_sessionId, event) => base.events.push(event), {
      lastGoodRoute: (askedKey, sessionId) => {
        asked.push([askedKey, sessionId]);
        return askedKey === key ? remembered : null;
      },
    }),
  });
  if (ownRoute) base.session.autoProviderLastRoute = { ...ownRoute, selectionKey: key };
  return { ...base, runtime, asked, key };
}

test('a fresh session of the same pool starts on the line the pool last finished a turn on', () => {
  // Priority order would pick backup (empty is out of balance); the pool last
  // finished on third, so a new session starts there instead.
  const { runtime, session, asked, key } = poolMemoryFixture({
    remembered: { cli: 'claude', providerId: 'third', model: 'third-model', succeededAt: 900_000 },
  });
  assert.equal(runtime.beginTurn({ session, turnId: 'fresh' }).initial().providerId, 'third');
  assert.deepEqual(asked, [[key, 's1']]);
});

test('the remembered line is only a preference: exhausted it is skipped, a failure fails over', () => {
  const spent = poolMemoryFixture({
    remembered: { cli: 'claude', providerId: 'third', succeededAt: 900_000 }, exhausted: ['third'],
  });
  assert.equal(spent.runtime.beginTurn({ session: spent.session, turnId: 'spent' }).initial().providerId, 'backup');

  const failing = poolMemoryFixture({ remembered: { cli: 'claude', providerId: 'third', succeededAt: 900_000 } });
  const turn = failing.runtime.beginTurn({ session: failing.session, turnId: 'failing' });
  assert.equal(turn.initial().providerId, 'third');
  assert.equal(turn.failover(quotaDecision(), openAttempt()).invocationOptions.providerId, 'backup');
});

test('a session with its own line, an unknown line, or a different pool ignores the pool memory', () => {
  const own = poolMemoryFixture({
    remembered: { cli: 'claude', providerId: 'third', succeededAt: 900_000 },
    ownRoute: { cli: 'claude', providerId: 'backup' },
  });
  assert.equal(own.runtime.beginTurn({ session: own.session, turnId: 'own' }).initial().providerId, 'backup');
  assert.deepEqual(own.asked, []);

  const unknown = poolMemoryFixture({ remembered: { cli: 'claude', providerId: 'gone', succeededAt: 900_000 } });
  assert.equal(unknown.runtime.beginTurn({ session: unknown.session, turnId: 'gone' }).initial().providerId, 'backup');

  const other = poolMemoryFixture({ remembered: { cli: 'claude', providerId: 'third', succeededAt: 900_000 } });
  // A policy change (not the derived attempt budget) is what starts a new pool.
  other.session.providerSelection = { ...other.session.providerSelection, preferMaxQuota: false };
  assert.equal(other.runtime.beginTurn({ session: other.session, turnId: 'other' }).initial().providerId, 'backup');
});

test('a remembered line on another lane moves a fresh failover session there before its first turn', () => {
  const { providers } = laneProviders();
  const limits = new Map();
  const events = [];
  const remembered = { cli: 'codex', providerId: 'codex-a', succeededAt: 900_000 };
  const make = () => createAutoProviderRuntime({
    providers,
    providerLimitCache: { get: (_appType, id) => limits.get(id) || null },
    limitCacheStaleMs: 60_000,
    now: () => 1_000_000,
    emit: Object.assign((_sessionId, event) => events.push(event), { lastGoodRoute: () => remembered }),
    isCliAvailable: () => true,
  });
  const { session } = crossFixture();
  const runtime = make();
  // claude-a is usable, so without the memory a failover pool would stay put.
  const planned = runtime.planTurn({ session, text: '你好' });
  assert.deepEqual(planned, {
    cli: 'codex', fromCli: 'claude', providerId: 'codex-a', providerName: 'Codex A',
    model: 'codex-a-model', reasonCode: 'auto_pool_memory',
  });
  session.cli = 'codex';
  assert.equal(runtime.beginTurn({ session, turnId: 'moved', promptText: '你好' }).initial().providerId, 'codex-a');

  // A remembered line the quota cache now marks spent is not moved to.
  exhaust(limits, ['codex-a']);
  const fresh = crossFixture().session;
  assert.equal(make().planTurn({ session: fresh, text: '你好' }), null);
});

test('a Command Code native line runs as a provider-less lane with the vendor model', () => {
  const { _setCacheForTest, _resetCacheForTest } = require('../src/native/binding').modelCatalogsHost.getVendorCatalog('commandcode');
  _setCacheForTest(Date.now(), [
    { model: 'deepseek/deepseek-v4-flash', group: 'Open Source' },
    { model: 'claude-sonnet-5-5', group: 'Anthropic' },
  ]);
  try {
    const backup = { id: 'backup', name: 'Backup', appType: 'claude', apiFormat: 'anthropic', compatibleClis: ['claude'], model: 'good-model', modelOptions: ['good-model'] };
    const providers = {
      appTypeForCli: cli => (cli === 'claude' ? 'claude' : null),
      appTypesForCli: cli => (cli === 'claude' ? ['claude'] : []),
      listProviders: appType => (appType === 'claude' ? [backup] : []),
      providerSupportsCli: (provider, cli) => provider.compatibleClis.includes(cli),
      modelValidForProvider: (_appType, id, model) => id === 'backup' && model === 'good-model',
    };
    const runtime = createAutoProviderRuntime({ providers });
    const session = {
      id: 'cc-native', cli: 'commandcode',
      providerSelection: {
        version: 1, mode: 'auto', protocol: 'anthropic', maxAttempts: 2, sticky: false,
        candidates: [
          { providerId: 'commandcode-native:commandcode', cli: 'commandcode', model: 'deepseek/deepseek-v4-flash', priority: 1 },
          // Another lane's line keeps the pool valid; the turn stays on the
          // commandcode lane and picks its native line.
          { providerId: 'backup', cli: 'claude', model: 'good-model', priority: 2 },
        ],
      },
    };
    const turn = runtime.beginTurn({ session, turnId: 'cc-turn' });
    assert.deepEqual(turn.initial(), {
      providerId: 'commandcode-native:commandcode',
      model: 'deepseek/deepseek-v4-flash',
      reasonCode: 'auto_initial_selection',
    });
    // The synthetic line is named from its vendor, protocol-agnostic.
    const snapshot = runtime.snapshot('cc-native');
    assert.equal(snapshot.providerName, 'Command Code');
  } finally {
    _resetCacheForTest();
  }
});

test('a WorkBuddy quota error echoed as assistant text admits the next CLI', () => {
  const { _setCacheForTest, _resetCacheForTest } = require('../src/native/binding').modelCatalogsHost.getVendorCatalog('codebuddy');
  _setCacheForTest(Date.now(), [{ model: 'hy4-preview-f', label: 'hy4-preview-f' }]);
  try {
    const backup = { id: 'backup', name: 'Backup', appType: 'claude', apiFormat: 'anthropic', compatibleClis: ['claude'], model: 'good-model', modelOptions: ['good-model'] };
    const providers = {
      appTypeForCli: cli => (cli === 'claude' ? 'claude' : null),
      appTypesForCli: cli => (cli === 'claude' ? ['claude'] : []),
      listProviders: appType => (appType === 'claude' ? [backup] : []),
      providerSupportsCli: (provider, cli) => provider.compatibleClis.includes(cli),
      modelValidForProvider: (_appType, id, model) => id === 'backup' && model === 'good-model',
    };
    const runtime = createAutoProviderRuntime({ providers });
    const session = {
      id: 'wb-native', cli: 'codebuddy',
      providerSelection: {
        version: 1, mode: 'auto', protocol: 'anthropic', maxAttempts: 2, sticky: false, cliSwitch: 'failover',
        candidates: [
          { providerId: 'codebuddy-native:codebuddy', cli: 'codebuddy', model: 'hy4-preview-f', priority: 1 },
          { providerId: 'backup', cli: 'claude', model: 'good-model', priority: 2 },
        ],
      },
    };
    const turn = runtime.beginTurn({ session, turnId: 'wb-turn' });
    assert.deepEqual(turn.initial(), {
      providerId: 'codebuddy-native:codebuddy',
      model: 'hy4-preview-f',
      reasonCode: 'auto_initial_selection',
    });
    assert.equal(runtime.snapshot('wb-native').providerName, 'WorkBuddy');
    const { createCodebuddyAdapter } = require('../src/native/binding').cliAdapters;
    const { createProviderAttemptRuntime } = require('../src/native/binding').providerAttemptRuntime;
    const { reconcileBoundaryErrorEnvelope } = require('../src/native/binding').chatTurnEngine;
    const { chatClaudeBoundaryEnvelope } = require('../src/native/binding').getNative();
    const attempts = createProviderAttemptRuntime();
    const attempt = attempts.beginAttempt({
      ...openAttempt('codebuddy-native:codebuddy'), sessionId: session.id, turnId: 'wb-turn', cli: session.cli,
      model: 'hy4-preview-f', protocol: 'anthropic', providerRevision: 'wb-rev', attemptNo: 1,
    });
    const text = '429 额度已用尽，请访问以下链接，购买加量包以获取更多额度：https://www.codebuddy.cn/profile/usage  (request/session)';
    const assistant = { type: 'assistant', message: { content: [{ type: 'text', text }] } };
    attempts.observeEvent(attempt, assistant);
    const adapter = createCodebuddyAdapter({ cmd: 'codebuddy' });
    const [result] = adapter.decodeEvent({ type: 'result', subtype: 'error_during_execution', is_error: true,
      errors_info: [{ status: 429, code: 14018, details: text }], errors: [text] });
    const runner = { pendingClaudeResult: result.raw };
    const cs = { currentAssistantText: text };
    assert.equal(chatClaudeBoundaryEnvelope(runner, session.cli, { currentAssistantText: '已完成第一步。' + text }), null);
    assert.equal(chatClaudeBoundaryEnvelope({}, session.cli, cs), null);
    assert.equal(chatClaudeBoundaryEnvelope({ pendingClaudeResult: { ...result.raw, subtype: 'success', is_error: false } }, session.cli, cs), null);
    const envelope = chatClaudeBoundaryEnvelope(runner, session.cli, cs);
    reconcileBoundaryErrorEnvelope(attempts, attempt, session.cli, cs, envelope);
    const facts = attempts.snapshot(session.id);
    assert.equal(facts.replayFence, 'none');
    assert.equal(envelope.httpStatus, 429);
    const decision = evaluateApiError(envelope, { phase: 'before_first_token', partialOutput: facts.visibleOutputObserved });
    assert.equal(decision.error.category, 'billing_quota');
    assert.equal(failoverSafety(decision, facts).ok, true);
    assert.equal(turn.failover(decision, facts).invocationOptions, null);
    const reservation = turn.prepareHandoff(decision, facts);
    assert.equal(reservation.fromProviderId, attempt.providerId);
    assert.equal(reservation.cli, 'claude');
    session.cli = reservation.cli;
    assert.equal(runtime.beginTurn({ session, turnId: 'wb-handoff' }).initial().providerId, 'backup');
  } finally {
    _resetCacheForTest();
  }
});

test('同一份失败证据适用于 Qoder 的 503，已交付的正文和工具仍阻止重放', () => {
  const { createQoderAdapter } = require('../src/native/binding').cliAdapters;
  const { createProviderAttemptRuntime } = require('../src/native/binding').providerAttemptRuntime;
  const { reconcileBoundaryErrorEnvelope } = require('../src/native/binding').chatTurnEngine;
  const { chatClaudeBoundaryEnvelope } = require('../src/native/binding').getNative();
  const adapter = createQoderAdapter({ cmd: 'qoder' });
  const message = '服务暂时繁忙，请稍后重试';
  const cs = { currentAssistantText: message };
  const failed = { type: 'result', terminal_reason: 'api_error', error_code: 503, error_message: message };
  const result = adapter.decodeEvent(failed)[0].raw;
  const boundary = (pendingClaudeResult, extra) => chatClaudeBoundaryEnvelope({ pendingClaudeResult, ...extra }, 'qoder', cs);
  const envelope = boundary(result);
  assert.equal(envelope.body, null);
  assert.equal(envelope.httpStatus, 503);
  const delta = text => ({ type: 'stream_event', event: { type: 'content_block_delta', delta: { type: 'text_delta', text } } });
  const assistant = { type: 'assistant', message: { content: [{ type: 'text', text: message }] } };
  for (const [events, expectedFence] of [
    [[delta(message.slice(0, 4)), delta(message.slice(4)), assistant], 'none'],
    [[delta(message), { type: 'part_delta', delta: { type: 'text', text: message } }, assistant], 'none'],
    [[delta('已经写入部分内容'), assistant], 'visible_output'],
    [[{ type: 'reasoning', text: '已展开推理' }, assistant], 'visible_output'],
    [[{ type: 'tool_start', id: 't1' }, assistant], 'tool_intent'],
    [[{ type: 'tool_result', id: 't1' }, assistant], 'side_effect'],
  ]) {
    const runtime = createProviderAttemptRuntime();
    const attempt = runtime.beginAttempt({
      sessionId: 'qoder', turnId: '失败回显', cli: 'qoder', providerId: 'qoder-native:qoder',
      model: 'qoder-model', protocol: 'anthropic', providerRevision: 'q1', attemptNo: 1,
    });
    for (const event of events) runtime.observeEvent(attempt, event);
    reconcileBoundaryErrorEnvelope(runtime, attempt, 'qoder', cs, envelope);
    assert.equal(runtime.snapshot('qoder').replayFence, expectedFence);
  }
  assert.equal(boundary(result, { heldAnswerRows: [{ saved: true }] }), null);
  assert.equal(boundary(result, { completionOutcome: { state: 'cancelled' } }), null);
  assert.equal(boundary({ ...result, terminal_reason: 'cancelled', is_error: true }), null);
  assert.equal(boundary({ ...result, parent_tool_use_id: '子任务' }), null);
  assert.equal(boundary({ ...result, origin: { kind: 'task-notification' } }), null);
  assert.equal(boundary(null, { apiErrorRaw: envelope }), null);
  for (const http_status of [null, 200, 600, 429.5]) {
    assert.equal(boundary({ ...result, error: { message, http_status } }), null);
  }
});

test('只有状态码时，适配器保留结果正文，不用正文证明自己是纯报错', () => {
  const { createCodebuddyAdapter } = require('../src/native/binding').cliAdapters;
  const { createQoderAdapter } = require('../src/native/binding').cliAdapters;
  const { chatClaudeBoundaryEnvelope } = require('../src/native/binding').getNative();
  const answer = '第一页已完成。';
  for (const [adapter, fields] of [
    [createCodebuddyAdapter({ cmd: 'codebuddy' }), { errors_info: [{ status: 429 }] }],
    [createQoderAdapter({ cmd: 'qoder' }), { error_code: 503 }],
  ]) {
    const [event] = adapter.decodeEvent({ type: 'result', is_error: true, result: answer, ...fields });
    assert.equal(event.raw.result, answer);
    assert.equal(event.raw.error.message, undefined);
    assert.equal(chatClaudeBoundaryEnvelope({ pendingClaudeResult: event.raw }, adapter.name, { currentAssistantText: answer }), null);
  }
});

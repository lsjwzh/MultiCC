'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');
const {
  normalizeApiError,
  decideApiErrorPolicy,
  createApiErrorPolicyRuntime,
  parseRetryAfter,
  resetAfterFromText,
  retryNotice,
  claudeErrorEnvelope,
  isErrorOnlyText,
  splitTrailingErrorEnvelope,
  detectErrorEnvelope,
  isKnownHarmlessStderrLine,
  normalizeRejection,
  API_ERROR_SIGNATURES,
  apiErrorSignaturesQuoted,
} = require('../src/native/binding').apiErrorPolicy;

const fixture = JSON.parse(fs.readFileSync(
  path.join(__dirname, 'fixtures', 'api-errors-sanitized.json'), 'utf8',
));

function decide(raw, context = {}, deps = {}) {
  return decideApiErrorPolicy(raw, {
    source: raw.source,
    provider: raw.provider,
    phase: 'before_first_token',
    ...context,
  }, { now: () => 1_000_000, random: () => 0, ...deps });
}

test('OpenCode compaction overflow is permanent even inside an internal-error envelope', () => {
  const message = 'Internal error: Conversation history too large to compact - exceeds model context limit';
  for (const raw of [
    { source: 'opencode_event', code: -32603, message },
    { source: 'opencode_event', code: 'internal_error', httpStatus: 500, message },
    { source: 'opencode_event', message: 'Internal error', data: { errorName: 'ContextOverflowError' } },
    { source: 'process_stderr', message: `Error: ${message}${'\nstack frame'.repeat(100)}` },
  ]) {
    const decision = decide({ ...raw, provider: 'opencode' });
    assert.equal(decision.error.category, 'context_token_limit');
    assert.equal(decision.action, 'fail_fast');
    assert.equal(decision.error.retryable, false);
    assert.match(decision.error.rootCause, /上下文上限/);
    assert.match(retryNotice(decision), /压缩上下文.*保留完整聊天历史/);
    assert.doesNotMatch(retryNotice(decision), /无响应|stack frame|\[Object/);
  }
  const cancelled = decide({ source: 'process_stderr', provider: 'opencode', code: 'user_cancel', message });
  assert.equal(cancelled.error.category, 'cancel_shutdown');
  const unrelated = decide({ source: 'opencode_event', provider: 'opencode', code: 'internal_error', message: 'Internal server error' });
  assert.equal(unrelated.error.category, 'provider_transient');
  assert.equal(unrelated.action, 'retry');
  const untrusted = decide({ source: 'assistant_text', provider: 'opencode', message });
  assert.equal(untrusted.error.category, 'unknown');
  const explicit = decide({ source: 'opencode_event', provider: 'opencode',
    error: { category: 'authentication_permission', message } });
  assert.equal(explicit.error.category, 'authentication_permission');
  const outputLimit = decide({ source: 'opencode_event', provider: 'opencode', code: 'max_tokens_exceeded',
    message: 'Output token limit reached' });
  assert.doesNotMatch(retryNotice(outputLimit), /上下文超限/);
});

test('OpenCode process stderr preserves overflow before truncation and respects RPC error precedence', () => {
  const { opencodeProcessError } = require('../src/native/binding');
  const stderr = 'Error: Conversation history too large to compact - exceeds model context limit'
    + '\nstack frame'.repeat(100);
  assert.doesNotMatch(stderr.slice(-300), /context limit/);
  for (const raw of [null, { code: 'agent_exited', message: 'OpenCode exited before answering session/prompt' }]) {
    const error = opencodeProcessError('opencode', raw, stderr);
    const decision = decide(error);
    assert.equal(decision.action, 'fail_fast');
    assert.equal(decision.error.diagnosis.evidence.kind, 'legacy_message');
    assert.equal(decision.error.diagnosis.recovery.context, 'review');
  }
  assert.equal(opencodeProcessError('gemini', null, stderr), null);
  assert.equal(opencodeProcessError('opencode', { code: 'unauthorized' }, stderr), null);
  assert.equal(opencodeProcessError('opencode', null, 'Internal error: database unavailable'), null);
  assert.equal(opencodeProcessError('opencode', null,
    'prompt: [{ message: "Conversation history too large to compact" }]'), null);
});

test('OpenCode process error matches the frozen module across error and stderr shapes', () => {
  const legacy = require('./helpers/legacy-opencode-error');
  const { opencodeProcessError } = require('../src/native/binding');
  let count = 0;
  for (const cli of ['opencode', 'gemini', null, { toString() { return 'opencode'; } }]) {
    for (const raw of [undefined, null, false, 0, {}, { code: 'agent_exited' },
      { code: 'unauthorized' }, Object.create({ code: 'agent_exited' })]) {
      for (const stderr of [undefined, null, '', 'Internal error: database unavailable',
        'Conversation history too large to compact - exceeds model context limit',
        'prompt: [{ message: "Conversation history too large to compact" }]',
        'HTTP 401 Unauthorized', { message: 'context limit' }]) {
        assert.deepEqual(opencodeProcessError(cli, raw, stderr), legacy.opencodeProcessError(cli, raw, stderr));
        count++;
      }
    }
  }
  assert.equal(count, 256);
  const error = new Error('raw code getter');
  const raw = { get code() { throw error; } };
  assert.equal(opencodeProcessError('gemini', raw, 'fixture'), null);
  assert.throws(() => opencodeProcessError('opencode', raw, 'fixture'), thrown => thrown === error);
  assert.equal(opencodeProcessError(), null);
});

test('OpenCode process error preserves classifier call identity and short circuiting', () => {
  const { getNative } = require('../src/native/binding');
  const native = getNative();
  const stderr = { raw: 'fixture' };
  for (const answer of [null, false, 0, {}, true]) {
    const calls = [];
    const result = native.opencodeProcessError('opencode', null, stderr, (raw, options) => {
      calls.push([raw, options]); return answer;
    });
    assert.equal(calls.length, 1);
    assert.equal(calls[0][0], calls[0][1]);
    assert.equal(calls[0][0].message, stderr);
    assert.equal(result, answer ? calls[0][0] : null);
  }
  const error = new Error('classifier fixture');
  const classify = () => { throw error; };
  assert.equal(native.opencodeProcessError('gemini', null, stderr, classify), null);
  assert.equal(native.opencodeProcessError('opencode', { code: 'unauthorized' }, stderr, classify), null);
  assert.throws(() => native.opencodeProcessError('opencode', null, stderr, classify), thrown => thrown === error);
});

test('结构化错误优先于文案，RPC 码和证据保留各自含义', () => {
  const base = { source: 'opencode_event', provider: 'opencode' };
  for (const message of ['Internal error', '新的中文报错文案', 'HTTP 401 Unauthorized']) {
    const { error, action } = decide({ ...base, code: -32603, message,
      rpcError: { code: -32603, data: { errorName: 'ContextOverflowError' } } });
    assert.equal(error.code, '_32603', '保留 RPC 传输码，不改写成某个供应商的合成错误码');
    assert.equal(action, 'fail_fast');
    assert.equal(error.diagnosis.evidence.path, '$.rpcError.data.errorName');
    assert.equal(error.diagnosis.recovery.context, 'rotate');
  }
  assert.equal(decide({ ...base, code: -32603, message: 'Internal error' }).error.category, 'unknown');
  for (const [fields, category] of [
    [{ code: 'unauthorized' }, 'authentication_permission'],
    [{ code: 'user_cancel' }, 'cancel_shutdown'],
    [{ data: { errorName: 'FutureProviderError' } }, 'unknown'],
    [{ httpStatus: 401 }, 'authentication_permission'],
  ]) {
    const { error } = decide({ ...base, ...fields, message: 'Conversation history too large to compact' });
    assert.equal(error.category, category);
    assert.notEqual(error.diagnosis?.recovery.context, 'rotate');
  }
});

test('sanitized production fixture contains no secrets, accounts, paths, or user request bodies', () => {
  assert.equal(fixture.sanitized, true);
  const text = JSON.stringify(fixture);
  assert.doesNotMatch(text, /authorization|bearer\s+|cookie|api[_-]?key|sk-[A-Za-z0-9]/i);
  assert.doesNotMatch(text, /\/Users\/|[\w.+-]+@[\w.-]+\.[A-Za-z]{2,}/);
  assert.equal(fixture.samples.every(sample => !('requestBody' in sample)), true);
});

test('real Claude and Codex samples converge on the same stable taxonomy', () => {
  const categories = fixture.samples.map(sample => normalizeApiError(sample, {
    source: sample.source,
    provider: sample.provider,
    phase: 'before_first_token',
  }).category);
  assert.deepEqual(categories, [
    'authentication_permission',
    'rate_limit',
    'provider_transient',
    'provider_transient',
    'invalid_request_model',
    'rate_limit',
    'provider_transient',
    'provider_transient',
    'unknown',
    'billing_quota',
    'rate_limit',
  ]);
});

test('a subscription quota wall is never retried, however it is transported', () => {
  // Real production text: the Codex CLI's 5-hour quota wall, first persisted as
  // an assistant error envelope and simultaneously observed by the proxy as
  // "upstream HTTP 429". Reading only the status turned it into a rate limit
  // with a three-second retry that could never succeed.
  const quotaText = 'You have exceeded the 5-hour usage quota. It will reset at 2026-09-20 18:11:35 +0800 CST. We recommend upgrading your plan for more quota, or waiting for the reset.';
  const now = Date.parse('2026-09-20T14:00:00+08:00');
  const decideAt = raw => decideApiErrorPolicy(raw, {
    source: raw.source, provider: raw.provider, phase: 'before_first_token',
  }, { now: () => now, random: () => 0 });

  const envelope = detectErrorEnvelope('codex', `Codex 出错：${quotaText}`);
  assert.equal(envelope.source, 'codex_event');
  const textOnly = decideAt(envelope);
  assert.equal(textOnly.error.category, 'billing_quota');
  assert.equal(textOnly.action, 'wait_reset');
  assert.equal(textOnly.reason, 'quota_reset_required');
  assert.equal(textOnly.delayMs, 15_095_000, 'the reset instant in the message becomes the wait');

  const over429 = decideAt({ source: 'codex_event', provider: 'codex', httpStatus: 429, message: quotaText });
  assert.equal(over429.error.category, 'billing_quota');
  assert.equal(over429.action, 'wait_reset');

  const noReset = decideAt({
    source: 'codex_event', provider: 'codex', httpStatus: 429,
    message: 'Your quota has been exhausted for this billing period.',
  });
  assert.equal(noReset.error.category, 'billing_quota');
  assert.equal(noReset.action, 'fail_fast');
  assert.equal(noReset.reason, 'billing_quota_not_retryable');

  // A provider-owned rate-limit code, and plain rate-limit prose, stay a rate
  // limit rather than a quota wall. The CLI lane already retried them in-process,
  // so the host does not replay the turn on the same route either.
  const coded = decideAt({
    source: 'codex_event', provider: 'codex', httpStatus: 429,
    code: 'rate_limit_error', message: 'rate limit',
  });
  assert.equal(coded.error.category, 'rate_limit');
  assert.equal(coded.action, 'fail_fast');
  assert.equal(coded.reason, 'rate_limit_retried_by_cli');
  const prose = decideAt({
    source: 'codex_event', provider: 'codex', httpStatus: 429,
    message: "This request would exceed your account's rate limit. Please try again later.",
  });
  assert.equal(prose.error.category, 'rate_limit');
  assert.equal(prose.action, 'fail_fast');
  assert.equal(prose.reason, 'rate_limit_retried_by_cli');
});

test('a CLI-lane 429 is not replayed by the host; host-owned aux HTTP keeps its bounded retry', () => {
  // Production turn (2026-10-25): Claude Code had already spent its own
  // CLAUDE_CODE_MAX_RETRIES on this 429 before reporting it, and the host then
  // replayed the turn twice more on the same account (3 x 4 upstream requests).
  const envelope = detectErrorEnvelope('claude', "API Error: Request rejected (429) · This request would exceed your account's rate limit. Please try again later.");
  for (const attempt of [0, 1]) {
    const decision = decide({ ...envelope }, { attempt });
    assert.equal(decision.error.category, 'rate_limit');
    assert.equal(decision.error.httpStatus, 429);
    assert.equal(decision.action, 'fail_fast', `attempt ${attempt}`);
    assert.equal(decision.reason, 'rate_limit_retried_by_cli');
    assert.equal(decision.error.maxAttempts, 0);
    assert.match(retryNotice(decision), /不再整轮重放/);
    assert.doesNotMatch(retryNotice(decision), /受控重试/);
  }
  const aux = decide({ httpStatus: 429, message: 'Too Many Requests', source: 'aux_http', provider: 'aux-openai' });
  assert.equal(aux.error.category, 'rate_limit');
  assert.equal(aux.action, 'retry');
  assert.equal(aux.error.maxAttempts, 2);
  const auxLast = decide({ httpStatus: 429, message: 'Too Many Requests', source: 'aux_http', provider: 'aux-openai' }, { attempt: 2 });
  assert.equal(auxLast.action, 'fail_fast');
  assert.equal(auxLast.reason, 'retry_budget_exhausted');
});

test('reset guidance is read from provider prose only when it is unambiguous', () => {
  const now = Date.parse('2026-09-20T14:00:00+08:00');
  assert.equal(resetAfterFromText('It will reset at 2026-09-20 18:11:35 +0800 CST.', now), 15_095_000);
  assert.equal(resetAfterFromText('Your limit resets at 2026-09-20T18:11:35+08:00.', now), 15_095_000);
  assert.equal(resetAfterFromText('will reset in 12 minutes', now), 720_000);
  assert.equal(resetAfterFromText('will reset in 2 hours', now), 7_200_000);
  // A timezone-less wall clock, a past instant and an absurd horizon are all
  // refused so the policy falls back to a plain non-retryable quota failure.
  assert.equal(resetAfterFromText('Your limit will reset at 5pm.', now), null);
  assert.equal(resetAfterFromText('reset at 2026-09-19 10:00:00 +0800', now), null);
  assert.equal(resetAfterFromText('reset in 90 days', now), null);
  assert.equal(resetAfterFromText('', now), null);
  assert.equal(resetAfterFromText(null, now), null);
});

test('401/403, billing, invalid request, context, tool/config errors fail fast', () => {
  const cases = [
    [{ httpStatus: 401, source: 'codex_event', provider: 'codex' }, 'authentication_permission'],
    [{ httpStatus: 403, source: 'claude_result', provider: 'claude' }, 'authentication_permission'],
    [{ httpStatus: 402, source: 'aux_http', provider: 'aux-openai' }, 'billing_quota'],
    [{ httpStatus: 400, source: 'codex_event', provider: 'codex' }, 'invalid_request_model'],
    [{ code: 'context_length_exceeded', source: 'claude_result', provider: 'claude' }, 'context_token_limit'],
    [{ code: 'invalid_tool_arguments', source: 'codex_event', provider: 'codex' }, 'tool_protocol'],
    [{ code: 'missing_base_url', source: 'process_stderr', provider: 'opencode' }, 'adapter_configuration'],
  ];
  for (const [raw, category] of cases) {
    const result = decide(raw);
    assert.equal(result.error.category, category);
    assert.equal(result.action, 'fail_fast');
  }
});

test('Codex app-server HTTP failures are classified from its trusted event', () => {
  const message = 'unexpected status 401 Unauthorized: Your token has expired. Please try refreshing it.';
  const result = decide({ source: 'codex-exp_event', provider: 'codex-exp', code: 'provider_error', message });
  assert.equal(result.error.category, 'authentication_permission');
  assert.equal(result.action, 'fail_fast');
  assert.equal(decide({ source: 'assistant_text', provider: 'codex-exp', message }).error.category, 'unknown');
});

test('Claude invalid native UUID is a local configuration failure, not a retryable API outage', () => {
  const message = 'Claude Code process exited with code 1. stderr: Error: Invalid session ID. Must be a valid UUID.';
  for (const source of ['process_stderr', 'anthropic_event', 'claude-exp_event']) {
    const result = decide({ source, provider: 'claude-exp', code: 'provider_error', message });
    assert.equal(result.error.category, 'adapter_configuration');
    assert.equal(result.error.retryable, false);
    assert.equal(result.action, 'fail_fast');
    assert.match(retryNotice(result), /CLI 或适配器配置错误，未自动重试/);
    assert.doesNotMatch(retryNotice(result), /上游 API/);
  }
  assert.equal(normalizeApiError({ source: 'user_text', message }).category, 'unknown');
});

test('Claude native session collisions are local failures and never retry as API outages', () => {
  const message = 'Claude Code process exited with code 1. stderr: Error: Session ID 05de20f7-563a-4d09-af34-b748c7b189ca is already in use.';
  for (const source of ['claude_result', 'claude-exp_event', 'process_stderr']) {
    const result = decide({ source, provider: 'claude-exp', code: 'provider_error', message });
    assert.equal(result.error.category, 'adapter_configuration');
    assert.equal(result.error.retryable, false);
    assert.equal(result.action, 'fail_fast');
    assert.match(retryNotice(result), /CLI 或适配器配置错误，未自动重试/);
    assert.doesNotMatch(retryNotice(result), /上游 API/);
  }
  for (const source of ['user_text', 'tool_result', 'assistant_text']) {
    assert.equal(normalizeApiError({ source, message }).category, 'unknown');
  }
  assert.equal(normalizeApiError({ source: 'process_stderr', message: 'Address is already in use' }).category, 'unknown');
});

test('missing Claude native history never repeats a doomed resume as an API retry', () => {
  const message = 'No conversation found with session ID: [ID]';
  for (const source of ['claude_result', 'claude-exp_event', 'process_stderr']) {
    const result = decide({ source, provider: 'claude-exp', code: 'error_during_execution', message });
    assert.equal(result.error.category, 'adapter_configuration');
    assert.equal(result.error.retryable, false);
    assert.equal(result.action, 'fail_fast');
    assert.doesNotMatch(retryNotice(result), /上游 API/);
  }
  assert.equal(normalizeApiError({ source: 'user_text', message }).category, 'unknown');
});

test('SDK startup failure reasons map to adapter configuration with their precise Chinese remedy', () => {
  // provider_not_allowed: managed settings 的 allowedProviders 不含当前 Provider。
  const raw = {
    source: 'claude_result', provider: 'claude',
    code: 'provider_not_allowed', subtype: 'error_during_execution',
    message: 'Provider "deepseek" is not in allowedProviders',
  };
  const result = decide(raw);
  assert.equal(result.error.category, 'adapter_configuration');
  assert.equal(result.error.retryable, false);
  assert.equal(result.action, 'fail_fast');
  const notice = retryNotice(result);
  assert.match(notice, /Claude 启动被策略或环境拒绝，未自动重试/);
  assert.match(notice, /allowedProviders 允许列表/);
  assert.doesNotMatch(notice, /上游 API/);
  // Every documented SDKStartupFailureReason (sdk.d.ts) classifies the same
  // way: a machine-level refusal is never a retryable provider fault.
  const reasons = [
    'org_pin_api_key_conflict', 'provider_not_allowed', 'org_verify_failed', 'org_pin_mismatch',
    'managed_settings_invalid', 'remote_settings_required_unavailable', 'gateway_signin_required',
    'gateway_access_denied', 'proxy_invalid', 'temp_dir_unusable', 'cwd_unavailable',
    'shell_tool_missing', 'session_held_by_background', 'worktree_resume_refused',
    'worktree_unverified', 'cli_version_too_old', 'bypass_root',
  ];
  for (const reason of reasons) {
    const verdict = decide({ source: 'claude-exp_event', provider: 'claude-exp', code: reason, message: 'startup refused' });
    assert.equal(verdict.error.category, 'adapter_configuration', reason);
    assert.equal(verdict.action, 'fail_fast', reason);
    assert.match(retryNotice(verdict), /启动被策略或环境拒绝/);
  }
});

test('request_budget_exhausted 的提示明确说明不会再重试，不再自相矛盾', () => {
  const result = decide({
    source: 'proxy_response', provider: 'claude', code: 'upstream_http_error',
    httpStatus: 502, retryBudgetExhausted: true,
  });
  assert.equal(result.error.category, 'provider_transient');
  assert.equal(result.action, 'fail_fast');
  assert.equal(result.reason, 'request_budget_exhausted');
  const notice = retryNotice(result);
  assert.match(notice, /已超出本轮的等待预算，未再自动重试/);
  assert.doesNotMatch(notice, /可等待受控重试/);
});

test('普通的 5xx 仍然进行受控重试，不会被预算分支提前掐断', () => {
  const result = decide({
    source: 'proxy_response', provider: 'claude', code: 'upstream_http_error', httpStatus: 502,
  });
  assert.equal(result.error.category, 'provider_transient');
  assert.equal(result.action, 'retry');
  assert.match(retryNotice(result), /将在 1 秒后进行受控重试（1\/2）/);
});

test('vendor CLI login-required text classifies as auth and never auto-retries', () => {
  // WorkBuddy (codebuddy) with no /login session answers every turn with a
  // stream-json result whose only detail lives in errors[] — the message field
  // degrades to the opaque subtype "error_during_execution". Classification
  // must read through to the errors[] text.
  const codebuddy = decide({
    source: 'codebuddy_result',
    provider: 'codebuddy',
    code: 'error_during_execution',
    message: 'error_during_execution',
    errors: ['Authentication required. Please use /login command to sign in to your account'],
  });
  assert.equal(codebuddy.error.category, 'authentication_permission');
  assert.equal(codebuddy.action, 'fail_fast');
  assert.equal(codebuddy.error.retryable, false);
  // Note: sanitizeMessage deliberately over-redacts the word "Authentication"
  // (auth + 8 chars looks like a token); assert on the actionable remainder.
  assert.match(codebuddy.error.rootCause, /\/login command to sign in/);

  const qoder = decide({
    source: 'qoder_result',
    provider: 'qoder',
    code: 'error_during_execution',
    message: 'error_during_execution',
    errors: ['Error: not logged in, please run /login first'],
  });
  assert.equal(qoder.error.category, 'authentication_permission');
  assert.equal(qoder.action, 'fail_fast');

  // A real message still wins over errors[].
  const real = decide({
    source: 'claude_result',
    provider: 'claude',
    message: 'API Error: 503 overloaded',
    errors: ['ignored'],
  });
  assert.equal(real.error.category, 'provider_transient');
});

test('trusted quota/context details refine generic HTTP status without overriding explicit auth', () => {
  const quota403 = decide({
    httpStatus: 403,
    message: 'You have reached your usage limit for this billing cycle; quota will refresh next cycle.',
    source: 'claude_result',
    provider: 'claude',
  });
  assert.equal(quota403.error.category, 'billing_quota');
  assert.equal(quota403.action, 'fail_fast');

  const structuredQuota403 = decide({
    httpStatus: 403,
    code: 'quota_exceeded',
    source: 'codex_event',
    provider: 'codex',
  });
  assert.equal(structuredQuota403.error.category, 'billing_quota');

  const explicitAuth403 = decide({
    httpStatus: 403,
    code: 'permission_denied',
    message: 'usage limit is shown in unrelated diagnostic text',
    source: 'claude_result',
    provider: 'claude',
  });
  assert.equal(explicitAuth403.error.category, 'authentication_permission');

  const context400 = decide({
    httpStatus: 400,
    message: 'Maximum context window exceeded: too many tokens in this request.',
    source: 'codex_event',
    provider: 'codex',
  });
  assert.equal(context400.error.category, 'context_token_limit');
  assert.equal(context400.action, 'fail_fast');
});

test('local CLI launch failures are configuration errors and never auto-retry', () => {
  const cases = [
    { code: 'EACCES', message: 'spawn bridge EACCES' },
    { code: 'ENOENT', message: 'spawn bridge ENOENT' },
    { code: 'ENOEXEC', message: 'spawn bridge ENOEXEC' },
    { code: -13, message: 'spawn failed' },
    { message: 'ZCode 无响应（exit -13）' },
  ];
  for (const raw of cases) {
    const result = decide({
      ...raw,
      source: 'process_stderr',
      provider: 'zcode',
    });
    assert.equal(result.error.category, 'adapter_configuration', JSON.stringify(raw));
    assert.equal(result.error.retryable, false, JSON.stringify(raw));
    assert.equal(result.action, 'fail_fast', JSON.stringify(raw));
    assert.equal(result.error.maxAttempts, 0, JSON.stringify(raw));
  }
});

test('429 honors Retry-After without jitter and long reset windows do not short-loop', () => {
  assert.equal(parseRetryAfter('7', 0), 7_000);
  const short = decide({
    httpStatus: 429, headers: { 'Retry-After': '7' },
    source: 'aux_http', provider: 'aux-openai',
  });
  assert.equal(short.action, 'retry');
  assert.equal(short.delayMs, 7_000);
  assert.equal(short.reason, 'server_retry_after');
  // The CLI already waited out a short Retry-After itself before reporting it.
  const cliShort = decide({
    httpStatus: 429, headers: { 'Retry-After': '7' },
    source: 'claude_result', provider: 'claude',
  });
  assert.equal(cliShort.action, 'fail_fast');
  assert.equal(cliShort.reason, 'rate_limit_retried_by_cli');
  const long = decide({
    httpStatus: 429, retryAfterMs: 600_000,
    source: 'codex_event', provider: 'codex',
  });
  assert.equal(long.action, 'wait_reset');
  assert.equal(long.delayMs, 600_000);
  const quota = decide({
    httpStatus: 402, retryAfterMs: 3_600_000,
    source: 'aux_http', provider: 'aux-openai',
  });
  assert.equal(quota.action, 'wait_reset');
  assert.equal(quota.retryAt, 4_600_000);
});

test('5xx and network retry with bounded exponential backoff and budget', () => {
  const first = decide({
    httpStatus: 503, source: 'claude_result', provider: 'claude',
  });
  assert.equal(first.action, 'retry');
  assert.equal(first.attempt, 1);
  assert.equal(first.delayMs, 1_000);
  const second = decide({
    code: 'ECONNRESET', source: 'codex_event', provider: 'codex',
  }, { attempt: 1 });
  assert.equal(second.action, 'retry');
  assert.equal(second.attempt, 2);
  assert.equal(second.delayMs, 2_000);
  const exhausted = decide({
    httpStatus: 503, source: 'claude_result', provider: 'claude',
  }, { attempt: 2 });
  assert.equal(exhausted.action, 'fail_fast');
  assert.equal(exhausted.reason, 'retry_budget_exhausted');
});

test('timeout phase and partial output/tool side effects forbid blind whole-turn replay', () => {
  const connect = decide({
    code: 'CONNECT_TIMEOUT', source: 'codex_event', provider: 'codex',
  }, { phase: 'connect' });
  assert.equal(connect.action, 'retry');
  const partial = decide({
    code: 'READ_TIMEOUT', source: 'claude_result', provider: 'claude',
  }, { phase: 'stream', partialOutput: true });
  assert.equal(partial.action, 'fail_fast');
  assert.equal(partial.reason, 'unsafe_replay_boundary');
  const tool = decide({
    httpStatus: 503, source: 'codex_event', provider: 'codex',
  }, { phase: 'before_first_token', sideEffects: true });
  assert.equal(tool.action, 'fail_fast');
  assert.equal(retryNotice(tool).includes('未自动重放'), true);
});

test('cancellation and shutdown never retry; unknown gets at most one controlled retry', () => {
  for (const code of ['user_cancel', 'shutdown', 'SIGTERM']) {
    const result = decide({ code, source: 'process_stderr', provider: 'codex' });
    assert.equal(result.error.category, 'cancel_shutdown');
    assert.equal(result.action, 'fail_fast');
  }
  const first = decide({ message: 'opaque upstream failure', source: 'opencode_event', provider: 'opencode' });
  assert.equal(first.action, 'retry');
  assert.equal(first.error.category, 'unknown');
  const second = decide({
    message: 'opaque upstream failure', source: 'opencode_event', provider: 'opencode',
  }, { attempt: 1 });
  assert.equal(second.action, 'fail_fast');
});

test('a host-stopped turn is announced as a host stop, never as an upstream API outage', () => {
  // /api/restart (SIGINT), a CLI switch, a relocation and a user cancel all end
  // the turn from the host side. The notice must name that, because the old
  // generic copy told the user 「上游 API 请求失败」 for a turn no provider
  // request ever failed in.
  for (const [code, label] of [
    ['shutdown', /服务重启或关闭/],
    ['sigterm', /服务重启或关闭/],
    ['user_cancel', /用户取消/],
    ['cli_switch', /切换 CLI 车道/],
    ['relocate', /会话迁移/],
  ]) {
    const result = decide({
      source: 'host_interruption', provider: 'claude', code,
      message: `host interruption: ${code}`,
    }, { phase: 'stream', partialOutput: true });
    assert.equal(result.error.category, 'cancel_shutdown');
    assert.equal(result.action, 'fail_fast');
    assert.equal(result.reason, 'cancelled_or_shutdown');
    const notice = retryNotice(result);
    assert.match(notice, label);
    assert.match(notice, /不是上游 API 故障/);
    assert.doesNotMatch(notice, /上游 API 中断|上游 API 请求失败/);
  }
});

test('a verdict with no provider evidence never claims an upstream API outage', () => {
  const result = decide({
    source: 'classifier_legacy', provider: 'claude', code: null,
    message: '本轮结束时未取得结构化错误证据（无提供方错误文本，也无主机侧中断原因）',
  }, { phase: 'stream', partialOutput: true });
  assert.equal(result.action, 'fail_fast');
  assert.equal(result.reason, 'unsafe_replay_boundary');
  const notice = retryNotice(result);
  assert.match(notice, /本轮未正常结束（非上游 API 故障）/);
  assert.doesNotMatch(notice, /上游 API 中断/);
});

test('a real provider failure at the replay boundary still names the upstream outage', () => {
  const result = decide({
    source: 'process_stderr', provider: 'claude', code: 'overloaded_error',
    httpStatus: 503, message: 'API Error: 503 overloaded',
  }, { phase: 'stream', partialOutput: true });
  assert.equal(result.reason, 'unsafe_replay_boundary');
  assert.match(retryNotice(result), /上游 API 中断/);
});

test('a trailing 429 envelope with no code still names the upstream outage', () => {
  // The chained 「…正文。API Error: Request rejected (429) …」 turn is detected
  // from the assistant text, so the verdict carries an HTTP status but no code.
  const result = decide({
    source: 'claude_result', provider: 'claude', code: null, httpStatus: 429,
    message: 'API Error: Request rejected (429) · This request would exceed your account\'s rate limit. Please try again later.',
  }, { phase: 'stream', partialOutput: true });
  assert.equal(result.reason, 'unsafe_replay_boundary');
  const notice = retryNotice(result);
  assert.match(notice, /上游 API 中断/);
  assert.doesNotMatch(notice, /非上游 API 故障/);
});

test('only the per-request attempt count caps host retries', () => {
  const raw = {
    message: 'API Error: 502 getaddrinfo ENOTFOUND open.bigmodel.cn',
    source: 'claude_result',
    provider: 'claude',
  };
  const firstAfterSlowProvider = decide(raw, { recoveryElapsedMs: 600_000 });
  assert.equal(firstAfterSlowProvider.error.category, 'network');
  assert.equal(firstAfterSlowProvider.action, 'retry');
  assert.equal(firstAfterSlowProvider.attempt, 1);

  const withinBudget = decide(raw, { attempt: 1, recoveryElapsedMs: 9_999_999 });
  assert.equal(withinBudget.action, 'retry');
  assert.equal(withinBudget.attempt, 2);

  const attemptsExhausted = decide(raw, { attempt: 2, recoveryElapsedMs: 1 });
  assert.equal(attemptsExhausted.action, 'fail_fast');
  assert.equal(attemptsExhausted.reason, 'retry_budget_exhausted');
  assert.equal(attemptsExhausted.budgetExhaustedBy, 'attempts');
  assert.match(retryNotice(attemptsExhausted), /自动重试次数已用尽/);
  assert.match(retryNotice(attemptsExhausted), /ENOTFOUND open\.bigmodel\.cn/);
});

test('untrusted text cannot smuggle a retryable category and public messages are sanitized', () => {
  const error = normalizeApiError({
    message: '503 Bearer secret-token authorization=secret /Users/person/private.json',
    source: 'browser_user_text',
    provider: 'unknown',
  }, { phase: 'before_first_token' });
  assert.equal(error.category, 'unknown');
  assert.doesNotMatch(error.sanitizedMessage, /secret-token|\/Users\/person/);
  assert.doesNotMatch(error.rootCause, /secret-token|\/Users\/person/);
});

test('retry notices retain the redacted provider root cause', () => {
  const result = decide({
    message: 'API Error: 502 getaddrinfo ENOTFOUND open.bigmodel.cn',
    source: 'claude_result',
    provider: 'claude',
  });
  assert.equal(result.error.category, 'network');
  assert.match(result.error.rootCause, /ENOTFOUND open\.bigmodel\.cn/);
  assert.match(retryNotice(result), /根因：.*ENOTFOUND open\.bigmodel\.cn/);
});

test('wrapped upstream details are decoded before truncation and retained in the durable diagnostic', () => {
  const cause = `${'Explanation with useful details. '.repeat(12)}Expected an ID beginning with fc. token=private-secret`;
  const raw = { source: 'codex_event', message: `unexpected status 400: ${JSON.stringify({
    code: 'RELAY_WRAPPER', upstreamStatus: 400,
    error: { message: cause, param: 'input[6].id', code: 'invalid_value' },
  })}, url: http://localhost/proxy` };
  const error = normalizeApiError(raw);
  assert.equal(error.code, 'invalid_value');
  assert.equal(error.httpStatus, 400);
  assert.equal(error.param, 'input[6].id');
  assert.ok(error.sanitizedMessage.length <= 240);
  assert.match(error.rootCause, /Expected an ID beginning with fc/);
  assert.doesNotMatch(error.rootCause, /private-secret|RELAY_WRAPPER/);
  const notice = retryNotice({ error, action: 'stop' });
  assert.match(notice, /参数：input\[6\]\.id/);
});

test('normalized errors preserve legacy CLI provider and add immutable route identity', () => {
  const error = normalizeApiError({
    httpStatus: 503,
    source: 'codex_event',
    provider: 'legacy-raw-provider',
  }, {
    cli: 'codex',
    providerId: 'provider-a',
    providerName: 'Provider A',
    providerRouteScope: 'attempt',
    runtimeEpoch: 'runtime-epoch-1',
    turnId: 'turn-1',
    decisionId: 'decision-1',
    routeAttemptId: 'route-attempt-1',
    routeGeneration: 7,
    attemptNo: 2,
    providerRevision: 'revision-a',
    phase: 'before_first_token',
  });
  assert.equal(error.provider, 'codex');
  assert.equal(error.providerId, 'provider-a');
  assert.equal(error.providerName, 'Provider A');
  assert.equal(error.runtimeEpoch, 'runtime-epoch-1');
  assert.equal(error.providerRouteScope, 'attempt');
  assert.equal(error.turnId, 'turn-1');
  assert.equal(error.decisionId, 'decision-1');
  assert.equal(error.routeAttemptId, 'route-attempt-1');
  assert.equal(error.routeGeneration, 7);
  assert.equal(error.attemptNo, 2);
  assert.equal(error.providerRevision, 'revision-a');
  assert.equal(error.safeToRetry, true, 'route identity must not change replay safety');
});

test('Claude CLI 2.1.x stream-watchdog envelopes are detected and classified', () => {
  const cases = [
    ['API Error: Response stalled mid-stream. The response above may be incomplete.', 'timeout', 'response_stalled_mid_stream'],
    ['API Error: Response stalled while thinking, before producing a response. Try again.', 'timeout', 'response_stalled_before_response'],
    ['API Error: Server error mid-response. The response above may be incomplete.', 'provider_transient', 'server_error_mid_response'],
    ['API Error: Connection closed mid-response. The response above may be incomplete.', 'network', 'connection_closed_mid_response'],
    ['API Error: Connection closed while thinking, before producing a response. Try again.', 'network', 'connection_closed_before_response'],
  ];
  for (const [message, category, code] of cases) {
    const envelope = claudeErrorEnvelope('claude', message);
    assert.ok(envelope, `envelope must be detected: ${message}`);
    assert.equal(envelope.code, code);
    assert.equal(envelope.source, 'claude_result');
    assert.equal(envelope.provider, 'claude');
    const normalized = normalizeApiError(envelope, {
      source: envelope.source, provider: 'claude', phase: 'before_first_token',
    });
    assert.equal(normalized.category, category, message);
    assert.equal(normalized.retryable, true, message);
  }
  assert.equal(claudeErrorEnvelope('qoder', 'API Error: Response stalled mid-stream. The response above may be incomplete.').source, 'qoder_result');
});

test('watchdog envelope detection never fires on meaningful assistant output', () => {
  assert.equal(claudeErrorEnvelope('claude', '好的，我来解释 API Error 的处理方式，以及重试策略。'), null);
  assert.equal(claudeErrorEnvelope('claude', ''), null);
  assert.equal(claudeErrorEnvelope('claude', null), null);
  const withRealOutput = '已经完成了第一步。\nAPI Error: Response stalled mid-stream. The response above may be incomplete.';
  assert.equal(claudeErrorEnvelope('claude', withRealOutput), null);
  assert.equal(claudeErrorEnvelope('claude', `${'x'.repeat(700)} API Error: Response stalled mid-stream.`), null);
});

// ── Turn-boundary envelope detection: whole-message + trailing forms ──
// Every text below is a real sample recovered from chat_history or pm2 logs;
// before this detection existed each one was persisted verbatim as an
// assistant message (113 occurrences across 90+ session files).

test('whole-message envelopes beyond the pinned watchdog list are detected as errors', () => {
  // These all reached chat_history as assistant messages because the old
  // claudeErrorEnvelope only knew the five CLI 2.1.x watchdog wordings.
  const samples = [
    ['API Error: Unable to connect to API (ConnectionRefused)', 'network'],
    ['API Error: The model has reached its context window limit.', 'context_token_limit'],
    ['API Error: Request rejected (429) · This request would exceed your account\'s rate limit. Please try again later.', 'rate_limit'],
    ['Failed to authenticate. API Error: 403 用户额度不足, 剩余额度: ＄-2.528834 (request id: 20260630182451514881408268d9d6SaERUZbx)', 'billing_quota'],
    ['API Error: 400 [1211][模型不存在，请检查模型代码。][20260724151208020fa67b8fe54477]', 'invalid_request_model'],
    ['API Error: 500 getaddrinfo ENOTFOUND maas-coding-api.cn-huabei-1.xf-yun.com', 'network'],
  ];
  for (const [message, category] of samples) {
    const envelope = detectErrorEnvelope('claude', message);
    assert.ok(envelope, `whole-message envelope must be detected: ${message.slice(0, 60)}`);
    assert.equal(envelope.body, null, `whole-message envelope has no body: ${message.slice(0, 60)}`);
    assert.equal(envelope.source, 'claude_result');
    const normalized = normalizeApiError(envelope, { source: envelope.source, provider: 'claude' });
    assert.equal(normalized.category, category, message);
  }
  assert.equal(detectErrorEnvelope('codex', 'API Error: The model has reached its context window limit.').source, 'codex_event');
  assert.equal(detectErrorEnvelope('qoder', 'API Error: 400 error, status code: 400').source, 'qoder_result');
  // The CLI boundary swallows upstream response headers, so the status the
  // relay returned is recovered from the envelope text as structured evidence.
  assert.equal(detectErrorEnvelope('claude', 'API Error: 503 The system is busy, please try again later.').httpStatus, 503);
  assert.equal(detectErrorEnvelope('claude', 'API Error: Request rejected (429) · rate limit.').httpStatus, 429);
  assert.equal(detectErrorEnvelope('claude', 'API Error: Connection closed mid-response. The response above may be incomplete.').httpStatus, null);
  const trailingStatus = detectErrorEnvelope('claude', '正文输出完毕。API Error: 502 upstream error: TLS disconnected');
  assert.equal(trailingStatus.httpStatus, 502);
  assert.equal(trailingStatus.body, '正文输出完毕');
});

test('trailing envelopes appended after real output are split into body + error', () => {
  // Real production samples: meaningful body, error envelope bolted on at the
  // end after a sentence/colon boundary.
  const samples = [
    {
      text: '现在更新 `generate_signals` 使用弱势区三角形 + 双路径入场：API Error: 503 The system is busy, please try again later. This is a server-side issue, usually temporary — try again in a moment. If it persists, check your inference gateway (127.0.0.1:3000).',
      body: '现在更新 `generate_signals` 使用弱势区三角形 + 双路径入场',
      category: 'provider_transient',
    },
    {
      text: '我先快速看一下本地环境（仓库结构、codex 是否安装及其版本/配置），然后开一个 workflow 做并行调研。API Error: Connection closed mid-response. The response above may be incomplete.',
      body: '我先快速看一下本地环境（仓库结构、codex 是否安装及其版本/配置），然后开一个 workflow 做并行调研',
      category: 'network',
    },
    {
      text: '好，我去它的目录里彻底挖一遍：两个 sqlite 数据库、引擎自己的配置解析逻辑，看 auth 到底存哪、零配置能不能跑。Failed to authenticate. API Error: 403 You\'ve reached your usage limit for this billing cycle. Your quota will be refreshed in the next cycle. To continue now, purchase extra usage or upgrade your plan: https://www.kimi.com/code/#pricing',
      body: '好，我去它的目录里彻底挖一遍：两个 sqlite 数据库、引擎自己的配置解析逻辑，看 auth 到底存哪、零配置能不能跑',
      category: 'billing_quota',
    },
  ];
  for (const sample of samples) {
    const envelope = detectErrorEnvelope('claude', sample.text);
    assert.ok(envelope, `trailing envelope must be detected: ${sample.text.slice(-80)}`);
    assert.equal(envelope.body, sample.body, `stripped body must keep the real output: ${sample.text.slice(0, 40)}…`);
    assert.ok(/api error/i.test(envelope.message));
    assert.ok(!envelope.body.includes('API Error'));
    const normalized = normalizeApiError(envelope, { source: envelope.source, provider: 'claude' });
    assert.equal(normalized.category, sample.category, sample.text.slice(-60));
  }
});

test('a chain of back-to-back trailing envelopes is stripped as one error', () => {
  // Production shape (Claude Code CLI resident lane): the main answer finished,
  // background-task notifications woke the agent twice, and each follow-up
  // request got a 429 whose envelope was glued onto the same assistant text —
  // four identical envelopes, no separator, ~450 chars from the first to the
  // end so the single-envelope 400-char allowance could not see it.
  const rateLimitEnvelope = "API Error: Request rejected (429) · This request would exceed your account's rate limit. Please try again later.";
  const text = `巡检照常：19:00 整点，21:00 起每 15 分钟一次。${rateLimitEnvelope.repeat(4)}`;
  const detected = detectErrorEnvelope('claude', text);
  assert.ok(detected, 'the four glued 429 envelopes must be detected');
  assert.equal(detected.body, '巡检照常：19:00 整点，21:00 起每 15 分钟一次。');
  assert.equal(detected.body.endsWith('每 15 分钟一次。'), true);
  assert.doesNotMatch(detected.body, /api error/i);
  assert.equal(detected.httpStatus, 429);
  assert.equal((detected.message.match(/api error/gi) || []).length, 4);
});

test('two different envelopes chained after real output still resolve to the first status', () => {
  const rateLimit = "API Error: Request rejected (429) · This request would exceed your account's rate limit. Please try again later.";
  const overloaded = 'API Error: 529 Overloaded · The upstream provider returned an overloaded error after the request was accepted. This is a temporary capacity problem on the provider side and it usually clears within a minute; retry the request when the queued work has drained and the service reports healthy again. Consider reducing the batch size until the provider recovers fully.';
  const text = `答案正文已给出。${rateLimit}${overloaded}`;
  assert.ok(text.length > 400, 'the chain must exceed the single-envelope allowance to exercise the peel');
  const detected = detectErrorEnvelope('claude', text);
  assert.ok(detected);
  assert.equal(detected.body, '答案正文已给出。');
  assert.equal(detected.httpStatus, 429);
  assert.match(detected.message, /429/);
  assert.match(detected.message, /529/);
});

test('a single trailing envelope keeps its historical split (delimiter dropped)', () => {
  const detected = detectErrorEnvelope('claude', '正文输出完毕。API Error: 502 upstream error: TLS disconnected');
  assert.ok(detected);
  assert.equal(detected.body, '正文输出完毕');
  assert.equal(detected.httpStatus, 502);
});

test('a chain head glued onto ASCII sentence punctuation is a trailing envelope', () => {
  // Production misses: the CLI glued "API Error: …" straight onto the sentence
  // that ended the answer. The old boundary set ([\n。：:；;]) only fired after
  // CJK punctuation, so every one of these was persisted as real output.
  const cases = [
    ['I pushed main and the tag.', "API Error: Request rejected (429) · This request would exceed your account's rate limit. Please try again later.", 'I pushed main and the tag.'],
    ['I am extracting the offers now.', 'Failed to authenticate. API Error: 403 用户额度不足, 剩余额度: ＄-2.53 (request id: 20260630182451514881408268d9d6SaERUZbx)', 'I am extracting the offers now.'],
    ['Almost ready before submitting.', 'API Error: The operation timed out.', 'Almost ready before submitting.'],
    ['Continuing to hold.', 'API Error: The operation timed out.', 'Continuing to hold.'],
    ['Done (see the log above)', 'API Error: 502 upstream error: TLS disconnected', 'Done (see the log above)'],
    ['Done, see the log（上文）', 'API Error: 502 upstream error: TLS disconnected', 'Done, see the log（上文）'],
    ['Done, see the log「上文」', 'API Error: 502 upstream error: TLS disconnected', 'Done, see the log「上文」'],
    ['The log says "boom"', 'API Error: 502 upstream error: TLS disconnected', 'The log says "boom"'],
    ['That is wrong!', 'API Error: 502 upstream error: TLS disconnected', 'That is wrong!'],
    ['Did it fail?', 'API Error: 502 upstream error: TLS disconnected', 'Did it fail?'],
  ];
  for (const [lead, envelope, body] of cases) {
    const detected = detectErrorEnvelope('claude', `${lead}${envelope}`);
    assert.ok(detected, `glued envelope must be detected: ${lead}`);
    assert.equal(detected.body, body, `the answer keeps its own sentence terminator: ${lead}`);
    assert.equal(detected.message, envelope, lead);
  }
  // The billing wording still outranks the 403 that carried it.
  const billed = detectErrorEnvelope('claude',
    'I am extracting the offers now.Failed to authenticate. API Error: 403 用户额度不足, 剩余额度: ＄-2.53 (request id: x)');
  assert.equal(normalizeApiError(billed, { source: billed.source, provider: 'claude' }).category, 'billing_quota');
});

test('an envelope printed on its own line after prose is still trailing', () => {
  // Real corpus sample: the CLI put the envelope on its own line, so the
  // character before it is a letter once the blank line is collapsed.
  const text = '同时看截图,确认 UI 到底渲染到什么程度\n\nAPI Error: 400 Model only support text input Request id: 021790125033687cd2cfaf2275915feb63370f28ffb18cb22c603';
  const detected = detectErrorEnvelope('claude', text);
  assert.ok(detected);
  assert.equal(detected.body, '同时看截图,确认 UI 到底渲染到什么程度');
  assert.equal(detected.httpStatus, 400);
});

test('a JSON payload that quotes an envelope is data, not an appended error', () => {
  const payload = JSON.stringify({
    tasks: [{
      id: 'tsk_97f74e044ea5be23b18a7d305933df9e',
      title: '排查403认证失败报错',
      module: '服务端',
      areas: ['Failed to authenticate 认证链路', 'API Error: 403 Request not allowed', '模型服务商鉴权/代理透传'],
    }],
  });
  assert.equal(detectErrorEnvelope('claude', payload), null);
  // …while the quota-guard JSON is still error-only at the whole-message level.
  const guard = '{"error":"quota guard: 5h window exhausted","code":"quota_guard:5h:100pct"}';
  assert.equal(detectErrorEnvelope('claude', guard).body, null);
});

test('a head glued onto a letter, digit or backtick is prose quoting an error', () => {
  // "not a letter/digit" and "not a backtick": the head must still look like a
  // chain start, otherwise the text is a sentence that happens to end in an
  // error-shaped quote.
  assert.equal(detectErrorEnvelope('claude', 'The relay answered 429API Error: 429 rate limited.'), null);
  assert.equal(detectErrorEnvelope('claude', 'the CLI printed laterAPI Error: 429 rate limited.'), null);
  assert.equal(detectErrorEnvelope('claude', '日志里就是这么写的：`API Error: 429 rate limited.`'), null);
  assert.equal(detectErrorEnvelope('claude', '日志里就是这么写的：“API Error: 429 rate limited.”'), null);
});

test('an envelope may carry 。！？ only when its head is structured or the text is in [...]', () => {
  // Zhipu quota text: the full stop lives inside the provider's own code
  // bracket, which the old [^\n。！？]{0,400} content class could not cross.
  const compaction = 'Context automatic compaction failed: API Error: Request rejected (429) · [1113][余额不足或无可用资源包,请充值。]';
  const weekly = 'API Error: Request rejected (429) · [1310][您已达到每周/每月使用上限。您的限额将在 2026-10-22 20:59:00 重置。]';
  const first = detectErrorEnvelope('claude', compaction);
  assert.ok(first, 'the bracketed Zhipu quota text must be detected');
  assert.equal(first.body, 'Context automatic compaction failed');
  assert.match(first.message, /余额不足/);
  assert.equal(normalizeApiError(first, { source: first.source, provider: 'claude' }).category, 'billing_quota');
  const second = detectErrorEnvelope('claude', `已完成的巡检如下。${weekly}`);
  assert.ok(second, 'the weekly quota text must be detected');
  assert.equal(second.body, '已完成的巡检如下');
  assert.equal(second.httpStatus, 429);
  // A structured head may also simply END on full-width punctuation.
  const ended = detectErrorEnvelope('claude', '正文已经写完。API Error: 500 服务内部错误。');
  assert.ok(ended);
  assert.equal(ended.body, '正文已经写完');
  // A weak head keeps the historical restriction even for a trailing mark.
  assert.equal(detectErrorEnvelope('claude', '正文已经写完。API Error: 未知故障。'), null);
  // …and a strong head cannot span a sentence: this is prose quoting an
  // envelope, followed by the real answer.
  assert.equal(detectErrorEnvelope('claude', '步骤一完成。API Error: 429 rate limited. 不过我已经在步骤二重试成功了，结果如下。'), null);
});

test('whole-message error wordings beyond the API Error prefix are error-only', () => {
  const samples = [
    '[ERROR] Service is too busy, please try again later.',
    'exceeded retry limit, last status: 429',
    'Response stalled mid-stream. The response above may be incomplete.',
    'Request rejected (429) · This request would exceed your account\'s rate limit. Please try again later.',
    '{"error":"quota guard: 5h window exhausted","code":"quota_guard:5h:100pct"}',
  ];
  for (const message of samples) {
    const envelope = detectErrorEnvelope('claude', message);
    assert.ok(envelope, `whole-message wording must be detected: ${message.slice(0, 40)}`);
    assert.equal(envelope.body, null, message.slice(0, 40));
    assert.equal(envelope.message, message);
  }
  assert.equal(detectErrorEnvelope('claude', 'Request rejected (429) · rate limited.').httpStatus, 429);
  assert.equal(detectErrorEnvelope('claude', 'Response stalled mid-stream. The response above may be incomplete.').httpStatus, null);
  // The same wordings ending a real answer are trailing envelopes, not prose.
  const trailing = detectErrorEnvelope('claude', '巡检已经跑完，结果见上。Response stalled mid-stream. The response above may be incomplete.');
  assert.equal(trailing, null, 'a strong phrase without the API Error prefix is not a trailing head');
});

test('a stale unknown diagnosis does not hide a trusted 429', () => {
  // Incident shape: the CLI classifier left `category: unknown` while the
  // stderr line still carried the real cause. Only the unknown bucket is
  // refined from trusted text; the 429 must surface as rate_limit so the
  // supervisor backs off instead of failing fast.
  for (const message of [
    'exceeded retry limit, last status: 429 Too Many Requests',
    'exceeded retry limit, last status: 429',
  ]) {
    const out = normalizeApiError(
      { source: 'codex_event', provider: 'codex', category: 'unknown', message },
      { now: () => 1_000_000 },
    );
    assert.equal(out.category, 'rate_limit', message);
    assert.equal(out.retryable, true, message);
  }
  // An explicit structured category still outranks the text fallback.
  const explicit = normalizeApiError({
    source: 'codex_event', provider: 'codex', category: 'invalid_request_model',
    message: 'exceeded retry limit, last status: 429 Too Many Requests',
  }, { now: () => 1_000_000 });
  assert.equal(explicit.category, 'invalid_request_model');
  // Assistant prose is never trusted, even with the same wording.
  const untrusted = normalizeApiError({
    source: 'assistant_text', provider: 'codex', category: 'unknown',
    message: 'exceeded retry limit, last status: 429 Too Many Requests',
  }, { now: () => 1_000_000 });
  assert.equal(untrusted.category, 'unknown');
});

test('prose that discusses or quotes an error is never flagged', () => {
  const prose = [
    '现有实现直接把上游返回的报错再包装成 `API Error: 400 Content Exists Risk`。  文案指向**上游内容风控拒绝**，并非模型生成的普通回答。现有日志里也没有这条。',
    '**预期**：后台任务完成通知里有正常结果，没有 `API Error: 409 ... provider route attempt is no longer active`。  **2. 后台任务通知要给出真实结论。**',
    '第一处修正是丢弃 `e.cause`，导致上游 401/网络错误被显示为 "stream disconnected before completion: fetch failed"。 [decision] 结论是改成结构化错误。',
    '步骤一完成。API Error: 429 rate limited. 不过我已经在步骤二重试成功了，结果如下。',
    '示例：失败时正文后面会跟一段 API Error: Request rejected (429) · rate limited. 然后我们再重试。',
  ];
  for (const text of prose) {
    assert.equal(detectErrorEnvelope('claude', text), null, text.slice(0, 40));
    assert.equal(splitTrailingErrorEnvelope(text), null, text.slice(0, 40));
  }
});

test('an all-envelope chain longer than the 600-char whole-message cap is error-only', () => {
  const text = "API Error: Request rejected (429) · This request would exceed your account's rate limit. Please try again later.".repeat(6);
  assert.ok(text.length > 600);
  const detected = detectErrorEnvelope('claude', text);
  assert.ok(detected);
  assert.equal(detected.body, null);
  assert.equal(detected.httpStatus, 429);
});

test('chained-envelope detection stays bounded on 200KB of prose that mentions API Error', () => {
  const chunk = '正文段落里提到了 API Error: 429 的处理方式，然后继续解释重试与退避策略。';
  const prose = chunk.repeat(Math.ceil(220_000 / chunk.length));
  assert.ok(prose.length > 200_000);
  const startedAt = process.hrtime.bigint();
  const detected = detectErrorEnvelope('claude', prose);
  const elapsedMs = Number(process.hrtime.bigint() - startedAt) / 1e6;
  assert.equal(detected, null);
  assert.ok(elapsedMs < 200, `detection took ${elapsedMs.toFixed(1)}ms`);
});

test('envelope detection never fires on prose that merely mentions errors', () => {
  assert.equal(detectErrorEnvelope('claude', '好的，我来解释 API Error 的处理方式，以及重试策略。'), null);
  assert.equal(detectErrorEnvelope('claude', '如果看到 API Error: 429 就等一会再重试。'), null);
  assert.equal(detectErrorEnvelope('claude', `${'正文'.repeat(300)}，前面说过 API Error 这个词。`), null);
  assert.equal(detectErrorEnvelope('claude', ''), null);
  assert.equal(detectErrorEnvelope('claude', null), null);
  // A mid-message envelope with real text AFTER it is not a trailing envelope.
  assert.equal(detectErrorEnvelope('claude', '步骤一完成。API Error: 429 rate limited. 不过我已经在步骤二重试成功了，结果如下。'), null);
});

test('stalled mid-stream with partial output fails fast at the replay boundary; stalled while thinking retries once', () => {
  const midStream = claudeErrorEnvelope('claude', 'API Error: Response stalled mid-stream. The response above may be incomplete.');
  const partial = decide({ ...midStream }, { phase: 'stream', partialOutput: true });
  assert.equal(partial.action, 'fail_fast');
  assert.equal(partial.reason, 'unsafe_replay_boundary');
  const whileThinking = claudeErrorEnvelope('claude', 'API Error: Response stalled while thinking, before producing a response. Try again.');
  const first = decide({ ...whileThinking });
  assert.equal(first.action, 'retry');
  assert.equal(first.attempt, 1);
  assert.equal(first.error.maxAttempts, 1);
  const second = decide({ ...whileThinking }, { attempt: 1 });
  assert.equal(second.action, 'fail_fast');
  assert.equal(second.reason, 'retry_budget_exhausted');
});

test('structured watchdog, stale-connection and server_error codes classify without text evidence', () => {
  const cases = [
    [{ code: 'watchdog', source: 'claude_result', provider: 'claude', message: '' }, 'timeout'],
    [{ code: 'stream_idle_timeout', source: 'claude_result', provider: 'claude', message: '' }, 'timeout'],
    [{ code: 'stale_connection', source: 'claude_result', provider: 'claude', message: '' }, 'network'],
    [{ code: 'network_down', source: 'claude_result', provider: 'claude', message: '' }, 'network'],
    [{ code: 'server_error', source: 'claude_result', provider: 'claude', message: '' }, 'provider_transient'],
    [{ code: 'overloaded_error', source: 'claude_result', provider: 'claude', message: '' }, 'provider_transient'],
    // Codex capacity error text: no structured code, classified from message.
    [{ code: '', source: 'codex_event', provider: 'codex', message: 'Selected model is at capacity. Please try a different model.' }, 'provider_transient'],
    [{ code: '', source: 'codex_event', provider: 'codex', message: 'Codex 出错：Selected model is at capacity. Please try a different model.' }, 'provider_transient'],
  ];
  for (const [raw, category] of cases) {
    assert.equal(normalizeApiError(raw, {
      source: raw.source, provider: raw.provider, phase: 'before_first_token',
    }).category, category, String(raw.code));
  }
});

test('runtime deduplicates one event but never creates a cross-request circuit', () => {
  const logs = [];
  const metrics = new Map();
  const runtime = createApiErrorPolicyRuntime({
    now: () => 5_000,
    random: () => 0,
    logger: {
      info(event, fields) { logs.push({ event, fields }); },
      warn(event, fields) { logs.push({ event, fields }); },
      error(event, fields) { logs.push({ event, fields }); },
    },
    metrics: {
      inc(name) { metrics.set(name, (metrics.get(name) || 0) + 1); },
      set() {},
    },
  });
  const raw = { httpStatus: 503, source: 'claude_result', provider: 'claude' };
  const one = runtime.evaluate(raw, { source: raw.source, provider: raw.provider, idempotencyKey: 'turn-1' });
  const duplicate = runtime.evaluate(raw, { source: raw.source, provider: raw.provider, idempotencyKey: 'turn-1' });
  assert.equal(one.action, 'retry');
  assert.equal(duplicate.duplicate, true);
  const two = runtime.evaluate(raw, { source: raw.source, provider: raw.provider, idempotencyKey: 'turn-2' });
  const three = runtime.evaluate(raw, { source: raw.source, provider: raw.provider, idempotencyKey: 'turn-3' });
  assert.equal(two.action, 'retry');
  assert.equal(three.action, 'retry');
  assert.deepEqual(runtime.snapshot().circuits, []);
  assert.equal(logs.length, 3);
  runtime.recordSuccess('claude', { retryAttempt: 1 });
  assert.equal(metrics.get('multicc_api_error_retry_succeeded_total'), 1);
});

test('provider identity remains diagnostic and cannot block a later request', () => {
  const runtime = createApiErrorPolicyRuntime({
    now: () => 5_000,
    random: () => 0,
  });
  const raw = { httpStatus: 503, source: 'codex_event' };
  const fail = (cli, providerId, idempotencyKey) => runtime.evaluate(raw, {
    source: raw.source,
    provider: cli,
    ...(providerId == null ? {} : { providerId }),
    idempotencyKey,
  });
  assert.equal(fail('codex', 'provider-a', 'a-1').action, 'retry');
  assert.equal(fail('codex', 'provider-a', 'a-2').action, 'retry');
  assert.equal(fail('codex', 'provider-b', 'b-1').action, 'retry');
  runtime.recordSuccess('codex', { providerId: 'provider-b' });
  runtime.recordSuccess('codex', { providerId: 'provider-a' });
  assert.equal(fail('claude', null, 'claude-default-1').action, 'retry');
  assert.equal(fail('claude', null, 'claude-default-2').action, 'retry');
  assert.equal(fail('codex', null, 'codex-default-1').action, 'retry');
  runtime.recordSuccess('codex');
  runtime.recordSuccess('claude');
  assert.deepEqual(runtime.snapshot().circuits, []);
});

test('known-harmless provider stderr chatter is filtered, real errors are kept', () => {
  // Lines measured from multicc-error.log noise (100+ skill warnings per log,
  // model-refresh timeouts, mid-turn delta warnings). These never affect the
  // turn outcome, so the turn engine drops them before the warn log and the
  // close-time stderr tail.
  const harmless = [
    '2026-08-11T05:55:18.051710Z ERROR codex_core::session::session: failed to load skill [/Users/x/.codex/skills/foo] missing YAML frontmatter delimited by ---',
    '2026-08-11T03:55:19.699334Z ERROR codex_core::session::session: failed to load skill [/Users/x/.codex/skills/bar] missing field `description`',
    '2026-08-11T06:25:18.151557Z ERROR codex_models_manager::manager: failed to refresh available models: timeout waiting for child process to exit',
    '2026-08-11T07:25:18.305148Z ERROR codex_models_manager::manager: failed to renew cache TTL: EOF while parsing a value at line 1 column 0',
    'codex_core::util: OutputTextDelta without active item',
    'codex_core::util: ReasoningSummaryDelta without active item',
    '2026-08-12T01:02:03.456Z ERROR codex_core::util: Custom tool call output is missing for call id: call_l6W8pqQJxR9axWZ510dKYHcL',
    '2026-08-11T05:00:00.000Z ERROR codex_rollout::list: state db returned stale rollout path for thread 1234: /root/rollout',
    'Reading additional input from stdin...',
    '',
  ];
  for (const line of harmless) {
    assert.equal(isKnownHarmlessStderrLine(line), true, JSON.stringify(line));
  }
  // Real signals that must keep flowing into the warn log and the tail.
  const meaningful = [
    '2026-08-11T05:10:00Z ERROR codex_core::tools::router: error=agent type is currently not available',
    '2026-08-11T05:10:00Z ERROR rmcp::transport::worker: worker quit with fatal: Transport channel closed',
    'stream error: unexpected status 429 Too Many Requests',
    'error: failed to connect to 127.0.0.1:3000: Connection refused',
  ];
  for (const line of meaningful) {
    assert.equal(isKnownHarmlessStderrLine(line), false, JSON.stringify(line));
  }
});

test('the canonical API-error signature list stays in sync with the actual matchers', () => {
  // The classify/push prompts describe the E-state vocabulary by rendering
  // API_ERROR_SIGNATURES. This test pins the invariant that makes that
  // honest: every advertised signature is actually recognized by the policy
  // (error-only prefix OR a specific text-fallback category) when it appears
  // in a trusted provider message.
  for (const sig of API_ERROR_SIGNATURES) {
    const message = `${sig}: request failed before completion`;
    const recognized = isErrorOnlyText(message)
      || normalizeApiError({ message, source: 'claude_result', provider: 'claude' }).category !== 'unknown';
    assert.equal(recognized, true, `unrecognized signature: ${sig}`);
  }
  // The prompts render the same list, so classifier instructions and the
  // detection vocabulary cannot drift apart silently.
  assert.equal(typeof apiErrorSignaturesQuoted(), 'string');
  for (const sig of API_ERROR_SIGNATURES) {
    assert.equal(apiErrorSignaturesQuoted().includes(sig), true);
  }
});

// A revoked OAuth credential used to fall through every pattern and land in
// 'unknown' — which is retryable, so the turn was replayed against an account
// the server had already rejected, and Auto kept offering it. Naming the
// wording is what makes it a permanent auth verdict instead.
test('a revoked OAuth credential is an auth failure, not an unknown one', () => {
  const revoked = decide({
    source: 'claude-exp_event',
    message: 'Failed to authenticate: OAuth token revoked. '
      + 'Please log in again or contact your administrator.',
  }, { provider: 'claude-exp' });
  assert.equal(revoked.error.category, 'authentication_permission');
  assert.equal(revoked.error.retryable, false, 'a dead credential must not be retried');
  assert.equal(revoked.error.safeToRetry, false);
});

test('the redacted form still classifies, since the sanitizer eats the verb', () => {
  const revoked = decide({
    source: 'claude-exp_event',
    message: 'Failed to [REDACTED]: OAuth token revoked. Please log in again or contact your administrator.',
  }, { provider: 'claude-exp' });
  assert.equal(revoked.error.category, 'authentication_permission');
});

test('the inverted wording and the re-login prose both read as auth failures', () => {
  for (const message of [
    'Failed to authenticate',
    'Please log in again to continue',
    'the credentials were revoked',
    'OAuth token revoked',
  ]) {
    const decision = decide({ source: 'claude-exp_event', message }, { provider: 'claude-exp' });
    assert.equal(decision.error.category, 'authentication_permission', message);
  }
});

test('widening the auth wording did not swallow neighbouring diagnoses', () => {
  const cases = [
    ['rate limit exceeded, please try again later', 'rate_limit'],
    ['You have exceeded the 5-hour usage quota', 'billing_quota'],
    ['context window exceeded', 'context_token_limit'],
    ['502 bad gateway', 'provider_transient'],
  ];
  for (const [message, expected] of cases) {
    const decision = decide({ source: 'claude-exp_event', message }, { provider: 'claude-exp' });
    assert.equal(decision.error.category, expected, message);
  }
});

// ── Structured upstream rejections (Rust proxy usage/outcome event) ─────────
// A bare 429 cannot say WHY the request was refused. The proxy sees the
// upstream response, so it reports the verdict structurally; the policy must
// let that verdict choose the category and the remedy.

function proxyRejection(kind, extra = {}) {
  return {
    source: 'proxy_response',
    provider: 'claude',
    httpStatus: 429,
    code: 'UPSTREAM_HTTP_ERROR',
    message: 'upstream HTTP 429',
    rejection: {
      kind, scope: 'account', window: null, resetMs: null,
      code: null, model: null, source: 'headers', ...extra,
    },
  };
}

test('a structured transient rejection stays a rate limit with the CLI-lane fail-fast', () => {
  const decision = decide(proxyRejection('transient', { scope: 'request' }));
  assert.equal(decision.error.category, 'rate_limit');
  assert.equal(decision.error.rejection.kind, 'transient');
  assert.equal(decision.action, 'fail_fast', 'the CLI already backed off inside its own process');
  assert.equal(decision.reason, 'rate_limit_retried_by_cli');
  assert.equal(decision.error.maxAttempts, 0);
});

test('a structured account window waits for its exact reset', () => {
  const decision = decide(proxyRejection('window', {
    scope: 'account', window: '5h', resetMs: 1_600_000,
  }));
  assert.equal(decision.error.category, 'billing_quota');
  assert.equal(decision.error.httpStatus, 429);
  assert.equal(decision.error.retryAfterMs, 600_000);
  assert.equal(decision.action, 'wait_reset');
  assert.equal(decision.reason, 'quota_reset_required');
  assert.equal(decision.delayMs, 600_000, 'the reset instant is exact, not a backoff guess');
  assert.equal(decision.retryAt, 1_600_000);
  assert.equal(decision.error.userAction, '等待额度重置后重试');
  assert.match(retryNotice(decision), /约 10 分钟后重置/);
});

test('a model-scoped window names the model switch, not a wait-only remedy', () => {
  const decision = decide(proxyRejection('window', { scope: 'model', window: '1d' }));
  assert.equal(decision.error.category, 'billing_quota');
  assert.equal(decision.action, 'fail_fast');
  assert.equal(decision.reason, 'billing_quota_not_retryable');
  assert.match(decision.error.userAction, /换其他模型/);
  assert.doesNotMatch(retryNotice(decision), /不再整轮重放|限流窗口/);

  // With a reset instant the policy may wait, but the remedy still names the
  // model switch first.
  const waited = decide(proxyRejection('window', { scope: 'model', window: '5h', resetMs: 1_300_000 }));
  assert.equal(waited.action, 'wait_reset');
  assert.equal(waited.delayMs, 300_000);
  assert.match(waited.error.userAction, /换其他模型/);
});

test('a structured entitlement refusal is never replayed and points at the model', () => {
  const decision = decide(proxyRejection('entitlement', { scope: 'model', code: 'usage_credits_required' }));
  assert.equal(decision.error.category, 'billing_quota');
  assert.equal(decision.error.rejection.kind, 'entitlement');
  assert.equal(decision.error.rejection.source, 'headers');
  assert.equal(decision.action, 'fail_fast');
  assert.equal(decision.reason, 'billing_quota_not_retryable');
  assert.match(decision.error.userAction, /换一个模型/);
  const notice = retryNotice(decision);
  assert.match(notice, /换一个模型/);
  assert.doesNotMatch(notice, /不再整轮重放|限流窗口|受控重试/);
});

test('a structured billing rejection names the billing remedy', () => {
  const decision = decide(proxyRejection('billing', { scope: 'account' }));
  assert.equal(decision.error.category, 'billing_quota');
  assert.equal(decision.action, 'fail_fast');
  assert.match(decision.error.userAction, /充值、调整花费上限或换用其他线路/);
});

test('a structured rejection is ignored unless a 429 (or proxy_response) carried it', () => {
  const notA429 = {
    source: 'proxy_response', provider: 'claude', httpStatus: 500,
    message: 'upstream HTTP 500',
    rejection: { kind: 'entitlement', scope: 'model', window: null, resetMs: null, code: null, model: null, source: 'status' },
  };
  const decision = decide(notA429);
  assert.equal(decision.error.category, 'provider_transient');
  assert.equal(decision.error.rejection, null);
});

test('rejection validation keeps only the contract and treats every field as untrusted', () => {
  assert.equal(normalizeRejection(null), null);
  assert.equal(normalizeRejection('entitlement'), null);
  assert.equal(normalizeRejection({ kind: 'quota' }), null, 'unknown kinds have no meaning');
  const normalized = normalizeRejection({
    kind: 'window', scope: 'galaxy', window: '9y', resetMs: Number.NaN,
    code: 'c'.repeat(120), model: 'm'.repeat(120), source: 'psychic', injected: 'nope',
  });
  assert.deepEqual(normalized, {
    kind: 'window', scope: null, window: null, resetMs: null,
    code: 'c'.repeat(80), model: 'm'.repeat(80), source: null,
  });
  assert.equal(Object.isFrozen(normalized), true);
  assert.equal('injected' in normalized, false);
  assert.equal(normalizeRejection({ kind: 'window', scope: 'account', window: '5h', resetMs: 1_600_000.4 }).resetMs, 1_600_000);
});

// The production case (2026-10-23 11:21): Claude Pro + a Fable model, where the
// CLI printed the refusal as text and the only structured hint left was "429".
// Waiting can never fix an entitlement wall, so it must not read as a rate
// limit — the remedy is another model or another account.
test('the credits-required CLI envelope is an entitlement refusal, not a rate limit', () => {
  const envelope = detectErrorEnvelope('claude',
    'API Error: Request rejected (429) · Usage credits are required for this model.');
  assert.equal(envelope.source, 'claude_result');
  assert.equal(envelope.httpStatus, 429);
  const decision = decide(envelope);
  assert.equal(decision.error.category, 'billing_quota');
  assert.equal(decision.action, 'fail_fast');
  assert.equal(decision.reason, 'billing_quota_not_retryable');
  assert.equal(decision.error.rejection.kind, 'entitlement');
  assert.equal(decision.error.rejection.scope, 'model');
  assert.equal(decision.error.rejection.source, 'text');
  assert.equal(Object.isFrozen(decision.error.rejection), true);
  const notice = retryNotice(decision);
  assert.match(notice, /换一个模型/);
  assert.doesNotMatch(notice, /不再整轮重放|限流窗口/);
});

test('every not-entitled wording lands in billing_quota with a model remedy', () => {
  for (const message of [
    'API Error: Request rejected (429) · Usage credits are required for this model.',
    'extra usage is required to use this model',
    'This model is not available on your plan.',
    'this model is not included in your plan',
    '该模型暂未开放',
    '当前套餐不支持该模型',
  ]) {
    const decision = decide({ source: 'claude_result', provider: 'claude', httpStatus: 429, message });
    assert.equal(decision.error.category, 'billing_quota', message);
    assert.equal(decision.error.rejection.kind, 'entitlement', message);
    assert.equal(decision.action, 'fail_fast', message);
    assert.doesNotMatch(retryNotice(decision), /限流窗口/, message);
  }
});

test('opencode log-surfaced provider errors are trusted and classified like events', () => {
  // The provider-log watchdog surfaces an error the CLI swallowed into its own
  // log (no stdout event). Rust's TRUSTED_TEXT_SOURCES must include that source,
  // otherwise the text is never classified: category stays `unknown`, Auto has
  // no failover reason, and the turn retries on the same broken line forever.
  const message = 'AI_APICallError: Cannot connect to API: ECONNRESET (connection reset by peer)';
  const raw = { provider: 'opencode', code: 'provider_log_error', message };
  const fromLog = decide({ ...raw, source: 'opencode_log' });
  const fromEvent = decide({ ...raw, source: 'opencode_event' });
  assert.equal(fromLog.error.category, 'network');
  assert.equal(fromLog.error.category, fromEvent.error.category);
  assert.equal(fromLog.action, fromEvent.action);
  assert.equal(fromLog.action, 'retry');
});

test('spawn ENOENT points at the missing executable instead of generic adapter settings', () => {
  // The lane's executable (or the Rust front door beside the addon) vanished
  // from disk; hunting through CLI/Provider settings would never fix it.
  const result = decide({ code: 'ENOENT', message: 'spawn [PATH] ENOENT', source: 'process_stderr', provider: 'agy' });
  assert.equal(result.error.category, 'adapter_configuration');
  assert.equal(result.action, 'fail_fast');
  assert.match(result.error.userAction, /可执行文件不存在/);
  assert.match(result.error.userAction, /\.\/multicc start/);
  // A genuine configuration mistake keeps the generic wording.
  const config = decide({ code: 'provider_error', message: 'Error: Invalid session ID. Must be a valid UUID.', source: 'process_stderr', provider: 'claude-exp' });
  assert.equal(config.error.category, 'adapter_configuration');
  assert.equal(config.error.userAction, '检查 CLI、Provider 和适配器配置');
});

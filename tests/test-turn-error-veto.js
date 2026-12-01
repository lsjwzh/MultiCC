'use strict';

// clearErrorFlagsForSucceededTurn is the close-time veto that keeps mid-stream
// error noise from classifying a turn that provably succeeded (durable final
// result + clean close) as an API error. The veto is only sound because
// turn.resultDurable is exclusively set for persisted non-error results, so a
// real API failure can never reach it — these tests pin both directions.

const assert = require('assert');
const { clearErrorFlagsForSucceededTurn } = require('../src/native/binding').turnLifecycle;

function stateful(over = {}) {
  return {
    turn: { resultDurable: true, resultRunnerId: 'runner-1' },
    runner: { runnerId: 'runner-1', completionOutcome: { version: 1, state: 'completed', settled: true }, sawApiError: true, apiErrorRaw: { code: 'error' }, adapterError: 'boom' },
    cs: { _sawApiError: true, _adapterError: 'boom',
      _codexTransportError: 'connection reset', _codexPendingStreamError: 'stream interrupted' },
    ...over,
  };
}

{
  // The incident shape: codex emitted a housekeeping error item mid-stream,
  // then exited 0 with the result durably saved.
  const { turn, runner, cs } = stateful();
  const cleared = clearErrorFlagsForSucceededTurn(turn, runner, cs, { code: 0, killReason: null });
  assert.strictEqual(cleared, true);
  assert.strictEqual(runner.sawApiError, false);
  assert.strictEqual(runner.apiErrorRaw, null);
  assert.strictEqual(runner.adapterError, null);
  assert.strictEqual(cs._sawApiError, false);
  assert.strictEqual(cs._adapterError, null);
  assert.strictEqual(cs._codexTransportError, '');
  assert.strictEqual(cs._codexPendingStreamError, '');
}

{
  // Streaming path passes no exit code; adapter completion also proves that send resolved.
  const { turn, runner, cs } = stateful();
  const cleared = clearErrorFlagsForSucceededTurn(turn, runner, cs, { killReason: null });
  assert.strictEqual(cleared, true);
  assert.strictEqual(runner.sawApiError, false);
}

{
  // Non-zero exit keeps the flags: the classifier must still see them.
  const { turn, runner } = stateful();
  const cleared = clearErrorFlagsForSucceededTurn(turn, runner, null, { code: 1, killReason: null });
  assert.strictEqual(cleared, false);
  assert.strictEqual(runner.sawApiError, true);
  assert.ok(runner.apiErrorRaw);
}

{
  // User/lifecycle kills keep the flags.
  const { turn, runner } = stateful();
  const cleared = clearErrorFlagsForSucceededTurn(turn, runner, null, { code: 0, killReason: 'user' });
  assert.strictEqual(cleared, false);
  assert.strictEqual(runner.sawApiError, true);
}

{
  // No durable result → a real failure (e.g. turn.failed then exit 0) still
  // classifies; the veto must never swallow it.
  const { turn, runner } = stateful({ turn: { resultDurable: false } });
  const cleared = clearErrorFlagsForSucceededTurn(turn, runner, null, { code: 0, killReason: null });
  assert.strictEqual(cleared, false);
  assert.strictEqual(runner.sawApiError, true);
}

{
  // A clean turn with no flags is a no-op.
  const turn = { resultDurable: true };
  const runner = { sawApiError: false, apiErrorRaw: null, adapterError: null };
  const cleared = clearErrorFlagsForSucceededTurn(turn, runner, null, { code: 0, killReason: null });
  assert.strictEqual(cleared, false);
}

{
  // "Codex 出错：Selected model is at capacity" as the assistant text: the
  // boundary envelope is provider-owned fault evidence. Even with a durable
  // result and clean exit the flags must survive so the classifier sees the
  // error and does not advance the FIFO.
  const { turn, runner, cs } = stateful();
  const envelope = { source: 'codex_event', provider: 'codex', message: 'Codex 出错：Selected model is at capacity. Please try a different model.', httpStatus: null, body: null };
  const cleared = clearErrorFlagsForSucceededTurn(turn, runner, cs, { code: 0, killReason: null, boundaryErrorEnvelope: envelope });
  assert.strictEqual(cleared, false);
  assert.strictEqual(runner.sawApiError, true);
  assert.ok(runner.apiErrorRaw);
  assert.strictEqual(cs._sawApiError, true);
}

{
  // The counterexample to "a real API failure can never reach the veto": the
  // OpenCode ACP agent swallows the upstream error ("AI_APICallError: The
  // inference service is overloaded") and settles the prompt with `end_turn`,
  // so the result is durable and the protocol outcome is `completed`. The only
  // failure signal is the provider log watchdog's stamp on the runner
  // (`apiErrorRaw.code === 'provider_log_error'`, `source: 'opencode_log'`).
  // It must survive the veto so `evaluateTurnApiError` classifies it
  // (provider_transient) and Auto failover / the one-shot handoff can run.
  const message = 'AI_APICallError: The inference service is overloaded. Please try again later.';
  const { turn, runner, cs } = stateful({
    runner: { runnerId: 'runner-1', completionOutcome: { version: 1, state: 'completed', settled: true }, sawApiError: true, adapterError: message,
      apiErrorRaw: { source: 'opencode_log', provider: 'opencode', code: 'provider_log_error', message } },
    cs: { _sawApiError: true, _adapterError: message },
  });
  const cleared = clearErrorFlagsForSucceededTurn(turn, runner, cs, { killReason: null });
  assert.strictEqual(cleared, false);
  assert.strictEqual(runner.sawApiError, true);
  assert.strictEqual(runner.apiErrorRaw.code, 'provider_log_error');
  assert.strictEqual(runner.adapterError, message);
  assert.strictEqual(cs._adapterError, message);
  // Without the watchdog stamp the same shape is still ordinary noise.
  const noise = stateful({ runner: { runnerId: 'runner-1', completionOutcome: { version: 1, state: 'completed', settled: true }, sawApiError: true,
    apiErrorRaw: { source: 'opencode_event', code: 'AI_APICallError', message } } });
  assert.strictEqual(clearErrorFlagsForSucceededTurn(noise.turn, noise.runner, null, { killReason: null }), true);
  assert.strictEqual(noise.runner.apiErrorRaw, null);
}

console.log('test-turn-error-veto: OK');

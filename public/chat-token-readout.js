'use strict';

// Turns one assistant turn's usage block into the numbers the context bar shows.
//
// Claude-family CLIs report usage for a single API request, so input + cache
// reads + cache writes is exactly what sat in the context window. Codex reports
// running counters instead: MultiCC diffs them per turn, but the diff still SUMS
// every API request the turn made, so its cache-read bucket counts the same
// resident prefix once per request. Adding those buckets up produced readouts
// like "本轮 14829.9k/1000k (100.0%)" for a turn whose real context was ~0.5M.
//
// No single request can exceed the model's context window, so a block whose
// total lands above the window is provably an aggregate. That is the signal this
// module keys off — it needs no CLI name, and it cannot fire for a well-formed
// single-request block, so every other CLI keeps its existing readout.
(function attachChatTokenReadout(root, factory) {
  const api = factory();
  if (typeof module === 'object' && module.exports) module.exports = api;
  if (root) root.MultiCCChatTokenReadout = api;
})(typeof window !== 'undefined' ? window : globalThis, function createApi() {
  function count(value) {
    const parsed = Number(value);
    return Number.isFinite(parsed) && parsed > 0 ? parsed : 0;
  }

  const EMPTY = Object.freeze({
    input: 0,
    output: 0,
    total: 0,
    billed: 0,
    aggregated: false,
    withinWindow: true,
  });

  /**
   * @param {object|null} usage  one assistant turn's usage block
   * @param {number} contextWindow  the model's context window, 0/undefined if unknown
   * @returns {{input:number,output:number,total:number,billed:number,
   *            aggregated:boolean,withinWindow:boolean}}
   *   `total` drives the percentage. `aggregated` marks a turn whose counters
   *   sum several requests, so the caller can label the readout as an estimate
   *   instead of presenting it as measured context occupancy.
   */
  function turnContext(usage, contextWindow) {
    if (!usage || typeof usage !== 'object') return EMPTY;
    const fresh = count(usage.input_tokens);
    const output = count(usage.output_tokens);
    const resident = fresh
      + count(usage.cache_read_input_tokens)
      + count(usage.cache_creation_input_tokens);
    const billed = resident + output;
    const window = count(contextWindow);
    // OpenCode 原生记录给出了最后一次请求的水位，与本轮累计计费用量分开。
    const measured = count(usage.context_tokens);
    if (measured) {
      return Object.freeze({ input: count(usage.context_input_tokens),
        output: count(usage.context_output_tokens), total: measured, billed,
        aggregated: false, withinWindow: !window || measured <= window });
    }
    if (!window || billed <= window) {
      return Object.freeze({
        input: resident,
        output,
        total: billed,
        billed,
        aggregated: false,
        withinWindow: true,
      });
    }
    // Drop the cache buckets: they are the part that repeats across requests.
    // Fresh input and output are each counted once per request, so their sum is
    // an upper bound on the turn's context rather than a multiple of it.
    const total = fresh + output;
    return Object.freeze({
      input: fresh,
      output,
      total,
      billed,
      aggregated: true,
      withinWindow: total <= window,
    });
  }

  /**
   * The context a single API request actually carried, in tokens.
   *
   * `message_start` reports the prompt side of one request before the reply
   * exists: fresh input plus whatever was served from cache is, by definition,
   * everything that sat in the window for that call. It needs no heuristic —
   * one request cannot double-count its own prefix — so when the stream has
   * given us one, it beats any turn-level arithmetic.
   *
   * @param {object|null} usage  one request's usage block
   * @returns {number} resident prompt tokens, 0 when unknown
   */
  function requestContext(usage) {
    if (!usage || typeof usage !== 'object') return 0;
    return count(usage.input_tokens)
      + count(usage.cache_read_input_tokens)
      + count(usage.cache_creation_input_tokens);
  }

  // 缺少缓存分项本身不代表估算。只有 Web2API 明确标记的用量使用估算口径。
  function isWeb2ApiEstimate(usage) {
    return usage?.usageSource === 'gemini-web2api' && usage.breakdownKnown === false;
  }

  return Object.freeze({ turnContext, requestContext, isWeb2ApiEstimate });
});

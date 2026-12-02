'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const { normalizeResponsesHistory, preprocessResponsesHistory, repairRejectedResponsesHistory, stripReasoningContent, stripUnresolvedItemReferences } = require('../src/native/binding').modelHistoryConverter;

test('all observed history types survive preprocessing and valid IDs remain unchanged', () => {
  const body = { input: [
    { type: 'message', id: 'msg_1', role: 'assistant', phase: 'commentary', content: [{ type: 'output_text', text: 'Working' }] },
    { type: 'reasoning', id: 'rs_1', encrypted_content: 'opaque', summary: [], internal_chat_message_metadata_passthrough: { a: 1 } },
    { type: 'function_call', id: 'fc_1', call_id: 'call_1', name: 'exec_command', namespace: 'functions', arguments: '{ "cmd": "pwd" }' },
    { type: 'function_call_output', id: 'fco_1', call_id: 'call_1', output: 'ok' },
    { type: 'custom_tool_call', id: 'ctc_1', call_id: 'call_2', name: 'exec', status: 'completed', input: 'text("ok")' },
    { type: 'custom_tool_call_output', id: 'ctco_1', call_id: 'call_2', output: [{ type: 'input_image', image_url: 'data:image/png;base64,abc' }] },
    { type: 'agent_message', id: 'amsg_1', author: 'worker', recipient: 'root', content: 'done' },
    { type: 'future_tool_call', id: 'foreign_unknown', input: 'unknown definition' },
    { type: '__proto__', id: 'opaque', content: 'unknown' },
    { type: 'constructor', id: 'opaque', content: 'unknown' },
  ] };
  assert.equal(preprocessResponsesHistory(body).body, body);
  assert.deepEqual(preprocessResponsesHistory(body).changes, []);
});

test('converts foreign record IDs first, preserves call IDs, content and references, and is idempotent', () => {
  const body = { input: [
    { type: 'function_call', id: 'tool_1', call_id: 'tool_1', name: 'exec_command', arguments: '{ "cmd": "pwd" }' },
    { type: 'function_call_output', id: 'foreign_output', call_id: 'tool_1', output: 'ok' },
    { type: 'item_reference', id: 'tool_1' },
    { type: 'custom_tool_call', id: 'toolu_2', call_id: 'toolu_2', name: 'exec', input: 'return 1' },
    { type: 'custom_tool_call_output', id: 'call_2', call_id: 'toolu_2', output: '1' },
  ] };
  const original = structuredClone(body);
  const result = preprocessResponsesHistory(body);
  assert.match(result.body.input[0].id, /^fc_[a-f0-9]{32}$/);
  assert.match(result.body.input[1].id, /^fco_/);
  assert.equal(result.body.input[2].id, result.body.input[0].id);
  assert.match(result.body.input[3].id, /^ctc_/);
  assert.match(result.body.input[4].id, /^ctco_/);
  for (const index of [0, 1, 3, 4]) {
    const { id, ...rest } = result.body.input[index];
    const { id: oldId, ...before } = original.input[index];
    assert.deepEqual(rest, before);
  }
  assert.deepEqual(body, original);
  assert.equal(preprocessResponsesHistory(result.body).body, result.body);
  assert.deepEqual(preprocessResponsesHistory(body).body, result.body, 'same input gets same IDs');
});

test('normalizes object arguments without parsing strings or rewriting free-form tools', () => {
  const body = { input: [
    { type: 'function_call', arguments: { cmd: 'echo "中文"', nested: [1, 2] } },
    { type: 'function_call', arguments: '{broken json' },
    { type: 'custom_tool_call', input: 'arbitrary non-JSON code' },
  ] };
  const result = preprocessResponsesHistory(body);
  assert.deepEqual(JSON.parse(result.body.input[0].arguments), body.input[0].arguments);
  assert.equal(result.body.input[1], body.input[1]);
  assert.equal(result.body.input[2], body.input[2]);
});

test('duplicate foreign record IDs stay distinct unless a reference is ambiguous', () => {
  const input = [1, 2].map(n => ({ type: 'function_call', id: 'tool_same', call_id: `call_${n}`, arguments: '{}' }));
  const converted = preprocessResponsesHistory({ input });
  assert.notEqual(converted.body.input[0].id, converted.body.input[1].id);
  const ambiguous = { input: [...input, { type: 'item_reference', id: 'tool_same' }] };
  assert.equal(preprocessResponsesHistory(ambiguous).body, ambiguous);
});

test('only a precise upstream rejection enables omission of an optional field', () => {
  const body = { input: [{ type: 'function_call', id: 'fc_a', call_id: 'tool_a', name: 'exec', arguments: '{}', status: 'alien' }] };
  const error = { param: 'input[0].status', message: "Unknown parameter: 'input[0].status'." };
  const repaired = repairRejectedResponsesHistory(body, error);
  assert.deepEqual(repaired.body.input[0], { type: 'function_call', id: 'fc_a', call_id: 'tool_a', name: 'exec', arguments: '{}' });
  assert.equal(body.input[0].status, 'alien');
  assert.equal(repaired.changes[0].action, 'omit');
  assert.equal(repairRejectedResponsesHistory(repaired.body, error), null);
  const idError = { message: "Invalid 'input[0].id': 'fc_a'. Expected an ID that begins with 'other'." };
  assert.equal(Object.hasOwn(repairRejectedResponsesHistory(body, idError).body.input[0], 'id'), false);
  assert.equal(repairRejectedResponsesHistory({ input: [...body.input, { type: 'item_reference', id: 'fc_a' }] }, idError), null);
  const invalidType = repairRejectedResponsesHistory({ input: [{ ...body.input[0], id: null }] }, {
    param: 'input[0].id', code: 'invalid_type', message: "Invalid type for 'input[0].id': expected a string, got null.",
  });
  assert.equal(Object.hasOwn(invalidType.body.input[0], 'id'), false);
});

test('never guesses or drops semantic history, reasoning, tool schemas or unknown definitions', () => {
  const body = { input: [
    { type: 'function_call', id: 'fc_a', name: 'exec', call_id: 'call_a', arguments: '{}', content: 'hello' },
    { type: 'reasoning', id: 'bad', encrypted_content: 'opaque' },
  ], tools: [{ type: 'function', name: 'exec', parameters: { type: 'object' }, strict: true }] };
  for (const param of ['input[0]', 'input[0].call_id', 'input[0].arguments', 'input[0].name', 'input[0].content', 'input[1].id', 'input[1].encrypted_content', 'tools[0]', 'tools[0].parameters', 'input[0].__proto__', 'input[999].id']) {
    assert.equal(repairRejectedResponsesHistory(body, { param, message: `Unknown parameter: '${param}'.` }), null, param);
  }
  assert.equal(repairRejectedResponsesHistory(body, { param: 'input[0].id', message: 'Account is suspended' }), null);
  const repaired = repairRejectedResponsesHistory(body, { param: 'tools[0].strict', message: "Unsupported parameter: 'tools[0].strict'." });
  assert.deepEqual(repaired.body.tools[0], { type: 'function', name: 'exec', parameters: { type: 'object' } });
  assert.equal(body.tools[0].strict, true);
});

test('unrelated protocol histories are not implicitly transplanted', () => {
  for (const body of [undefined, { input: 'hello' }, { messages: [{ role: 'assistant', content: [{ type: 'tool_use', id: 'toolu_1' }] }] }]) {
    assert.equal(preprocessResponsesHistory(body).body, body);
  }
});

test('stripReasoningContent empties third-party reasoning content the official backend rejects', () => {
  const body = { model: 'gpt-5.2', input: [
    { type: 'message', role: 'assistant', content: [{ type: 'output_text', text: 'kept' }] },
    { type: 'reasoning', id: 'rs_1', summary: [], content: [{ type: 'reasoning_text', text: 'third-party chain of thought' }] },
    { type: 'reasoning', id: 'rs_2', summary: [{ type: 'summary_text', text: 'official shape' }] },
    { type: 'reasoning', id: 'rs_3', summary: [], content: [] },
    { type: 'function_call', id: 'fc_1', call_id: 'call_1', name: 'exec', arguments: '{}' },
  ] };
  const original = structuredClone(body);
  const result = stripReasoningContent(body);
  assert.deepEqual(body, original, 'input body untouched');
  assert.equal(Object.hasOwn(result.body.input[1], 'content'), false);
  assert.deepEqual(result.body.input[2], body.input[2]);
  assert.deepEqual(result.body.input[3], body.input[3]);
  assert.deepEqual(result.body.input[0], body.input[0]);
  assert.equal(result.changes.length, 1);
  assert.deepEqual(result.changes[0], { path: 'input[1].content', itemType: 'reasoning', action: 'omit', rule: 'reasoning_content_not_accepted' });
  assert.deepEqual(stripReasoningContent(result.body).changes, [], 'idempotent');
});

// The single pass every Codex route runs (src/model-history-converter), with
// its per-upstream flag. The three callers — cli-provider-router's request hook,
// the official relay's ChatGPT dial and that relay's hook-less fall-through —
// differ ONLY in this flag, so this is where the difference between "official"
// and "everyone else" is pinned.
test('the shared history pass is provider-agnostic except for the one official rule', () => {
  const thirdPartyHistory = () => ({ model: 'gpt-5.2', previous_response_id: 'resp_foreign', input: [
    { type: 'message', role: 'user', content: [{ type: 'input_text', text: 'hi' }] },
    // A third-party reasoning item: inline content, an encrypted blob the
    // ChatGPT backend could not verify, and an id its upstream minted.
    { type: 'reasoning', id: 'rs_foreign', summary: [], encrypted_content: 'gAAAAABqooA_thirdparty', content: [{ type: 'reasoning_text', text: 'chain of thought' }] },
    { type: 'function_call', id: 'fc_foreign', call_id: 'call_1', name: 'exec', arguments: '{}' },
  ] });
  // The generic half is unconditional: the dangling shapes go for every
  // provider, and the foreign record id is converted rather than dropped.
  for (const body of [normalizeResponsesHistory(thirdPartyHistory()).body,
                      normalizeResponsesHistory(thirdPartyHistory(), { omitReasoningContent: true }).body]) {
    assert.equal(Object.hasOwn(body, 'previous_response_id'), false, 'store:false reference dropped');
    assert.equal(body.input[2].id.startsWith('fc_'), true, 'foreign call id converted, tool pairing kept');
  }
  const kept = normalizeResponsesHistory(thirdPartyHistory()).body;
  // A third-party upstream accepts this content — it is the context that
  // provider produced — so no route but the official dial may remove it.
  assert.deepEqual(kept.input[1].content, [{ type: 'reasoning_text', text: 'chain of thought' }]);
  assert.equal(Object.hasOwn(kept.input[1], 'encrypted_content'), true,
    'the blob is left for the upstream that minted it; only a rejection proves it unverifiable');
  const official = normalizeResponsesHistory(thirdPartyHistory(), { omitReasoningContent: true });
  assert.equal(Object.hasOwn(official.body.input[1], 'content'), false,
    'the official dial sets the one flag that empties it');
});

test('the official rule runs before the reference pass, so an emptied item cannot linger as a husk', () => {
  // Order is load-bearing, not incidental: stripping the content is what turns a
  // foreign reasoning item into an id-only husk, and the reference pass is what
  // removes it. A content-less {id,type} reasoning item left behind would draw
  // the very rejection this pass exists to avoid.
  const body = () => ({ input: [
    { type: 'reasoning', id: 'rs_thirdparty', summary: [], content: [{ type: 'reasoning_text', text: 'chain of thought' }] },
  ] });
  const official = normalizeResponsesHistory(body(), { omitReasoningContent: true });
  assert.equal(official.body.input.length, 0, 'content stripped → husk dropped in the same pass');
  assert.deepEqual(official.changes.map(c => c.action), ['omit', 'omit']);
  assert.equal(official.changes[1].rule, 'store_false_reference');
  // The same item on a third-party route keeps its content, so it is NOT a husk
  // and survives — the flag decides the outcome, not the item.
  const kept = normalizeResponsesHistory(body());
  assert.equal(kept.body.input.length, 1);
  assert.equal(Object.hasOwn(kept.body.input[0], 'content'), true);
  // A turn that needs no correction stays byte-identical, so a caller can hand
  // the base body straight back to the wire.
  const untouched = { input: [{ type: 'message', role: 'user', content: [{ type: 'input_text', text: 'hi' }] }] };
  assert.equal(normalizeResponsesHistory(untouched).body, untouched);
  assert.deepEqual(normalizeResponsesHistory(untouched).changes, []);
});

// DeepSeek's Responses endpoint deserializes replayed `input` into a type where
// web_search_call.action.queries is required: a thread recorded on another
// upstream (the older shape has only `query`) 422s on EVERY turn with
// "missing field `queries`". Pinned from a real session whose 18 of 19 search
// items lacked the field.
test('a search web_search_call without queries gets it filled from the single query', () => {
  const body = () => ({ input: [
    { type: 'message', role: 'user', content: [{ type: 'input_text', text: 'find it' }] },
    { type: 'web_search_call', status: 'completed', action: { type: 'search', query: 'cat litter box 1688' } },
    { type: 'web_search_call', status: 'completed', action: { type: 'search', query: 'q1', queries: ['q1', 'q2'] } },
    { type: 'web_search_call', status: 'completed', action: { type: 'search' } },
    { type: 'web_search_call', status: 'completed', action: { type: 'open_page', url: 'https://example.com' } },
  ] });
  const original = body();
  const result = normalizeResponsesHistory(structuredClone(original));
  assert.deepEqual(result.body.input[1].action, { type: 'search', query: 'cat litter box 1688', queries: ['cat litter box 1688'] });
  assert.deepEqual(result.body.input[2].action.queries, ['q1', 'q2'], 'an existing list is never rewritten');
  assert.deepEqual(result.body.input[3].action, { type: 'search', queries: [] }, 'no query to copy: an empty list still satisfies the schema');
  assert.deepEqual(result.body.input[4], original.input[4], 'only search actions carry the field');
  assert.deepEqual(result.changes.map(c => c.path), ['input[1].action.queries', 'input[3].action.queries']);
  assert.equal(result.changes[0].rule, 'web_search_queries_required');
  assert.equal(normalizeResponsesHistory(result.body).body, result.body, 'idempotent: a second pass changes nothing');
  assert.deepEqual(normalizeResponsesHistory(result.body).changes, []);
  // The official dial runs the same pass; the field is optional in Codex's own type.
  assert.deepEqual(normalizeResponsesHistory(structuredClone(original), { omitReasoningContent: true }).body.input[1].action.queries, ['cat litter box 1688']);
  assert.equal(Object.hasOwn(original.input[1].action, 'queries'), false, 'the input body is never mutated');
});

test('the request hook that serves every third-party route repairs the search items', () => {
  const { createCodexHistoryHooks } = require('../src/native/binding').codexHistoryHooks;
  const hooks = createCodexHistoryHooks();
  const body = { model: 'deepseek-v4-flash', input: [
    { type: 'web_search_call', status: 'completed', action: { type: 'search', query: 'wb 961296912' } },
  ] };
  const out = hooks.onRequest({ protocol: 'openai-responses', body, providerId: 'p', sessionId: 's', role: 'main' });
  assert.deepEqual(out.body.input[0].action.queries, ['wb 961296912']);
  const clean = { input: [{ type: 'web_search_call', action: { type: 'search', query: 'a', queries: ['a'] } }] };
  assert.equal(hooks.onRequest({ protocol: 'openai-responses', body: clean }), undefined, 'a clean thread is forwarded byte-identical');
});

test('an encrypted-content verification rejection strips every reasoning blob at once', () => {
  const body = { input: [
    { type: 'reasoning', id: 'rs_1', summary: [], encrypted_content: '944aa366-6fab-4f1e-8a03-3dfb22f964ef-0' },
    { type: 'reasoning', id: 'rs_2', summary: [], encrypted_content: 'gAAAAABqooA_IxjuReie' },
    { type: 'reasoning', id: 'rs_3', summary: [{ type: 'summary_text', text: 'kept' }], encrypted_content: '' },
    { type: 'message', role: 'assistant', content: [{ type: 'output_text', text: 'kept' }], encrypted_content: 'not-reasoning' },
  ] };
  const original = structuredClone(body);
  const rejection = {
    message: 'The encrypted content 944a...ef-0 could not be verified. Reason: Encrypted content could not be decrypted or parsed.',
  };
  const repaired = repairRejectedResponsesHistory(body, rejection);
  // Both third-party blobs go in one repair round, and each blob-less id the
  // strip leaves behind would draw a store:false item-not-found rejection on
  // the retry — so the same round drops those references too.
  assert.equal(repaired.changes.length, 5, 'blobs plus their dangling ids in one repair round');
  assert.equal(repaired.body.input.length, 2, 'blob-less empty-summary husks are dropped whole');
  assert.equal(Object.hasOwn(repaired.body.input[0], 'id'), false);
  assert.equal(repaired.body.input[0].summary.length, 1, 'the summary-only reasoning keeps its content, loses the id');
  assert.equal(repaired.body.input[0].encrypted_content, '', 'empty string blob is not a payload; untouched');
  assert.equal(repaired.body.input[1].encrypted_content, 'not-reasoning', 'non-reasoning items are opaque');
  assert.deepEqual(body, original, 'input body untouched');
  assert.equal(repairRejectedResponsesHistory(repaired.body, rejection), null, 'idempotent');
  // A rejection that is not about encrypted verification leaves history alone.
  assert.equal(repairRejectedResponsesHistory(body, { message: 'Account is suspended' }), null);
});

test('stripUnresolvedItemReferences removes every store:false-only reference shape', () => {
  const body = { model: 'gpt-5.3', previous_response_id: 'resp_foreign', input: [
    { type: 'item_reference', id: 'rs_ref' },
    { type: 'reasoning', id: 'rs_gone' }, // husk: content already stripped by an earlier pass
    { type: 'reasoning', id: 'rs_kept', encrypted_content: 'gAAAAA_official_verifiable' },
    { type: 'reasoning', id: 'rs_summary', summary: [{ type: 'summary_text', text: 'kept' }] },
    { type: 'message', id: 'msg_1', role: 'assistant', content: [{ type: 'output_text', text: 'kept' }] },
    { type: 'function_call', id: 'fc_1', call_id: 'call_1', name: 'exec', arguments: '{}' },
    'bare string items pass through',
  ] };
  const original = structuredClone(body);
  const result = stripUnresolvedItemReferences(body);
  assert.deepEqual(body, original, 'input body untouched');
  assert.equal(result.body.input.length, 5, 'reference, husk dropped; everything self-contained stays');
  assert.deepEqual(result.changes.map(change => change.path), [
    'previous_response_id', 'input[0]', 'input[1]', 'input[3].id',
  ]);
  assert.equal(result.body.input[0].id, 'rs_kept');
  assert.equal(result.body.input[1].summary.length, 1);
  assert.equal(Object.hasOwn(result.body.input[1], 'id'), false);
  assert.deepEqual(result.body.input[2], body.input[4]);
  assert.deepEqual(result.body.input[3], body.input[5]);
  assert.equal(result.body.input[4], 'bare string items pass through');
  assert.equal(result.body.previous_response_id, undefined);
  assert.deepEqual(stripUnresolvedItemReferences(result.body).changes, [], 'idempotent');
  // The id the upstream explicitly named is removed even from a substantive
  // item — its inline content stays.
  const named = stripUnresolvedItemReferences({ input: [
    { type: 'message', id: 'msg_named', role: 'user', content: [{ type: 'input_text', text: 'hi' }] },
  ] }, ['msg_named']);
  assert.equal(Object.hasOwn(named.body.input[0], 'id'), false);
  assert.equal(named.body.input[0].content[0].text, 'hi');
});

test('inline third-party reasoning content survives both the id strip and a named-id repair', () => {
  const inline = { type: 'reasoning', id: 'rs_third', content: [{ type: 'reasoning_text', text: 'cot' }] };
  const stripped = stripUnresolvedItemReferences({ input: [inline, { type: 'message', id: 'msg_1' }] });
  assert.equal(Object.hasOwn(stripped.body.input[0], 'id'), false);
  assert.deepEqual(stripped.body.input[0].content, [{ type: 'reasoning_text', text: 'cot' }]);
  // The upstream named this exact id: the id and any blob go, but the inline
  // content is the only context the item carries, so the item must survive —
  // dropping it would silently delete a third-party chain of thought.
  const named = stripUnresolvedItemReferences({ input: [inline] }, ['rs_third']);
  assert.equal(named.body.input.length, 1);
  assert.equal(Object.hasOwn(named.body.input[0], 'id'), false);
  assert.deepEqual(named.body.input[0].content, [{ type: 'reasoning_text', text: 'cot' }]);
});

test('an item-not-found rejection repairs by removing the named id and the whole reference family', () => {
  const body = { previous_response_id: 'resp_old', input: [
    { type: 'reasoning', id: 'rs_foreign', summary: [{ type: 'summary_text', text: 'chain' }] },
    { type: 'item_reference', id: 'rs_other' },
    { type: 'message', id: 'msg_1', role: 'assistant', content: [{ type: 'output_text', text: 'kept' }] },
  ] };
  const original = structuredClone(body);
  const rejection = {
    message: "Item with id 'rs_foreign' not found. Items are not persisted when `store` is set to false. Try again with `store` set to true, or remove this item from your input.",
  };
  const repaired = repairRejectedResponsesHistory(body, rejection);
  assert.equal(repaired.changes.length, 3, 'named id, the item_reference, and previous_response_id in one round');
  assert.equal(Object.hasOwn(repaired.body.input[0], 'id'), false);
  assert.equal(repaired.body.input[0].summary.length, 1, 'targeted: only the id goes, the summary stays');
  assert.deepEqual(repaired.body.input[1], body.input[2], 'the reference entry is dropped, the message shifts up');
  assert.equal(repaired.body.previous_response_id, undefined);
  assert.deepEqual(body, original, 'input body untouched');
  assert.equal(repairRejectedResponsesHistory(repaired.body, rejection), null, 'idempotent');
  // A rejection that names no missing item is not this rule.
  assert.equal(repairRejectedResponsesHistory(body, { message: 'Account is suspended' }), null);
});

test('an array-too-long content rejection repairs by stripping every reasoning item at once', () => {
  const body = { input: [
    { type: 'reasoning', id: 'rs_1', summary: [], content: [{ type: 'reasoning_text', text: 'one' }] },
    { type: 'reasoning', id: 'rs_2', summary: [], content: [{ type: 'reasoning_text', text: 'two' }] },
  ] };
  const rejection = {
    message: "Invalid 'input[0].content': array too long. Expected an array with maximum length 0, but got an array with length 1 instead.",
  };
  const repaired = repairRejectedResponsesHistory(body, rejection);
  assert.equal(repaired.changes.length, 2, 'one repair round must fix every item, not just input[0]');
  assert.equal(Object.hasOwn(repaired.body.input[0], 'content'), false);
  assert.equal(Object.hasOwn(repaired.body.input[1], 'content'), false);
  assert.equal(repairRejectedResponsesHistory(repaired.body, rejection), null);
  // The same param with a non-length rejection (unknown parameter) is NOT this rule.
  assert.equal(repairRejectedResponsesHistory({ input: body.input }, { param: 'input[0].content', message: "Unknown parameter: 'input[0].content'." }), null);
  // A rejection that names no content field leaves reasoning untouched.
  assert.equal(repairRejectedResponsesHistory(body, { message: 'Account is suspended' }), null);
});

// The checked-in oracle is byte-identical to 30393d6e:src/model-history-converter.js.
const original = require('./helpers/legacy-model-history-converter');
const migrated = require('../src/native/binding').modelHistoryConverter;

function referencesIn(input, result) {
  const paths = new Map();
  function visit(value, path) {
    if (!value || typeof value !== 'object') return;
    if (paths.has(value)) return paths.get(value);
    paths.set(value, path);
    return Object.entries(value).map(([key, child]) => [key, visit(child, path + '.' + key)]);
  }
  visit(input, 'input');
  return visit(result, 'result');
}

test('all history operations preserve the baseline values, change order and shared object identities', t => {
  const records = [
    { type: 'message', id: 'msg_keep', content: [{ text: 'ok' }] },
    { type: 'message', id: 'foreign', status: 'done', content: [] },
    { type: 'function_call', id: 'foreign', arguments: { emoji: '😀', key: '\ud800' }, call_id: 'c1' },
    { type: 'function_call_output', id: 'o1', output: 'text', call_id: 'c1' },
    { type: 'custom_tool_call', id: 't1', input: 'a();' },
    { type: 'custom_tool_call_output', id: 't2', output: [{ type: 'image' }] },
    { type: 'item_reference', id: 'foreign' },
    { type: 'reasoning', id: 'r', summary: [] },
    { type: 'reasoning', id: 'r', content: [{ text: 'keep' }], encrypted_content: 'opaque' },
    { type: 'reasoning', id: 'r', status: 'completed' },
    { type: 'web_search_call', action: { type: 'search', query: 'a' } },
    { type: 'web_search_call', action: { type: 'search', queries: [] } },
    { type: 'future_item', id: 'r', data: { untouched: true } }, null, 2,
  ];
  const errors = [
    {}, { param: 'input[0].id', message: 'Invalid id prefix' },
    { param: 'input[0].status', message: 'Invalid value', code: 'invalid_value' },
    { message: "Unsupported parameter: 'input[1].internal_chat_message_metadata_passthrough'" },
    { message: "Invalid 'input[0].content': array too long" }, { param: 'input[1].content', code: 'ARRAY_ABOVE_MAX_LENGTH' },
    { message: 'Encrypted content abc could not be verified' }, { message: 'Item with id "r" not found' },
    { message: "Unknown parameter: 'tools[0].cache_control'" },
  ];
  let count = 0;
  for (let i = 0; i < records.length; i++) {
    for (let j = 0; j < records.length; j++) {
      const body = { input: [records[i], records[j], records[(i + j) % records.length]],
        tools: [{ type: 'function', cache_control: true }], previous_response_id: i % 2 ? 'response' : '' };
      const calls = [
        ['preprocessResponsesHistory'], ['stripReasoningContent'], ['stripUnverifiableEncryptedContent'],
        ['fillWebSearchQueries'], ['stripUnresolvedItemReferences', ['r', '', false]],
        ['normalizeResponsesHistory'], ['normalizeResponsesHistory', { omitReasoningContent: true }],
        ...errors.map(error => ['repairRejectedResponsesHistory', error]),
      ];
      for (const [operation, ...args] of calls) {
        const expected = original[operation](body, ...args);
        const actual = migrated[operation](body, ...args);
        assert.deepEqual(actual, expected);
        assert.deepEqual(referencesIn(body, actual), referencesIn(body, expected));
        count++;
      }
    }
  }
  t.diagnostic(`${count} history operation comparisons matched`);
});

test('history conversion salts a colliding ID and preserves sparse inputs and Array species', () => {
  class Items extends Array {}
  const first = { type: 'message', id: '外部\udfff', content: [] };
  const candidate = original.preprocessResponsesHistory({ input: [first] }).body.input[0].id;
  const input = new Items(first, { type: 'message', id: candidate }, null, { type: 'item_reference', id: first.id });
  delete input[2];
  const body = { input };
  const expected = original.preprocessResponsesHistory(body);
  const actual = migrated.preprocessResponsesHistory(body);
  assert.deepEqual(actual, expected);
  assert.ok(actual.body.input instanceof Items);
  assert.equal(2 in actual.body.input, false);
  assert.notEqual(actual.body.input[0].id, candidate);
  assert.equal(actual.body.input[3].id, actual.body.input[0].id);
});

test('history conversion preserves getter and proxy order, including failures during shallow copying', t => {
  const failure = new Error('fixture getter');
  const cases = [
    ['preprocessResponsesHistory', { type: 'function_call', id: 'foreign', arguments: { x: 1 } }],
    ['stripReasoningContent', { type: 'reasoning', content: ['x'] }],
    ['stripUnverifiableEncryptedContent', { type: 'reasoning', encrypted_content: 'x' }],
    ['fillWebSearchQueries', { type: 'web_search_call', action: { type: 'search', query: 'x' } }],
    ['stripUnresolvedItemReferences', { type: 'reasoning', id: 'r', summary: ['s'] }, ['r']],
    ['normalizeResponsesHistory', { type: 'message', id: 'old', content: [] }],
    ['repairRejectedResponsesHistory', { type: 'message', status: 's' }, { message: "Unsupported parameter 'input[0].status'" }],
  ];
  let count = 0;
  for (const [op, record, arg] of cases) {
    function run(api, failAt) {
      const log = [];
      function watch(value, label) {
        if (!value || typeof value !== 'object') return value;
        const note = (...event) => {
          log.push([label, ...event]);
          if (log.length === failAt) throw failure;
        };
        return new Proxy(value, {
          get(target, key, receiver) { note('get', String(key)); return Reflect.get(target, key, receiver); },
          ownKeys(target) { note('ownKeys'); return Reflect.ownKeys(target); },
          getOwnPropertyDescriptor(target, key) { note('descriptor', String(key)); return Reflect.getOwnPropertyDescriptor(target, key); },
        });
      }
      const item = { ...record };
      if (item.action) item.action = watch(item.action, 'action');
      if (item.arguments) item.arguments = watch(item.arguments, 'arguments');
      const body = watch({ input: [watch(item, 'item')] }, 'body');
      const invoke = () => api[op](body, arg);
      if (failAt) assert.throws(invoke, e => e === failure);
      else invoke();
      return log;
    }
    const baseline = run(original, 0);
    assert.deepEqual(run(migrated, 0), baseline);
    for (let n = 1; n <= baseline.length; n++) {
      assert.deepEqual(run(migrated, n), run(original, n));
      count++;
    }
  }
  t.diagnostic(`${count} getter and proxy failure positions matched`);
});

test('history JSON serialization propagates original toJSON failures and rejects cyclic or BigInt arguments', () => {
  const failure = Object.freeze({ cause: 'toJSON' });
  const circular = {}; circular.self = circular;
  for (const args of [{ toJSON() { throw failure; } }, circular, { n: 2n }]) {
    const body = { input: [{ type: 'function_call', arguments: args }] };
    let baseline;
    assert.throws(() => original.preprocessResponsesHistory(body), e => { baseline = e; return true; });
    assert.throws(() => migrated.preprocessResponsesHistory(body), e =>
      baseline === failure ? e === failure : e.constructor === baseline.constructor && e.message === baseline.message);
  }
});

test('normalize snapshots diagnostics even when a custom array retains its map callback', () => {
  for (const api of [original, migrated]) {
    let replay;
    class ReplayInput extends Array {
      map(f) { replay ??= f; return super.map(f); }
    }
    const item = { type: 'message', id: 'old', content: [] };
    const result = api.normalizeResponsesHistory({ input: new ReplayInput(item) });
    const before = structuredClone(result.changes);
    replay(item, 0);
    assert.deepEqual(result.changes, before);
  }
});

test('malformed iteration and non-callable copy methods reject with the original TypeError', () => {
  function sameThrow(invoke) {
    let expected;
    assert.throws(() => invoke(original), err => { expected = err; return err instanceof TypeError; });
    assert.throws(() => invoke(migrated), err => err instanceof TypeError && err.message === expected.message);
  }
  for (const iterator of [null, () => 1, () => ({ next: null }), () => ({ next: () => 2 })]) {
    const input = Object.assign([], { [Symbol.iterator]: iterator });
    sameThrow(api => api.preprocessResponsesHistory({ input }));
  }
  const input = Object.assign([{ type: 'message', status: true }], { slice: null });
  sameThrow(api => api.repairRejectedResponsesHistory({ input }, { param: 'input[0].status', message: 'Unknown parameter' }));
  const tools = Object.assign([{ type: 'function', strict: true }], { slice: null });
  sameThrow(api => api.repairRejectedResponsesHistory({ tools }, { param: 'tools[0].strict', message: 'Unsupported parameter' }));
});

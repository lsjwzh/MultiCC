'use strict';

// Isolated JSONL child for the persistent stream's send/wait/inject scenario.
const assert = require('node:assert/strict');
const readline = require('node:readline');
let rememberedWord;
let waiting = false;

function respond(prompt) {
  const remember = /^Remember the secret word is (\w+)\./.exec(prompt);
  if (remember) { rememberedWord = remember[1]; return 'OK'; }
  if (prompt.startsWith('What was the secret word?')) {
    assert.ok(rememberedWord, 'the earlier turn must have reached this process');
    return rememberedWord;
  }
  if (prompt.startsWith('I am fetching a number')) { waiting = true; return 'WAITING'; }
  const returned = /^\[API returned\] the number is (\d+)\./.exec(prompt);
  assert.ok(waiting && returned, 'an injected result must continue a waiting turn');
  waiting = false;
  return 'GOT ' + returned[1];
}

readline.createInterface({ input: process.stdin }).on('line', line => {
  const event = JSON.parse(line);
  assert.equal(event.type, 'user');
  const text = respond(event.message.content[0].text);
  console.log(JSON.stringify({ type: 'assistant', message: { content: [{ type: 'text', text }] } }));
  console.log(JSON.stringify({ type: 'result', subtype: 'success', result: text }));
});

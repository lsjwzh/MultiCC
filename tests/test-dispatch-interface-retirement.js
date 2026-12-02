'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { routePostTurn } = require('../src/native/binding').chatApi;

const ROOT = path.join(__dirname, '..');

test('legacy HTTP and assistant-marker dispatch implementations are removed', () => {
  assert.equal(fs.existsSync(path.join(ROOT, 'src/dispatch/markers.js')), false);
  assert.equal(fs.existsSync(path.join(ROOT, 'src/dispatch/legacy-commander-route.js')), false);
  assert.equal(fs.existsSync(path.join(ROOT, 'src/routes/dispatch-contract.js')), false);
  const server = fs.readFileSync(path.join(ROOT, 'server.js'), 'utf8');
  assert.doesNotMatch(server, /app\.post\(['"]\/api\/(?:v1\/)?sessions\/:id\/dispatch/);
});

test('marker-shaped assistant prose is inert for ordinary and Commander turns', () => {
  for (const sessionType of ['normal', 'commander']) {
    const routed = routePostTurn({
      turnId: `turn-${sessionType}`,
      sessionId: `session-${sessionType}`,
      sessionType,
      finalText: '<<route target="worker-1">do it</route>>\n<<dispatch target="worker-2">do it</dispatch>>',
    });
    assert.deepEqual(routed.effects, []);
  }
});

test('the only executable cross-session interface advertised to agents is MCP', () => {
  const prompt = require('../src/native/binding').agentResources.COMMANDER_ROUTER_PROMPT;
  const { tools } = JSON.parse(fs.readFileSync(path.join(ROOT, 'native/core/src/router_mcp_catalog.json'), 'utf8'));
  assert.match(prompt, /MCP/);
  assert.match(prompt, /dispatch_master/);
  assert.deepEqual(tools.find(tool => tool.name === 'dispatch_master').inputSchema.properties.mode.enum, ['sync', 'async']);
  assert.ok(tools.some(tool => tool.name === 'route_task'));
});

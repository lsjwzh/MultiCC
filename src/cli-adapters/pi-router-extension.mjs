// Pi has no native MCP support. Expose MultiCC's own stdio router as native
// extension tools; never change ~/.pi/agent or copy capability tokens to disk.
import nativeBinding from '../native/binding.js';
import { fileURLToPath } from 'node:url';

export function createRouterClient(command, script, options = undefined) {
  return nativeBinding.bindingIo.createPiRouterClient(command, script, options);
}

export default function multiccRouterExtension(pi) {
  pi.registerFlag('multicc-router-node', { description: 'MultiCC router Node executable', type: 'string' });
  pi.registerFlag('multicc-router-script', { description: 'MultiCC router script', type: 'string' });
  let client;
  pi.on('session_start', async () => {
    client?.close();
    if (!process.env.MULTICC_BASE_URL || !process.env.MULTICC_ROUTER_CAPABILITY) return;
    client = createRouterClient(pi.getFlag('multicc-router-node') || process.execPath,
      pi.getFlag('multicc-router-script') || fileURLToPath(new URL('../native/detached-client-entry.js', import.meta.url)));
    try {
      const listing = await client.initialize();
      for (const tool of listing.tools || []) {
        pi.registerTool({
          name: `mcp__multicc_router__${tool.name}`,
          label: tool.title || tool.name,
          description: tool.description || tool.name,
          parameters: tool.inputSchema || { type: 'object', properties: {} },
          async execute(_toolCallId, args, signal) {
            const result = await client.request('tools/call', { name: tool.name, arguments: args }, { signal });
            const content = (result.content || []).map(item => {
              if (item.type === 'text' || item.type === 'image') return item;
              return { type: 'text', text: item.resource?.text || item.uri || JSON.stringify(item) };
            });
            if (result.isError) throw new Error(content.filter(item => item.type === 'text').map(item => item.text).join('\n') || 'MultiCC tool failed');
            return { content, details: result.structuredContent || {} };
          },
        });
      }
    } catch (error) {
      client.close();
      throw error;
    }
  });
  pi.on('session_shutdown', () => { client?.close(); client = undefined; });
}

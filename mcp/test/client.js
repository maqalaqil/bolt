import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { StdioClientTransport } from '@modelcontextprotocol/sdk/client/stdio.js';
import { fileURLToPath } from 'node:url';

export async function connect(args = [], launch = false) {
  const client = new Client({ name: 'bolt-integration', version: '1.0' });
  await client.connect(new StdioClientTransport({
    command: launch ? process.env.BOLT_BIN : process.execPath,
    args: [launch ? 'mcp' : fileURLToPath(new URL('../server.js', import.meta.url)), ...args],
    env: { ...process.env }
  }));
  const call = async (name, code) => {
    const result = await client.callTool({ name, arguments: { code } });
    if (result.isError) throw new Error(result.content[0].text);
    return result.structuredContent.result;
  };
  return { client, execute: code => call('execute', code), search: code => call('search', code) };
}

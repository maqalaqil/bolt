// Only a user's explicit desktop action or CLI subcommand reaches this module.
// No MCP tool can install, grant permissions to or disconnect a client.
import { readFileSync, lstatSync, mkdirSync, writeFileSync, renameSync, rmSync } from 'node:fs';
import { randomUUID } from 'node:crypto';
import { dirname, join, isAbsolute } from 'node:path';
import { homedir } from 'node:os';
import { parse as toml } from 'smol-toml';
import { parse, modify, applyEdits } from 'jsonc-parser';

export function location(client, home = homedir(), env = process.env, platform = process.platform) {
  const config = platform === 'win32' ? env.APPDATA : platform === 'darwin'
    ? join(home, 'Library/Application Support') : env.XDG_CONFIG_HOME || join(home, '.config');
  switch (client) {
    case 'codex': return join(env.CODEX_HOME || join(home, '.codex'), 'config.toml');
    case 'cursor': return join(home, '.cursor', 'mcp.json');
    case 'claude': return join(config, 'Claude', 'claude_desktop_config.json');
    case 'vscode': return join(config, 'Code', 'User', 'mcp.json');
    default: throw new Error('Select codex, cursor, claude or vscode');
  }
}

function current(file) {
  try {
    const entry = lstatSync(file);
    if (!entry.isFile() || entry.nlink !== 1 || entry.size > 4 * 1024 * 1024) throw new Error('Unsafe client configuration');
    return readFileSync(file, 'utf8');
  } catch (error) {
    if (error.code === 'ENOENT') return null;
    throw error;
  }
}

function decode(text, codex) {
  if (codex) {
    try { return toml(text); } catch { throw new Error('Cannot parse the existing TOML file. No changes made.'); }
  }
  const errors = [];
  const obj = parse(text, errors, { allowTrailingComma: true });
  if (errors.length || !obj || Array.isArray(obj) || typeof obj !== 'object') {
    throw new Error('Cannot parse the existing JSON file. No changes made.');
  }
  return obj;
}

export function configure(client, enable, file = location(client), executable = process.execPath) {
  if (!isAbsolute(file) || !isAbsolute(executable)) throw new Error('Expected absolute client and server paths');
  const codex = client === 'codex';
  const key = codex ? 'mcp_servers' : client === 'vscode' ? 'servers' : 'mcpServers';
  const old = current(file);
  const text = old ?? (codex ? '' : '{}\n');
  const servers = decode(text, codex)[key];
  if (servers !== undefined && (!servers || typeof servers !== 'object' || Array.isArray(servers))) {
    throw new Error('Unexpected server configuration. No changes made.');
  }
  const entry = { command: executable, args: [] };
  if (client === 'vscode') entry.type = 'stdio';
  const block = '\n# Bolt MCP Code Mode\n[mcp_servers.bolt]\ncommand = ' + JSON.stringify(executable) + '\nargs = []\n';
  const exists = Object.hasOwn(servers ?? {}, 'bolt');
  if (exists && ((codex && !text.includes(block)) || JSON.stringify(servers.bolt) !== JSON.stringify(entry))) {
    throw new Error('This client already has a different Bolt entry. It was left unchanged.');
  }
  if (exists === enable) return enable ? 'Already connected.' : 'Already disconnected.';
  const next = codex ? (enable ? text + block : text.replace(block, ''))
    : applyEdits(text, modify(text, [key, 'bolt'], enable ? entry : undefined,
      { formattingOptions: { insertSpaces: true, tabSize: 2, eol: '\n' } }));
  const check = decode(next, codex)[key]?.bolt;
  if (enable ? check?.command !== executable : check !== undefined) throw new Error('Client configuration failed validation.');
  mkdirSync(dirname(file), { recursive: true, mode: 0o700 });
  const tmp = file + '.' + randomUUID();
  try {
    writeFileSync(tmp, next, { flag: 'wx', mode: 0o600 });
    if (current(file) !== old) throw new Error('Configuration changed during setup. Try again.');
    renameSync(tmp, file);
  } finally { rmSync(tmp, { force: true }); }
  return (enable ? 'Connected with read-only access.' : 'Disconnected.') + ' Restart the client to apply.';
}

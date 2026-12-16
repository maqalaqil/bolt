import { execFile } from 'node:child_process';
import { existsSync, readFileSync } from 'node:fs';
import { homedir } from 'node:os';
import { isSea } from 'node:sea';
import { setTimeout as delay } from 'node:timers/promises';
import { dirname, isAbsolute, join } from 'node:path';
import { parseArgs } from 'node:util';

const help = `bolt-mcp [--bolt /absolute/path/to/bolt] [--socket /absolute/bolt.sock]
         [--compose-file /absolute/compose.yaml] [--allow-sensitive]
         [--allow-write] [--allow-run]

bolt-mcp --remote PROFILE [--allow-run]    Remote Code Mode with a dedicated agent key
bolt-mcp --remote-gateway POLICY PRINCIPAL  Linux SSH forced command only
bolt-mcp --connect|--disconnect codex|cursor|claude|vscode

Serve Bolt Code Mode over MCP stdio. Read-only by default.
--allow-sensitive  Include logs and configuration that may contain secrets
--allow-write      Permit service stops and changes to stored resources
--allow-run        Permit running code in containers, including service starts
--socket           Also expose a trusted local bolt serve API (Linux)
--compose-file     Also expose one trusted Bolt Compose project (Linux)
On macOS use the managed Bolt Linux guest. On Windows finish Bolt Desktop setup first.`;

export function settings(args) {
  const options = Object.fromEntries(['remote', 'bolt', 'socket', 'compose-file'].map(k => [k, { type: 'string' }]));
  for (const key of ['help', 'allow-run', 'allow-write', 'allow-sensitive']) options[key] = { type: 'boolean' };
  const { values, tokens } = parseArgs({ args, options, tokens: true });
  const seen = new Set();
  for (const token of tokens) {
    if (seen.has(token.name)) throw new Error('Duplicate option --' + token.name);
    seen.add(token.name);
  }
  if (values.help) { console.log(help); process.exit(0); }
  for (const key of ['bolt', 'socket', 'compose-file']) {
    if (values[key] !== undefined && (!isAbsolute(values[key]) || process.platform !== 'linux')) {
      throw new Error('--' + key + ' requires an absolute Linux path');
    }
  }
  return values;
}

// No host shell. The guest shell, when requested, gets the script as one
// argument after the validated image tag. Never echo the full command on error.
function launch(file, args, signal, input) {
  signal.throwIfAborted();
  return new Promise((resolve, reject) => {
    const child = execFile(file, args, {
      // A WSL background process can keep its inherited Windows directory
      // locked after the command exits. Never pin the MCP client's workspace.
      cwd: process.platform === 'win32' ? dirname(file) : undefined,
      signal, timeout: 14000, killSignal: 'SIGKILL', maxBuffer: 512 * 1024, windowsHide: true
    }, (error, stdout, stderr) => {
      if (error && typeof error.code !== 'number') {
        reject(new Error('Bolt process failed: ' + (error.code || error.signal || 'cancelled')));
      } else {
        resolve({ exitCode: error?.code ?? 0, stdout, stderr });
      }
    });
    child.stdin.on('error', () => {}); // A failed spawn also closes the pipe.
    child.stdin.end(input);
  });
}

export function managedWsl(state, root) {
  if (state?.ready !== true || !/^Bolt-[0-9a-f]{24}$/.test(state.name) || !/^[0-9a-f]{64}$/.test(state.token)) {
    throw new Error('Finish Bolt Desktop setup before connecting');
  }
  const file = join(root, 'System32', 'wsl.exe');
  const prefix = ['--distribution', state.name, '--user', 'bolt', '--cd', '/home/bolt', '--exec'];
  return async (args, signal) => {
    const check = await launch(file, [...prefix, '/bin/cat', '/etc/bolt-runtime-id'], signal);
    if (check.exitCode || check.stdout.trim() !== state.token) throw new Error('Unexpected Bolt WSL guest identity');
    return launch(file, [...prefix, '/usr/bin/timeout', '-k', '2s', '12s', '/home/bolt/.bolt-desktop/bolt', ...args], signal);
  };
}

export function engine(options) {
  switch (process.platform) {
    case 'darwin': {
      const helper = isSea() ? join(dirname(process.execPath), 'BoltGuest') :
        [join(homedir(), 'Applications'), '/Applications']
          .map(dir => join(dir, 'Bolt.app/Contents/MacOS/BoltGuest')).find(existsSync);
      if (!helper) throw new Error('Install Bolt.app and start Bolt Linux');
      const store = join(homedir(), 'Library/Application Support/Bolt/Linux');
      const request = (args, signal) => launch(helper, ['request-stdin', store], signal, JSON.stringify(args));
      return async (args, signal) => {
        if (isSea() && !existsSync(join(store, 'control.sock'))) {
          // Bootstrap only the enclosing app. Never replay a mutating command.
          const app = dirname(dirname(dirname(helper)));
          if (!app.endsWith('.app')) throw new Error('Keep bolt-mcp inside Bolt.app');
          await launch('/usr/bin/open', ['-gj', app], signal);
          for (let n = 0; n < 45; n++) {
            await delay(200, undefined, { signal });
            if (existsSync(join(store, 'control.sock')) && !(await request(['--version'], signal)).exitCode) break;
          }
        }
        return request(args, signal);
      };
    }
    case 'win32': {
      const record = join(process.env.LOCALAPPDATA, 'Bolt/Runtime/runtime.json');
      return managedWsl(JSON.parse(readFileSync(record, 'utf8')), process.env.SystemRoot);
    }
    case 'linux':
      return (args, signal) => launch(options.bolt ?? (isSea() ? join(dirname(process.execPath), 'bolt') : 'bolt'), args, signal);
    default: throw new Error('Bolt supports Linux, macOS and Windows');
  }
}

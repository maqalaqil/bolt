import { createHash } from 'node:crypto';
import { readFileSync, statSync } from 'node:fs';
import { request } from 'node:http';
import { dirname, join } from 'node:path';
import { operations } from './catalog.js';
import { engine } from './engine.js';
import { http } from './socket.js';
import { digest, dispatch } from './remote-policy.js';

function usage(pid) {
  if (!Number.isSafeInteger(pid) || pid < 1) return {};
  try {
    const status = readFileSync('/proc/' + pid + '/status', 'utf8');
    const stat = readFileSync('/proc/' + pid + '/stat', 'utf8');
    const fields = stat.slice(stat.lastIndexOf(')') + 2).split(' ');
    return { rssKiB: Number(status.match(/^VmRSS:\s+(\d+)/m)?.[1]),
      threads: Number(status.match(/^Threads:\s+(\d+)/m)?.[1]),
      cpuTicks: Number(fields[11]) + Number(fields[12]) };
  } catch { return {}; } // The process may have exited since inspect.
}

async function terminal(socketPath, id, signal) {
  const { Id } = await http(socketPath, signal, 'POST', '/containers/' + id + '/exec', {
    Cmd: ['/bin/sh'], AttachStdin: true, AttachStdout: true, AttachStderr: true,
    Tty: true, ConsoleSize: [24, 100]
  });
  const data = JSON.stringify({ Tty: true });
  return new Promise((resolve, reject) => {
    const req = request({ socketPath, method: 'POST', agent: false,
      path: '/v1.44/exec/' + digest.parse(Id) + '/start',
      headers: { Connection: 'Upgrade', Upgrade: 'tcp', 'Content-Type': 'application/json',
        'Content-Length': Buffer.byteLength(data) } });
    req.setTimeout(10000, () => req.destroy(new Error('Exec timeout')));
    req.on('error', reject);
    req.on('response', res => { res.destroy(); reject(new Error('Exec unavailable')); });
    req.on('upgrade', (res, socket, head) => {
      if (res.statusCode !== 101) { socket.destroy(); reject(new Error('Exec refused')); return; }
      const timer = setTimeout(() => socket.destroy(), 900000);
      socket.setTimeout(0);
      socket.on('error', reject);
      socket.on('close', () => { clearTimeout(timer); process.stdin.unpipe(socket); process.stdin.pause(); resolve(); });
      process.stdin.on('end', () => socket.destroy());
      process.stdout.on('error', () => socket.destroy());
      if (head.length) process.stdout.write(head);
      socket.pipe(process.stdout, { end: false });
      process.stdin.pipe(socket);
    });
    req.end(data);
  });
}

// Pin the reviewed input for changes that otherwise point at a mutable tag
// or a mutable file. Full container IDs already identify retained records.
async function fingerprint(config, op, args) {
  if (op === 'deploy' || op === 'down') {
    const file = config.projects[args.project];
    const info = statSync(file);
    if (!info.isFile() || info.size > 1024 * 1024) throw new Error('Invalid project');
    return 'compose sha256:' + createHash('sha256').update(readFileSync(file)).digest('hex');
  }
  if (op === 'run' || op === 'tag') {
    process.env.BOLT_HOME = config.home;
    const images = await operations({}, engine({})).invoke('images.list', {}, AbortSignal.timeout(5000));
    const item = images.find(i => i.tag === args.image);
    if (!/^sha256:[0-9a-f]{64}$/.test(item?.digest)) throw new Error('Use a local image');
    return 'image ' + item.digest;
  }
  return null;
}

// No generic RPC mapping. Keep argv, socket paths, mounts, entrypoint and
// project files out of the caller's control. Never return raw inspect data.
export async function perform(config, op, args) {
  process.env.BOLT_HOME = config.home;
  if (args.project) process.chdir(dirname(config.projects[args.project]));
  const socket = join(config.home, 'run', 'bolt.sock');
  const options = { socket, 'allow-run': true, 'allow-sensitive': true, 'allow-write': true,
    'compose-file': args.project && config.projects[args.project] };
  const { invoke } = operations(options, engine(options));
  const signal = AbortSignal.timeout(15000);
  const call = (route, params = {}) => invoke(route, params, signal);
  switch (op) {
    case 'containers': {
      const [api, services] = await Promise.all([call('api.list'), call('containers.list')]);
      const result = services.map(({ name, id, image, status, pid, health }) =>
        ({ name, id, image, status, health, source: 'Service', ...usage(pid) }));
      for (const row of api) {
        const state = row.State === 'running' ? (await call('api.inspect', { id: row.Id })).State : {};
        result.push({ name: row.Names?.[0]?.replace(/^\//, '') || row.Id.slice(0, 12),
          id: row.Id, image: row.Image, status: row.State, health: state.Health?.Status,
          source: 'API', ...usage(state.Pid) });
      }
      return result;
    }
    case 'images': return call('images.list');
    case 'volumes': return call('api.volumes');
    case 'networks': return call('api.networks');
    case 'projects': return Object.keys(config.projects);
    case 'status': return call('compose.ps');
    case 'logs': {
      const { stdout, stderr, truncated } = await call('api.logs', { ...args, tail: 200 });
      return (truncated ? '[older output truncated]\n' : '') + (stdout + (stderr ? '\n' + stderr : '')).slice(-60000);
    }
    case 'serviceLogs': return (await call('containers.logs', args)).slice(-60000);
    case 'terminal':
      await call('api.inspect', args);
      return terminal(socket, args.id, signal);
    case 'run': {
      await call('api.info');
      const record = await http(socket, signal, 'POST', '/containers/create?name=' + args.name, {
        Image: args.image, Entrypoint: ['/bin/sh'], Cmd: ['-ec', args.script],
        HostConfig: { NetworkMode: 'none', ReadonlyRootfs: true }
      });
      await call('api.start', { id: digest.parse(record.Id) });
      return { id: record.Id };
    }
    case 'start': case 'restart': case 'stop': case 'remove': await call('api.' + op, args); break;
    case 'stopService': await call('containers.stop', args); break;
    case 'tag': await call('images.tag', args); break;
    case 'createVolume': await call('volumes.create', args); break;
    case 'removeVolume': await call('volumes.remove', args); break;
    case 'createNetwork': await call('api.networkCreate', args); break;
    case 'removeNetwork': await call('api.networkRemove', args); break;
    case 'deploy': await call('compose.up'); break;
    case 'down': await call('compose.down'); break;
    default: throw new Error('Unsupported operation');
  }
  return { completed: op };
}

export async function readInput() {
  const timer = setTimeout(() => process.stdin.destroy(new Error('Request timeout')), 10000);
  try {
    const chunks = [];
    let size = 0;
    for await (const chunk of process.stdin) {
      if ((size += chunk.length) > 65536) throw new Error('Request too large');
      chunks.push(chunk);
    }
    return JSON.parse(Buffer.concat(chunks).toString());
  } finally { clearTimeout(timer); }
}

export async function gateway(path, actor) {
  process.umask(0o077);
  const cmd = process.env.SSH_ORIGINAL_COMMAND ?? '';
  const shell = /^bolt-remote-shell-v1 ([a-zA-Z0-9_-]{1,48}) ([0-9a-f]{64}) ([0-9a-f]{64})$/.exec(cmd);
  if (process.platform !== 'linux' || !process.getuid() || !process.env.SSH_CONNECTION ||
      (!shell && cmd !== 'bolt-remote-v1')) throw new Error('Requires a restricted Linux SSH account');
  // Compose interpolates process variables. Keep SSH connection details,
  // client-supplied locale and project overrides out of the engine environment.
  for (const key of Object.keys(process.env)) {
    if (!['HOME', 'USER', 'LOGNAME'].includes(key)) delete process.env[key];
  }
  process.env.PATH = '/usr/local/bin:/usr/bin:/bin';
  process.env.LANG = 'C';
  try {
    const input = shell ? { environment: shell[1], session: shell[2], args: { id: shell[3] },
      client: 'desktop', op: 'terminal', confirmed: true } : await readInput();
    if (!shell && input.op === 'terminal') throw new Error();
    const response = await dispatch(path, actor, input, perform, Date.now(), fingerprint);
    if (!shell) console.log(JSON.stringify(response));
  } catch {
    if (shell) throw new Error('Terminal unavailable or permission denied');
    console.log(JSON.stringify({ error: true }));
  }
}

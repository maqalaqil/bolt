import { z } from 'zod';
import { socketOperations } from './socket.js';

export const name = z.string().regex(/^[a-zA-Z0-9][a-zA-Z0-9_.-]{0,127}$/);
export const image = z.string().regex(/^[a-zA-Z0-9[][a-zA-Z0-9_.:@/[\]-]{0,511}$/);
const service = { name, id: z.string().regex(/^[a-f0-9]{32}$/) };
const script = z.string().min(1).max(16384).refine(v => !v.includes('\0') && Buffer.byteLength(v) <= 16384);
const lines = text => text.trim().split(/\r?\n/).filter(Boolean);

export function operations(options, run, platform = process.platform) {
  const routes = new Map();
  const catalog = [];
  function add(path, permission, description, fields, handle) {
    const schema = z.strictObject(fields);
    const enabled = permission === 'read' || !!options['allow-' + permission];
    const { properties, required } = z.toJSONSchema(schema);
    catalog.push({ name: path, permission, enabled, description, properties, required: required ?? [] });
    routes.set(path, async (input, signal) => {
      if (!enabled) throw new Error(path + ' requires --allow-' + permission);
      const parsed = schema.safeParse(input);
      if (!parsed.success) throw new Error(path + ': ' + z.prettifyError(parsed.error));
      return handle(parsed.data, signal);
    });
  }
  function cli(path, grant, description, fields, argv, decode = text => text.trim()) {
    add(path, grant, description, fields, async (args, signal) => {
      const result = await run(argv(args), signal);
      if (decode === null) return result;
      if (result.exitCode && !(path === 'images.check' && result.exitCode === 1)) {
        throw new Error((result.stderr || result.stdout || 'Bolt exited ' + result.exitCode).slice(0, 1000));
      }
      return decode(result.stdout);
    });
  }
  cli('system.version', 'read', 'Engine version string', {}, () => ['--version']);
  cli('images.list', 'read', 'Local images as [{tag, digest}]', {}, () => ['images'],
    text => lines(text).map(row => {
      const [tag, digest] = row.trim().split(/\s+/);
      return { tag, digest };
    }));
  cli('images.inspect', 'sensitive', 'Image defaults and environment (JSON)', { image }, a => ['image', 'inspect', a.image], JSON.parse);
  cli('containers.list', 'read', 'Native services with name, id, image, status, ports and health', {},
    () => ['ps', '--json'], JSON.parse);
  cli('containers.logs', 'sensitive', 'Retained text for a native service. Use name and id from containers.list.',
    service, a => ['logs', '--id', a.id, a.name], text => text);
  cli('containers.stop', 'write', 'Stop that exact native service and discard logs and scratch files.',
    service, a => ['stop', '--id', a.id, a.name]);
  const job = { image, script, readOnly: z.boolean().default(true) };
  const command = (a, prefix) => ['run', ...prefix, '--network', 'none', ...(a.readOnly ? ['--read-only'] : []),
    ...(a.script === undefined ? [a.image] : ['--entrypoint', '/bin/sh', a.image, '-ec', a.script])];
  // `bolt run` would download a missing image. Pools only use local ones.
  const local = ['--pull', 'never'];
  cli('jobs.run', 'run', 'Offline container shell job. Returns {exitCode,stdout,stderr}. Mac combines output.',
    job, a => command(a, ['--rm', ...local]), null);
  cli('containers.start', 'run', 'Start a named offline service. Omit script for the image default. Returns its name.',
    { ...job, name, script: script.optional() }, a => command(a, ['-d', '--name', a.name, ...local]));

  if (platform !== 'darwin') {
    cli('images.check', 'read', 'Check local startup compatibility without a pull. Returns issue records.',
      { images: z.array(image).min(1).max(32) }, a => ['image', 'check', ...a.images], JSON.parse);
    cli('images.tag', 'write', 'Tag a materialized image', { image, target: image }, a => ['tag', a.image, a.target]);
    cli('images.clone', 'write', 'Create a local reference without copying layers',
      { image, target: image }, a => ['clone', a.image, a.target]);
    cli('images.snapshot', 'run', 'Persist the result of a successful offline shell job under a new tag',
      { image, target: image, script }, a => ['snapshot', a.image, a.target, '/bin/sh', '-ec', a.script], null);
    cli('jobs.pool', 'run', 'Run a bounded batch of offline shell jobs with shared output and aggregate exitCode',
      { ...job, runs: z.int().min(1).max(32), parallel: z.int().min(1).max(4).default(1) },
      a => ['pool', '--size', '4', '--parallel', String(a.parallel), '--runs', String(a.runs),
        ...command(a, []).slice(1)], null);
    cli('volumes.list', 'read', 'Local volume names', {}, () => ['volume', 'ls'], lines);
    cli('volumes.inspect', 'sensitive', 'Volume path and labels', { name }, a => ['volume', 'inspect', a.name], s => JSON.parse(s)[0]);
    cli('volumes.create', 'write', 'Create a named local volume', { name }, a => ['volume', 'create', a.name]);
    cli('volumes.remove', 'write', 'Remove an empty, unused volume', { name }, a => ['volume', 'rm', a.name]);
  }
  const project = options['compose-file'];
  if (project) {
    const compose = (...args) => ['compose', '-f', project, ...args];
    cli('compose.services', 'read', 'Configured service names', {}, () => compose('config', '--services'), lines);
    cli('compose.ps', 'read', 'Project status as text', {}, () => compose('ps'));
    cli('compose.logs', 'sensitive', 'Project log snapshot', { service: name.optional(), tail: z.int().min(1).max(500).default(50) },
      a => compose('logs', '--tail', String(a.tail), ...(a.service ? [a.service] : [])));
    cli('compose.up', 'run', 'Start the configured project detached, honoring its mounts and networking.', {}, () => compose('up', '-d'));
    cli('compose.down', 'write', 'Stop the configured project', {}, () => compose('down'));
  }
  if (options.socket) socketOperations(add, options.socket, { name, image });
  return {
    catalog,
    async invoke(path, args, signal) {
      signal.throwIfAborted();
      const route = routes.get(path);
      if (!route) throw new Error('Unknown Bolt operation');
      return route(args, signal);
    }
  };
}

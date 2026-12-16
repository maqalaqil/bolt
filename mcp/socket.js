import { request } from 'node:http';
import { z } from 'zod';

export function logs(body, headers) {
  const truncated = headers['x-bolt-logs-truncated'] === 'true';
  if (headers['content-type']?.includes('.raw-stream')) return { stdout: body.toString(), stderr: '', truncated };
  const output = [[], []];
  for (let at = 0; at < body.length;) {
    if (body.length - at < 8) throw new Error('Incomplete Bolt stream header');
    const stream = output[body[at] - 1];
    const end = at + 8 + body.readUInt32BE(at + 4);
    if (!stream || end > body.length) throw new Error('Invalid Bolt stream frame');
    stream.push(body.subarray(at + 8, end));
    at = end;
  }
  return { stdout: Buffer.concat(output[0]).toString(), stderr: Buffer.concat(output[1]).toString(), truncated };
}

export function http(socketPath, signal, method, path, body, decode) {
  signal.throwIfAborted();
  const data = body && JSON.stringify(body);
  return new Promise((resolve, reject) => {
    const req = request({
      socketPath, signal, method, path: '/v1.44' + path, agent: false,
      headers: data ? { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(data) } : {}
    }, res => {
      const chunks = [];
      let size = 0;
      res.on('error', reject);
      res.on('data', chunk => {
        size += chunk.length;
        if (size > 1024 * 1024) res.destroy(new Error('Socket response exceeds 1 MiB'));
        else chunks.push(chunk);
      });
      res.on('end', () => {
        try {
          const raw = Buffer.concat(chunks);
          if (res.statusCode >= 300 && res.statusCode !== 304) {
            throw new Error('Bolt HTTP ' + res.statusCode + ': ' + raw.toString().slice(0, 512));
          }
          if (decode) resolve(decode(raw, res.headers));
          else resolve(size ? JSON.parse(raw.toString()) : { status: res.statusCode });
        } catch (e) { reject(e); }
      });
    });
    req.on('error', reject);
    req.end(data);
  });
}

// Deliberately no generic request, arbitrary host paths or HostConfig input.
export function socketOperations(add, socket, { name, image }) {
  const id = { id: z.string().regex(/^[a-f0-9]{64}$/) };
  const cmd = z.array(z.string().max(8192).refine(v => !v.includes('\0'))).min(1).max(128);
  const item = a => '/containers/' + a.id;
  const timeout = z.int().min(0).max(10).default(10);
  const call = (key, grant, doc, fields, route) => add('api.' + key, grant, doc, fields, async (args, signal) => {
    const version = await http(socket, signal, 'GET', '/version');
    if (!version.BoltVersion || version.Platform?.Name !== 'Bolt') throw new Error('Expected a Bolt API socket');
    const send = (...params) => http(socket, signal, ...params);
    return route(args, send);
  });
  call('info', 'read', 'Bolt API server information', {}, (_, send) => send('GET', '/info'));
  call('events', 'sensitive', 'Recent API lifecycle events including labels, up to 256 records',
    { seconds: z.int().min(1).max(86400).default(300) }, (a, send) => {
      const now = Date.now() / 1000;
      return send('GET', '/events?since=' + (now - a.seconds).toFixed(3) + '&until=' + now.toFixed(3), null,
        raw => raw.toString().split('\n').filter(Boolean).map(line => JSON.parse(line)));
    });
  call('list', 'read', 'API containers, including exited records. Use the 64-character Id for api methods.',
    { all: z.boolean().default(true) }, async (a, send) => {
      const rows = await send('GET', '/containers/json?all=' + Number(a.all));
      return rows.map(({ Id, Names, Image, State, Status, Ports }) => ({ Id, Names, Image, State, Status, Ports }));
    });
  call('inspect', 'sensitive', 'Container configuration and state', id, (a, send) => send('GET', item(a) + '/json'));
  call('logs', 'sensitive', 'Retained {stdout,stderr,truncated} for an API container',
    { ...id, tail: z.int().min(1).max(1000).default(50) },
    (a, send) => send('GET', item(a) + '/logs?stdout=1&stderr=1&tail=' + a.tail, null, logs));
  call('create', 'run', 'Create an offline container record. Returns {Id,Warnings}. Start separately.',
    { image, name: name.optional(), cmd: cmd.optional(), readOnly: z.boolean().default(true) },
    (a, send) => send('POST', '/containers/create' + (a.name ? '?name=' + a.name : ''),
      { Image: a.image, Cmd: a.cmd, HostConfig: { NetworkMode: 'none', ReadonlyRootfs: a.readOnly } }));
  call('start', 'run', 'Start a created or exited API container with its saved settings', id,
    (a, send) => send('POST', item(a) + '/start'));
  call('wait', 'read', 'Wait for exit within the tool deadline. Returns {StatusCode}.', id,
    (a, send) => send('POST', item(a) + '/wait?condition=not-running'));
  for (const action of ['stop', 'restart']) {
    call(action, action === 'stop' ? 'write' : 'run', action + ' an API container. It gets timeout seconds (10 unless set) to exit, out of the 15 that one tool call has.',
      { ...id, timeout }, (a, send) => send('POST', item(a) + '/' + action + '?t=' + a.timeout));
  }
  call('rename', 'write', 'Rename an API container', { ...id, name },
    (a, send) => send('POST', item(a) + '/rename?name=' + a.name));
  call('remove', 'write', 'Remove one stopped API container and its scratch state', id,
    (a, send) => send('DELETE', item(a)));
  call('exec', 'run', 'Run argv in a running API container. Returns stdout, stderr and exitCode.',
    { ...id, cmd }, async (a, send) => {
      const { Id } = await send('POST', item(a) + '/exec', { Cmd: a.cmd, AttachStdout: true, AttachStderr: true });
      const key = '/exec/' + id.id.parse(Id);
      const output = await send('POST', key + '/start', {}, logs);
      const status = await send('GET', key + '/json');
      return { ...output, exitCode: status.ExitCode };
    });
  call('networks', 'read', 'Network names, drivers and IDs on this API server', {}, async (_, send) =>
    (await send('GET', '/networks')).map(({ Name, Id, Driver, Internal }) => ({ Name, Id, Driver, Internal })));
  call('networkInspect', 'sensitive', 'Inspect a network and its connected containers', { name },
    (a, send) => send('GET', '/networks/' + a.name));
  call('networkCreate', 'write', 'Create a private internal bridge', { name },
    (a, send) => send('POST', '/networks/create', { Name: a.name, Driver: 'bridge', Internal: true }));
  call('networkRemove', 'write', 'Remove an unused network', { name },
    (a, send) => send('DELETE', '/networks/' + a.name));
  call('images', 'read', 'Materialized API image IDs, tags and container counts', {}, async (_, send) =>
    (await send('GET', '/images/json')).map(({ Id, RepoTags, Containers }) => ({ Id, RepoTags, Containers })));
  call('volumes', 'read', 'API store volume names', {}, async (_, send) =>
    ((await send('GET', '/volumes')).Volumes ?? []).map(v => v.Name));
}

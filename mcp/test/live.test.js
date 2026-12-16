import assert from 'node:assert/strict';
import { test } from 'node:test';
import { spawn, execFileSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { once } from 'node:events';
import { setTimeout as delay } from 'node:timers/promises';
import { connect } from './client.js';

const bin = process.env.BOLT_BIN;
// PID 1 gets no default signal actions, so a plain sleep would use its whole time to stop.
const service = 'trap "exit 0" TERM; sleep 90 & wait';
const fixture = process.env.BOLT_TEST_ROOTFS;
test('bolt mcp controls real native, API and Compose workloads in a fresh Linux store', {
  skip: !(bin && fixture && process.platform === 'linux'), timeout: 60000
}, async t => {
  const dir = mkdtempSync(join(tmpdir(), 'bolt-mcp-'));
  const socket = join(dir, 'bolt.sock');
  const file = join(dir, 'compose.yaml');
  writeFileSync(file, 'services:\n  demo:\n    image: alpine:demo\n    command:\n      - sh\n      - -c\n      - \'echo ready; ' + service + '\'\n');
  process.env.BOLT_HOME = join(dir, 'store');
  const cli = (...args) => execFileSync(bin, args, { stdio: 'pipe' });
  cli('import', 'alpine:demo', fixture);
  const daemon = spawn(bin, ['serve', '--socket', socket], { stdio: ['ignore', 'ignore', 'inherit'] });
  t.after(async () => {
    for (const args of [['stop', 'mcpdemo'], ['compose', '-f', file, 'down']]) {
      try { cli(...args); } catch { /* Already stopped. */ }
    }
    if (daemon.exitCode === null && !daemon.signalCode) {
      const exited = once(daemon, 'exit');
      daemon.kill();
      await exited;
    }
    rmSync(dir, { recursive: true });
  });
  for (let n = 0; n < 100 && !existsSync(socket); n++) await delay(20);
  assert.ok(existsSync(socket));
  const { client, execute, search } = await connect(['--allow-sensitive', '--allow-run', '--allow-write',
    '--compose-file', file, '--socket', socket], true);
  t.after(() => client.close());
  assert.ok(await search('() => catalog.every(c => c.enabled)'));
  assert.match(await execute('async () => bolt.system.version()'), /^bolt /);
  assert.equal(await execute(`async () => {
    const image='alpine:demo';
    const [check]=await bolt.images.check({images:[image]});
    return check.tag === image && !!(await bolt.images.inspect({image})).Config;
  }`), true);
  assert.equal(await execute('async () => (await bolt.images.list())[0].tag'), 'alpine:demo');
  assert.equal(await execute('async () => (await bolt.jobs.run({image:"alpine:demo",script:"exit 17"})).exitCode'), 17);
  assert.equal(await execute('async () => (await bolt.jobs.pool({image:"alpine:demo",script:"echo hi",runs:2})).exitCode'), 0);
  assert.equal(await execute(`async () => {
    await bolt.images.clone({image:'alpine:demo',target:'clone'});
    await bolt.images.tag({image:'clone',target:'tagged'});
    const r = await bolt.images.snapshot({image:'tagged',target:'seeded',script:'echo hi > /tmp/value'});
    if (r.exitCode) throw Error(r.stderr);
    return (await bolt.jobs.run({image:'seeded',script:'cat /tmp/value'})).stdout.trim();
  }`), 'hi');
  assert.deepEqual(await execute(`async () => {
    await bolt.containers.start({name:'mcpdemo',image:'alpine:demo',script:'echo hello; ${service}'});
    const [{name,id}] = await bolt.containers.list();
    try {
      for (let i=0; i<10; i++) {
        const text=(await bolt.containers.logs({name,id})).trim();
        if (text) return [name,text];
      }
      throw Error('no output');
    }
    finally { await bolt.containers.stop({name,id}) }
  }`), ['mcpdemo', 'hello']);
  assert.deepEqual(await execute(`async () => {
    const v={name:'cache'};
    await bolt.volumes.create(v);
    const names = await bolt.volumes.list();
    if (!(await bolt.volumes.inspect(v))) throw Error("missing volume");
    await bolt.volumes.remove(v);
    return names;
  }`), ['cache']);
  assert.deepEqual(await execute(`async () => {
    const a=bolt.api;
    const {Id:id}=await a.create({image:"alpine:demo",cmd:["sh","-c",${JSON.stringify('echo ready; ' + service)}]});
    await a.start({id});
    if (!(await a.inspect({id})).State.Running) throw Error("job failed to start");
    const result=await a.exec({id,cmd:["echo","working"]});
    await a.restart({id});
    await a.stop({id});
    const output=await a.logs({id});
    await a.rename({id,name:"finished"});
    await a.remove({id});
    return [result.stdout.trim(),result.exitCode,output.stdout.includes('ready'),(await a.list()).length];
  }`), ['working', 0, true, 0]);
  assert.equal(await execute(`async () => {
    const a=bolt.api;
    const {Id:id}=await a.create({image:"alpine:demo",cmd:["sh","-c","exit 7"]});
    await a.start({id});
    const result=await a.wait({id});
    await a.remove({id});
    return result.StatusCode;
  }`), 7);
  assert.equal(await execute(`async () => {
    const a=bolt.api, net={name:'mcptest'};
    await a.networkCreate(net);
    try {
      return (await a.networkInspect(net)).Internal && (await a.networks()).some(n=>n.Name===net.name)
        && (await a.images()).length > 0 && (await a.events()).length > 0
        && Array.isArray(await a.volumes()) && !!(await a.info()).ServerVersion;
    } finally { await a.networkRemove(net) }
  }`), true);
  assert.deepEqual(await execute('async () => bolt.compose.services()'), ['demo']);
  assert.match(await execute(`async () => {
    await bolt.compose.up();
    try {
      const ps=await bolt.compose.ps();
      await bolt.compose.logs({service:'demo'});
      return ps;
    }
    finally { await bolt.compose.down() }
  }`), /demo/);
});

test('packaged gateway enforces host roles and executes one independently reviewed agent job', {
  skip: !(bin && fixture && process.platform === 'linux'), timeout: 60000
}, async t => {
  const dir = mkdtempSync(join(tmpdir(), 'bolt-remote-'));
  const home = join(dir, 'store');
  const socket = join(home, 'run', 'bolt.sock');
  const policy = join(dir, 'policy.json');
  const env = { ...process.env, BOLT_HOME: home };
  mkdirSync(join(home, 'run'), { mode: 0o700, recursive: true });
  const project = join(dir, 'compose.yaml');
  writeFileSync(project, 'name: remote-check\nservices:\n  demo:\n    image: demo\n    command:\n      - sh\n      - -c\n      - \'' + service + '\'\n');
  writeFileSync(policy, JSON.stringify({ version: 1, environment: 'test', home, projects: { web: project }, members: {
    reader: {}, ops: { role: 'operator' }, admin: { role: 'admin', logs: true }, robot: { role: 'agent', jobImages: ['demo'] }
  } }), { mode: 0o600 });
  execFileSync(bin, ['import', 'demo', fixture], { env, stdio: 'pipe' });
  const daemon = spawn(bin, ['serve','--socket',socket], { env, stdio: 'ignore' });
  t.after(async () => {
    if (daemon.exitCode === null && !daemon.signalCode) {
      const exited = once(daemon, 'exit');
      daemon.kill();
      await exited;
    }
    rmSync(dir, { recursive: true });
  });
  for (let n = 0; n < 100 && !existsSync(socket); n++) await delay(20);
  assert.ok(existsSync(socket));
  function call(actor, op, args = {}, session) {
    // Reproduce the two environment fields provided by the forced SSH command.
    const input = JSON.stringify({ environment: 'test', client: actor === 'robot' ? 'agent' : 'desktop',
      op, args, session, confirmed: !!session });
    return JSON.parse(execFileSync(bin, ['mcp','--remote-gateway',policy,actor], {
      env: { ...env, SSH_CONNECTION: '127.0.0.1 12345 127.0.0.1 22', SSH_ORIGINAL_COMMAND: 'bolt-remote-v1' },
      input, timeout: 10000
    }));
  }
  const reader = call('reader','containers');
  assert.equal(reader.role, 'viewer');
  assert.deepEqual(call('reader','createVolume',{ name: 'denied' },reader.session), { error: true });
  const robot = call('robot','containers');
  const admin = call('admin','containers');
  const job = { name: 'reviewed', image: 'demo', script: 'echo remote-ok' };
  const request = call('robot','run',job,robot.session).data.pending;
  assert.deepEqual(call('admin','containers').data, []);
  const review = call('admin','approvals').data[0];
  assert.equal(review.request, request);
  assert.deepEqual(review.args, job);
  assert.match(review.fingerprint, /^image sha256:/);
  assert.equal(call('admin','approve',{ request },admin.session).data.executed, request);
  assert.deepEqual(call('admin','approve',{ request },admin.session), { error: true });
  const [row] = call('admin','containers').data;
  assert.equal(row.name, 'reviewed');
  assert.match(call('admin','logs',{ id: row.id }).data, /remote-ok/);
  const ops = call('ops','projects');
  assert.deepEqual(ops.data, ['web']);
  function projectChange(op) {
    const pending = call('ops',op,{ project: 'web' },ops.session).data.pending;
    assert.equal(call('admin','approve',{ request: pending },admin.session).data.executed, pending);
  }
  projectChange('deploy');
  try {
    assert.match(call('reader','status',{ project: 'web' }).data, /demo/);
  } finally {
    projectChange('down');
  }
});

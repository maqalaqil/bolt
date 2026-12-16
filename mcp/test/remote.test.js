import assert from 'node:assert/strict';
import { test } from 'node:test';
import { chmodSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { desktop, plainTerminal, loadProfile, profileSchema, remoteOperations, sshOptions } from '../remote-client.js';
import { dispatch } from '../remote-policy.js';
import { panel } from '../remote-panel.js';

const profile = { name: 'work', host: 'staging.example.org', port: 22, user: 'bolt', key: 'work_key', environment: 'lab' };
const id = 'a'.repeat(64);
function fixture(t, overrides = {}) {
  const dir = mkdtempSync(join(tmpdir(), 'remote-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const file = join(dir, 'policy.json');
  const config = { version: 1, environment: 'lab', home: '/srv/bolt', projects: { web: '/srv/web.yaml' },
    members: { alice: { role: 'admin', terminal: true }, bob: { role: 'admin' }, reader: {},
      ops: { role: 'operator', logs: true }, robot: { role: 'agent', jobImages: ['demo'] } }, ...overrides };
  const save = () => writeFileSync(file, JSON.stringify(config), { mode: 0o600 });
  save();
  const calls = [];
  let identity = null;
  const perform = async (_, op, args) => { calls.push({ op, args }); return []; };
  const call = (actor, op, args = {}, session, extra = {}, now) => dispatch(file, actor, {
    client: actor === 'robot' ? 'agent' : 'desktop', environment: 'lab', op, args, session, confirmed: !!session, ...extra
  }, perform, now, async () => identity);
  const connect = async actor => (await call(actor, 'containers')).session;
  return { call, connect, calls, save, config, file, update: revision => { identity = revision; }, audit: () => readFileSync(join(dir,'audit.jsonl'), 'utf8') };
}

test('OpenSSH requires a verified host and a fixed public-key identity, without user config or forwarding', () => {
  const { args } = sshOptions(profile, 'bolt-remote-v1');
  for (const arg of ['StrictHostKeyChecking=yes', 'UpdateHostKeys=no', 'BatchMode=yes', 'IdentitiesOnly=yes',
    'PreferredAuthentications=publickey','ForwardAgent=no','ClearAllForwardings=yes','ControlPath=none']) assert.ok(args.includes(arg));
  assert.deepEqual(args.slice(0, 3), ['-F','none','-T']);
  assert.deepEqual(args.slice(-3), ['--','bolt@staging.example.org','bolt-remote-v1']);
  for (const fields of [{ host: '-x' }, { user: 'root@elsewhere' }, { key: '../id' }, { key: 'x%h' },
    { key: 'NUL' }, { name: '..' }, { env: 'prod' }, { host: 'host\nother' }, { port: 0 }])
    assert.equal(profileSchema.safeParse({ ...profile, ...fields }).success, false);
});

test('local profiles never overwrite, connect implicitly or enable local operations in remote Code Mode', async t => {
  const dir = mkdtempSync(join(tmpdir(), 'remote-home-'));
  const before = process.env.HOME;
  process.env.HOME = dir;
  t.after(() => { process.env.HOME = before; rmSync(dir, { recursive: true, force: true }); });
  assert.deepEqual(await desktop({ op: 'save', args: profile }), { profiles: ['work'] });
  await assert.rejects(desktop({ op: 'save', args: profile }), /EEXIST/);
  assert.deepEqual(loadProfile('work'), profile);
  const { invoke, catalog } = remoteOperations({ remote: 'work' });
  assert.ok(catalog.every(x => x.name.startsWith('remote.')));
  for (const path of ['remote.approve','api.exec','remote.run','jobs.run','remote.logs'])
    await assert.rejects(invoke(path, {}), /disabled/);
  for (const opt of ['allow-write','allow-sensitive','socket','bolt','compose-file'])
    assert.throws(() => remoteOperations({ remote: 'work', [opt]: true }));
  await assert.rejects(desktop({ op: 'stop', args: { id }, profile: 'work', confirmed: true, session: id }), /Reconnect/);
  assert.deepEqual(await desktop({ op: 'forget', profile: 'work', confirmed: true }), { profiles: [] });
});

test('default viewers cannot change roles, pass unexpected arguments or see sensitive data', async t => {
  const f = fixture(t);
  const result = await f.call('reader', 'containers');
  assert.equal(result.production, true);
  assert.equal(result.role, 'viewer');
  for (const op of ['start','logs','approve','terminal','audit','approvals','run','constructor','__proto__'])
    await assert.rejects(f.call('reader', op, { id }, result.session));
  for (const extra of [{ client: 'agent' }, { actor: 'alice' }, { environment: 'other' }, { role: 'admin' }])
    await assert.rejects(f.call('reader','containers',{},undefined,extra));
  await assert.rejects(f.call('unknown','containers'));
  await assert.rejects(f.call('constructor','containers'));
  await assert.rejects(f.call('reader','status',{ project: 'other' }));
  await assert.rejects(f.call('reader','containers',{ socket: '/private' }));
  assert.equal(f.calls.length, 1);
  assert.match(f.audit(), /denied/);
  chmodSync(f.file, 0o644);
  await assert.rejects(f.call('reader','containers'), /owner-only/);
});

test('writes require a matching session and confirmation, terminal and logs are separately granted', async t => {
  const f = fixture(t, { production: false });
  const admin = await f.connect('alice'), ops = await f.connect('ops');
  await assert.rejects(f.call('ops','restart',{ id }));
  await assert.rejects(f.call('ops','restart',{ id }, admin));
  await assert.rejects(f.call('ops','restart',{ id }, ops, { confirmed: false }));
  await assert.rejects(f.call('ops','restart',{ id: '123' }, ops));
  await assert.rejects(f.call('ops','terminal',{ id }, ops));
  await assert.rejects(f.call('alice','logs',{ id }, admin));
  await f.call('ops','logs',{ id }, ops);
  await f.call('alice','terminal',{ id }, admin);
  await f.call('ops','restart',{ id }, ops);
  assert.deepEqual(f.calls.slice(-3).map(c => c.op), ['logs','terminal','restart']);
  f.config.production = true;
  f.save();
  await assert.rejects(f.call('ops','restart',{ id }, ops));
  await assert.rejects(f.call('alice','terminal',{ id }, await f.connect('alice')));
});

test('production requires independent review, exact arguments and single execution under concurrent approval', async t => {
  const f = fixture(t);
  const a = await f.connect('alice'), b = await f.connect('bob');
  const { data } = await f.call('alice','deploy',{ project: 'web' }, a);
  const args = { request: data.pending };
  assert.equal(f.calls.length, 2);
  await assert.rejects(f.call('alice','approve',args,a));
  await assert.rejects(f.call('bob','approve',{ ...args, project: 'web' },b));
  const pending = await f.call('bob','approvals',{},b);
  assert.deepEqual(pending.data[0].args, { project: 'web' });
  const results = await Promise.allSettled([f.call('bob','approve',args,b), f.call('bob','approve',args,b)]);
  assert.equal(results.filter(x => x.status === 'fulfilled').length, 1);
  assert.deepEqual(f.calls.slice(2), [{ op: 'deploy', args: { project: 'web' } }]);
  assert.match(f.audit(), /"requester":"alice"/);
  assert.deepEqual((await f.call('bob','approvals',{},b)).data, []);
});

test('agent images are restricted and all jobs require review even in development', async t => {
  const f = fixture(t, { production: false });
  const a = await f.connect('alice'), r = await f.connect('robot');
  const job = { image: 'demo', name: 'test', script: 'echo secret-value' };
  await assert.rejects(f.call('robot','containers',{},r,{ client: 'desktop' }));
  await assert.rejects(f.call('robot','run',{ ...job, image: 'other' },r));
  await assert.rejects(f.call('robot','run',{ ...job, mount: '/' },r));
  await assert.rejects(f.call('robot','stop',{ id },r));
  const submit = async () => ({ request: (await f.call('robot','run',job,r)).data.pending });
  const rejected = await submit();
  await f.call('alice','reject',rejected,a);
  await assert.rejects(f.call('alice','approve',rejected,a));
  const expired = await submit();
  await assert.rejects(f.call('alice','approve',expired,a,{},Date.now() + 601000));
  f.update('image A');
  const changed = await submit();
  f.update('image B');
  await assert.rejects(f.call('alice','approve',changed,a));
  await f.call('alice','reject',changed,a);
  const stale = await submit();
  f.config.members.robot.jobImages = [];
  f.save();
  await assert.rejects(f.call('alice','approve',stale,await f.connect('alice')));
  assert.ok(!f.calls.some(c => c.op === 'run'));
  assert.doesNotMatch(f.audit(), /secret-value/);
});

test('one member cannot fill the approval queue', async t => {
  const f = fixture(t);
  const r = await f.connect('robot'), ops = await f.connect('ops'), a = await f.connect('alice');
  const submit = () => f.call('robot','run',{ image: 'demo', name: 'test', script: 'true' },r);
  const first = (await submit()).data.pending;
  for (let i = 1; i < 8; i++) await submit();
  await assert.rejects(submit());
  assert.ok((await f.call('ops','stop',{ id },ops)).data.pending);
  await f.call('alice','reject',{ request: first },a);
  await submit();
});

test('the local presenter derives permitted actions and renders review text unambiguously', () => {
  const result = { role: 'admin', actor: 'alice', production: true, session: id, environment: 'lab',
    rights: ['approvals','approve','reject'], data: [{ actor: 'bob', op: 'run', args: { script: 'echo \u202e' },
      request: 'req', expires: 'soon', actions: [{ op: 'terminal' }] }] };
  const row = panel(profile, 'approvals', result).rows[0];
  assert.match(row.detail, /\\u202e/);
  assert.deepEqual(row.actions.map(x => x.op), ['approve','reject']);
  assert.ok(row.actions.every(x => x.confirm));
  result.actor = 'bob';
  assert.equal(panel(profile, 'approvals', result).rows[0].actions.length, 0);
});

test('terminal displays plain output across split SSH control and UTF-8 sequences', async () => {
  const stream = plainTerminal();
  for (const byte of Buffer.from('/ # \x1b[6necho ✓\r\n\x1b[32m✓\x1b[0m\n')) stream.write(Buffer.from([byte]));
  stream.end();
  let text = '';
  for await (const chunk of stream) text += chunk.toString();
  assert.equal(text, '/ # echo ✓\r\n✓\n');
});

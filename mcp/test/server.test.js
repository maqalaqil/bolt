import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdirSync, mkdtempSync, realpathSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { connect } from './client.js';
import { operations } from '../catalog.js';
import { evaluate } from '../sandbox.js';
import { managedWsl, settings } from '../engine.js';
import { logs } from '../socket.js';

const signal = new AbortController().signal;
const sandbox = (code, opts = {}) => evaluate({ code, search: true, catalog: [], signal, ...opts });

test('official client sees only Code Mode, including restricted discovery', async t => {
  const { client, execute, search } = await connect();
  t.after(() => client.close());
  const { tools } = await client.listTools();
  assert.deepEqual(tools.map(t => t.name), ['search', 'execute']);
  assert.ok(tools.every(t => t.annotations.readOnlyHint));
  const stop = await search('() => catalog.find(op => op.name === "containers.stop")');
  assert.equal(stop.enabled, false);
  assert.deepEqual(stop.required.sort(), ['id', 'name']);
  assert.equal(await search('() => typeof bolt'), 'undefined');
  assert.deepEqual(await execute('async () => [typeof process, typeof require, typeof fetch, typeof catalog, typeof global, typeof WebAssembly]'), Array(6).fill('undefined'));
  await assert.rejects(execute('async () => bolt.jobs.run({})'), /allow-run/);
  assert.equal(await execute('() => typeof __call'), 'undefined');
  await assert.rejects(execute('async () => bolt.containers.logs({})'), /allow-sensitive/);
  await assert.rejects(execute('() => {'), /unexpected|expecting|invalid|syntax/i);
  await assert.rejects(execute('() => "x".repeat(65537)'), /64 KiB/);
  assert.equal(await execute('() => globalThis.marker = 123'), 123);
  assert.equal(await execute('() => typeof marker'), 'undefined');
  assert.equal(await execute('async () => (await Promise.resolve([1, 2])).reduce((a,b) => a+b)'), 3);
});

test('deadlines, pending promises, cancellation and bounded calls', async () => {
  await assert.rejects(sandbox('() => { for (;;) {} }', { timeout: 300 }), /deadline|interrupted/i);
  await assert.rejects(sandbox('async () => new Promise(() => {})'));
  const controller = new AbortController();
  const pending = sandbox('() => { for (;;) {} }', { signal: controller.signal });
  controller.abort();
  await assert.rejects(pending, /Cancelled/);
  let calls = 0;
  await assert.rejects(sandbox('async () => { for(let n=0; n<33; n++) await bolt.system.version() }', {
    search: false, catalog: [{ name: 'system.version' }], invoke: async () => ++calls
  }), /limit/);
  assert.equal(calls, 32);
});

test('host validates permissions, identities, paths, flags and arguments before dispatch', async () => {
  const calls = [];
  const run = async args => { calls.push(args); return { exitCode: 0, stdout: '', stderr: '' }; };
  const { invoke } = operations({ 'allow-run': true }, run, 'linux');
  await assert.rejects(invoke('constructor', {}, signal), /Unknown/);
  await assert.rejects(invoke('containers.stop', {}, signal), /allow-write/);
  for (const image of ['--help', '../x', 'x\n', '/etc/passwd']) {
    await assert.rejects(invoke('jobs.run', { image, script: 'true' }, signal));
  }
  await assert.rejects(invoke('jobs.run', { image: 'abc', script: 'true', bind: '/tmp' }, signal));
  await assert.rejects(operations({ 'allow-write': true }, run).invoke('containers.stop', {name: 'svc'}, signal));
  assert.deepEqual(calls, []);
  await invoke('jobs.run', { image: 'abc', script: 'echo "$HOME"' }, signal);
  assert.deepEqual(calls[0], ['run', '--rm', '--network', 'none', '--read-only', '--entrypoint', '/bin/sh', 'abc', '-ec', 'echo "$HOME"']);
  assert.throws(() => settings(['--socket', 'relative.sock']));
  assert.throws(() => settings(['--unrestricted']));
  assert.throws(() => settings(['--bolt', '/trusted', '--bolt', '/replacement']), /Duplicate/);
  assert.throws(() => managedWsl({ name: 'Ubuntu', ready: true, token: 'a'.repeat(64) }, 'C:/Windows'));
  assert.ok(!operations({}, run, 'darwin').catalog.some(x => x.name.startsWith('volumes.')));
});

test('WSL never keeps the client folder open', { skip: process.platform === 'win32' }, async t => {
  const root = realpathSync(mkdtempSync(join(tmpdir(), 'bolt-wsl-')));
  t.after(() => rmSync(root, { recursive: true }));
  const system = join(root, 'System32');
  const token = 'a'.repeat(64);
  mkdirSync(system);
  // Stand in for wsl.exe: answer the identity check, then report the folder.
  writeFileSync(join(system, 'wsl.exe'),
    `#!/bin/sh\ncase "$*" in *bolt-runtime-id) echo ${token} ;; *) pwd ;; esac\n`, { mode: 0o700 });
  const run = managedWsl({ name: 'Bolt-' + 'b'.repeat(24), ready: true, token }, root);
  assert.equal((await run(['--version'], signal)).stdout.trim(), system);
});

test('Docker log frames preserve split UTF-8, stream identity and truncation', () => {
  const frame = (stream, data) => Buffer.from([stream, 0, 0, 0, 0, 0, 0, data.length, ...data]);
  const bytes = Buffer.concat([frame(1, [195]), frame(2, [98]), frame(1, [169])]);
  assert.deepEqual(logs(bytes, { 'x-bolt-logs-truncated': 'true' }), { stdout: 'é', stderr: 'b', truncated: true });
  assert.throws(() => logs(bytes.subarray(0, -1), {}));
});

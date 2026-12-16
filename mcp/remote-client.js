import { execFile, spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { lstatSync, mkdirSync, readFileSync, readdirSync, unlinkSync, writeFileSync } from 'node:fs';
import { homedir } from 'node:os';
import { join } from 'node:path';
import { Transform } from 'node:stream';
import { StringDecoder } from 'node:string_decoder';
import { stripVTControlCharacters } from 'node:util';
import { z } from 'zod';
import { changes, digest, label, privatePath, reads, schemas } from './remote-policy.js';
import { panel } from './remote-panel.js';

const filename = z.string().regex(/^[a-zA-Z0-9_][a-zA-Z0-9_.-]{0,126}$/)
  .refine(s => !s.endsWith('.') && !/^(con|aux|prn|nul|com\d|lpt\d)(\.|$)/i.test(s));
export const profileSchema = z.strictObject({
  name: label.pipe(filename), environment: label,
  host: z.string().regex(/^[a-zA-Z0-9][a-zA-Z0-9.-]{0,252}$/),
  user: z.string().regex(/^[a-z_][a-z0-9_-]{0,31}$/),
  key: filename, port: z.coerce.number().int().min(1).max(65535)
});
const win = process.platform === 'win32';
function directory() {
  const dir = join(homedir(), '.bolt', 'remote');
  mkdirSync(dir, { recursive: true, mode: 0o700 });
  if (!win) privatePath(dir, true);
  return dir;
}
const file = name => join(directory(), label.pipe(filename).parse(name) + '.json');
export function loadProfile(name) {
  const path = file(name);
  if (!win) privatePath(path, false);
  const p = profileSchema.parse(JSON.parse(readFileSync(path, 'utf8')));
  if (p.name !== name) throw new Error('Profile mismatch');
  return p;
}
export function sshOptions(profile, command) {
  const p = profileSchema.parse(profile);
  const program = win ? join(process.env.SystemRoot, 'System32', 'OpenSSH', 'ssh.exe') : '/usr/bin/ssh';
  const key = join(homedir(), '.ssh', p.key);
  const args = ['-F','none','-T','-o','BatchMode=yes','-o','ConnectTimeout=6',
    '-o','UserKnownHostsFile="' + join(homedir(), '.ssh', 'known_hosts').replaceAll(String.fromCharCode(92), '/') + '"',
    '-o','StrictHostKeyChecking=yes','-o','UpdateHostKeys=no','-o','IdentitiesOnly=yes',
    '-o','ForwardAgent=no','-o','ClearAllForwardings=yes','-o','ControlMaster=no',
    '-o','ControlPath=none','-o','PreferredAuthentications=publickey','-o','PermitLocalCommand=no',
    '-o','ServerAliveInterval=10','-o','ServerAliveCountMax=2',
    '-i',key,'-p',String(p.port),'--',p.user + '@' + p.host,command];
  return { program, args, key };
}
const binding = p => createHash('sha256').update(JSON.stringify(p)).digest('hex');
function verify(p, session) {
  if (session === undefined) return undefined;
  if (typeof session !== 'string' || session.slice(64) !== binding(p)) throw new Error('Reconnect to this profile');
  return digest.parse(session.slice(0, 64));
}
const payload = z.strictObject({
  actor: label, environment: label, production: z.boolean(), session: digest,
  role: z.enum(['agent','viewer','operator','admin']), rights: z.array(label), data: z.unknown()
});
function exchange(p, client, op, args, session, confirmed, signal) {
  const body = { environment: p.environment, op, client, args: z.strictObject(schemas[op]).parse(args),
    session: verify(p, session), confirmed };
  const { program, args: argv, key } = sshOptions(p, 'bolt-remote-v1');
  if (!lstatSync(key).isFile()) throw new Error('Expected a key file in ~/.ssh');
  return new Promise((resolve, reject) => {
    const child = execFile(program, argv, { signal, windowsHide: true, timeout: 24000,
      maxBuffer: 1024 * 1024, killSignal: 'SIGKILL' }, (err, stdout) => {
      if (err) return reject(new Error('SSH failed. Check OpenSSH, the verified host key, identity and gateway.'));
      try {
        const r = payload.parse(JSON.parse(stdout));
        if (r.environment !== p.environment || (r.role === 'agent') !== (client === 'agent') ||
            (body.session && body.session !== r.session)) throw new Error();
        r.session += binding(p);
        resolve(r);
      } catch { reject(new Error('Request refused or unsuccessful. Refresh and check the remote audit before retrying.')); }
    });
    child.stdin.on('error', () => {});
    child.stdin.end(JSON.stringify(body));
  });
}

// These panes display text, with no terminal escape interpreter. Preserve
// UTF-8 and incomplete CSI sequences across arbitrary SSH packet boundaries.
export function plainTerminal() {
  const decoder = new StringDecoder('utf8');
  let pending = '';
  const clean = s => stripVTControlCharacters(s).replace(/[\x00-\x08\x0b\x0c\x0e-\x1f\x7f-\x9f]/g, '');
  return new Transform({
    transform(chunk, _, callback) {
      const text = pending + decoder.write(chunk);
      pending = text.match(/\x1b(?:\[[0-?]{0,64}[ -/]{0,16})?$/)?.[0] ?? '';
      callback(null, clean(text.slice(0, text.length - pending.length)));
    },
    flush(callback) { callback(null, clean(decoder.end())); }
  });
}

export async function shell(name, session, id) {
  const p = loadProfile(name);
  const token = digest.parse(verify(p, session));
  const cmd = ['bolt-remote-shell-v1', p.environment, token, digest.parse(id)].join(' ');
  const { program, args, key } = sshOptions(p, cmd);
  if (!lstatSync(key).isFile()) throw new Error('Invalid SSH key');
  const child = spawn(program, args, { stdio: ['pipe','pipe','ignore'], windowsHide: true, timeout: 910000 });
  process.stdin.pipe(child.stdin);
  child.stdin.on('error', () => {});
  child.stdout.pipe(plainTerminal()).pipe(process.stdout);
  const close = () => child.kill();
  process.stdin.once('end', close);
  process.stdout.once('error', close);
  process.once('SIGTERM', close);
  return new Promise((resolve, reject) => {
    child.on('error', reject);
    child.on('close', code => {
      process.stdin.unpipe(child.stdin);
      process.stdin.pause();
      if (code) reject(new Error('Terminal unavailable'));
      else resolve();
    });
  });
}

export async function desktop(input) {
  const { op, profile, args = {}, session, confirmed = false } = input;
  if (['save','forget','profiles'].includes(op)) {
    if (op === 'save') {
      const p = profileSchema.parse(args);
      writeFileSync(file(p.name), JSON.stringify(p), { mode: 0o600, flag: 'wx' });
    }
    if (op === 'forget' && confirmed === true) unlinkSync(file(profile));
    const profiles = readdirSync(directory()).filter(x => x.endsWith('.json')).map(x => x.slice(0,-5))
      .filter(x => label.pipe(filename).safeParse(x).success).sort();
    return { profiles };
  }
  if (!Object.hasOwn(schemas, op) || op === 'terminal' ||
      (changes.includes(op) && (confirmed !== true || !session))) throw new Error('Confirmation required');
  const p = loadProfile(profile);
  return panel(p, op, await exchange(p, 'desktop', op, args, session, confirmed));
}

// Remote Code Mode never constructs a local adapter. Only the named profile
// can be used and a human credential cannot double as an agent credential.
export function remoteOperations(options, connect = exchange) {
  if (['bolt','socket','compose-file','allow-sensitive','allow-write'].some(k => options[k] !== undefined))
    throw new Error('Remote mode accepts only --remote PROFILE and optionally --allow-run');
  const p = loadProfile(options.remote);
  const catalog = [...reads, 'run'].map(op => {
    const { properties, required } = z.toJSONSchema(z.strictObject(schemas[op]));
    return { name: 'remote.' + op, permission: op === 'run' ? 'run' : 'read',
      description: op === 'run' ? 'Request a read-only, offline shell job. Requires independent approval.' :
        'Read remote ' + op + ' in ' + p.environment, enabled: op !== 'run' || !!options['allow-run'],
      properties, required: required ?? [] };
  });
  return { catalog, async invoke(path, args, signal) {
    if (!catalog.some(x => x.name === path && x.enabled)) throw new Error('Remote operation disabled');
    const op = path.slice(7);
    const value = z.strictObject(schemas[op]).parse(args);
    const session = op === 'run' ? (await connect(p, 'agent', 'projects', {}, undefined, false, signal)).session : undefined;
    return (await connect(p, 'agent', op, value, session, op === 'run', signal)).data;
  } };
}

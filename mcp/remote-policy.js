// This boundary runs on the Linux host. Identity comes only from the SSH
// forced command. Neither a desktop profile nor MCP can select a principal.
import { createHash, randomUUID } from 'node:crypto';
import { appendFileSync, closeSync, constants, fstatSync, lstatSync, mkdirSync, openSync,
  readFileSync, readSync, readdirSync, renameSync, unlinkSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { z } from 'zod';
import { image, name } from './catalog.js';

export const label = z.string().regex(/^[a-zA-Z0-9][a-zA-Z0-9_-]{0,47}$/);
export const digest = z.string().regex(/^[0-9a-f]{64}$/);
const absolute = z.string().regex(/^\/[^\0\r\n]+$/).max(4096);
const policy = z.strictObject({
  version: z.literal(1), environment: label, production: z.boolean().default(true),
  home: absolute, projects: z.record(label, absolute).default({}),
  members: z.record(label, z.strictObject({
    role: z.enum(['viewer', 'operator', 'admin', 'agent']).default('viewer'),
    logs: z.boolean().default(false), terminal: z.boolean().default(false),
    jobImages: z.array(image).max(64).default([])
  }))
});
const service = { id: z.string().regex(/^[0-9a-f]{32}$/), name };
const container = { id: digest };
const job = { image, name, script: z.string().min(1).max(4096).regex(/^[^\0]+$/) };
export const schemas = {
  containers: {}, images: {}, volumes: {}, networks: {}, projects: {}, status: { project: label },
  logs: container, serviceLogs: service, start: container, stop: container, restart: container,
  remove: container, terminal: container, stopService: service, run: job, tag: { image, target: image },
  createVolume: { name }, removeVolume: { name }, createNetwork: { name }, removeNetwork: { name },
  deploy: { project: label }, down: { project: label },
  approvals: {}, audit: {}, approve: { request: z.uuid() }, reject: { request: z.uuid() }
};
export const reads = ['containers', 'images', 'volumes', 'networks', 'projects', 'status'];
const decisions = ['approve', 'reject'];
const humanChanges = ['start','stop','restart','remove','stopService','run','tag',
  'createVolume','removeVolume','createNetwork','removeNetwork','deploy','down'];
export const changes = [...humanChanges, ...decisions, 'terminal'];
const envelope = z.strictObject({
  environment: label, op: label, args: z.record(z.string(), z.unknown()).default({}),
  client: z.enum(['desktop','agent']), session: digest.optional(), confirmed: z.boolean().default(false)
});
function allowed(member, production) {
  if (!member) return [];
  if (member.role === 'agent') return [...reads, ...(member.jobImages.length ? ['run'] : [])];
  const rights = [...reads];
  if (member.logs) rights.push('logs','serviceLogs');
  if (['operator','admin'].includes(member.role)) {
    rights.push(...humanChanges);
    if (!production && member.terminal) rights.push('terminal');
  }
  if (member.role === 'admin') rights.push('approvals','audit',...decisions);
  return rights;
}
export function privatePath(path, directory) {
  const s = lstatSync(path);
  if (!(directory ? s.isDirectory() : s.isFile()) || s.uid !== process.getuid() || (s.mode & 0o077))
    throw new Error('Use a private, owner-only path');
}
const hash = data => createHash('sha256').update(data).digest('hex');
const ttl = 600000;

function recent(file) {
  const fd = openSync(file, constants.O_RDONLY | constants.O_NOFOLLOW);
  try {
    const size = fstatSync(fd).size;
    const buf = Buffer.alloc(Math.min(size, 65536));
    readSync(fd, buf, 0, buf.length, size - buf.length);
    return buf.toString().split('\n').slice(size > buf.length ? 1 : 0).filter(Boolean).slice(-100).map(JSON.parse).reverse();
  } finally { closeSync(fd); }
}

// The queue and audit are shared by all forced commands for this account.
// Claim by rename before execution. An interrupted write is never retried.
export async function dispatch(path, principal, input, perform, now = Date.now(), fingerprint = async () => null) {
  const dir = dirname(absolute.parse(path));
  privatePath(dir, true);
  privatePath(path, false);
  const text = readFileSync(path, 'utf8');
  const config = policy.parse(JSON.parse(text));
  const revision = hash(text);
  const actor = label.parse(principal);
  const member = Object.hasOwn(config.members, actor) && config.members[actor];
  const rights = allowed(member, config.production);
  const session = hash(revision + ':' + actor);
  const auditFile = join(dir, 'audit.jsonl');
  const queue = join(dir, 'requests');
  const record = { time: new Date(now).toISOString(), environment: config.environment, actor, op: 'invalid' };
  function log(result) {
    appendFileSync(auditFile, JSON.stringify({ ...record, result }) + '\n', {
      mode: 0o600, flag: constants.O_CREAT | constants.O_WRONLY | constants.O_APPEND | constants.O_NOFOLLOW
    });
  }
  let failure = 'denied';
  try {
    const req = envelope.parse(input);
    const { op } = req;
    if (Object.hasOwn(schemas, op)) record.op = op;
    if (!rights.includes(op) || req.environment !== config.environment ||
        (member.role === 'agent') !== (req.client === 'agent') ||
        (req.session !== undefined && req.session !== session) ||
        (changes.includes(op) && (session !== req.session || !req.confirmed))) throw new Error();
    const args = z.strictObject(schemas[op]).parse(req.args);
    function validate(who, action, value) {
      if (!allowed(who, config.production).includes(action) ||
          (who.role === 'agent' && action === 'run' && !who.jobImages.includes(value.image)) ||
          (value.project && !Object.hasOwn(config.projects, value.project))) throw new Error();
    }
    validate(member, op, args);
    record.target = args.id ?? args.name ?? args.project ?? args.image ?? args.request;
    const needsReview = humanChanges.includes(op) && (config.production || member.role === 'agent');
    const response = data => ({ environment: config.environment, production: config.production,
      actor, role: member.role, rights, session, data });
    if (needsReview || decisions.includes(op) || op === 'approvals') {
      mkdirSync(queue, { recursive: true, mode: 0o700 });
      privatePath(queue, true);
      const file = id => join(queue, z.uuid().parse(id) + '.json');
      const valid = p => p.revision === revision && p.created <= now && p.created + ttl > now;
      if (decisions.includes(op)) {
        const src = file(args.request);
        const p = JSON.parse(readFileSync(src, 'utf8'));
        if (!valid(p) || p.actor === actor || p.request !== args.request ||
            !humanChanges.includes(p.op) || !Object.hasOwn(config.members, p.actor)) throw new Error();
        const value = z.strictObject(schemas[p.op]).parse(p.args);
        validate(config.members[p.actor], p.op, value);
        record.request = p.request;
        record.requester = p.actor;
        record.action = p.op;
        if (op === 'approve' && p.fingerprint !== await fingerprint(config, p.op, value)) throw new Error();
        renameSync(src, src + '.claimed');
        try {
          log(op === 'approve' ? 'approved' : 'rejected');
          if (op === 'reject') return response({ rejected: p.request });
          failure = 'failed';
          await perform(config, p.op, value);
          log('completed');
          return response({ executed: p.request });
        } finally { unlinkSync(src + '.claimed'); }
      }
      const pending = [];
      for (const entry of readdirSync(queue).filter(x => x.endsWith('.json'))) {
        const src = join(queue, entry);
        try {
          const p = JSON.parse(readFileSync(src, 'utf8'));
          if (p.created + ttl <= now) unlinkSync(src);
          else if (valid(p)) pending.push(p);
        } catch (e) { if (e.code !== 'ENOENT') throw e; }
      }
      if (op === 'approvals') {
        log('read');
        return response(pending.map(({ request, actor, op, args, created, fingerprint }) =>
          ({ request, actor, op, args, fingerprint, expires: new Date(created + ttl).toISOString() })));
      }
      // One member, such as a busy agent, cannot crowd out the others.
      if (pending.length >= 32 || pending.filter(p => p.actor === actor).length >= 8) throw new Error();
      const identity = await fingerprint(config, op, args);
      const request = randomUUID();
      record.request = request;
      const tmp = file(request) + '.new';
      writeFileSync(tmp, JSON.stringify({ request, revision, actor, op, args, fingerprint: identity, created: now }),
        { flag: 'wx', mode: 0o600 });
      log('requested');
      renameSync(tmp, file(request));
      return response({ pending: request });
    }
    log(changes.includes(op) ? 'authorized' : 'read');
    failure = 'failed';
    const data = op === 'audit' ? recent(auditFile) : await perform(config, op, args);
    if (changes.includes(op)) log('completed');
    return response(data);
  } catch {
    log(failure);
    throw new Error(failure === 'denied' ? 'Access denied or stale request. Refresh and check policy.' :
      'Remote operation failed. Check host status before retrying.');
  }
}

import { changes } from './remote-policy.js';

// The SSH peer supplies data only. Layout, action names, confirmation
// requirements and form fields come from this local, shared presenter.
const titles = {
  start: 'Start', stop: 'Stop', restart: 'Restart', remove: 'Remove', terminal: 'Terminal',
  logs: 'Logs', serviceLogs: 'Logs', stopService: 'Stop & discard', run: 'Run offline',
  tag: 'Tag image', createVolume: 'New volume', removeVolume: 'Remove volume',
  createNetwork: 'New network', removeNetwork: 'Remove network', status: 'Status',
  deploy: 'Deploy', down: 'Bring down', approve: 'Approve & execute', reject: 'Reject'
};
export function panel(p, op, r) {
  const { rights, actor, environment, production, role, session, data } = r;
  const context = environment + '  ·  ' + p.user + '@' + p.host + ':' + p.port + '  ·  ' + actor + ' / ' + role;
  const sections = ['containers','images','volumes','networks','projects','approvals','audit'].filter(x => rights.includes(x));
  const action = (key, args = {}, fields = []) => rights.includes(key) ?
    [{ op: key, title: titles[key], args, fields, confirm: changes.includes(key) }] : [];
  const row = (title, detail, ...items) => ({ title, detail, actions: items.flat() });
  const result = { context, production, session, sections, actions: [], rows: [] };
  switch (op) {
    case 'containers':
      result.actions = action('run', {}, ['image','name','script']);
      result.rows = data.map(c => {
        const running = c.status === 'running';
        const details = [c.source, c.status, c.health, c.image, c.rssKiB != null && (c.rssKiB / 1024).toFixed(1) + ' MiB RSS',
          c.threads && c.threads + ' threads', c.cpuTicks != null && c.cpuTicks + ' CPU ticks', c.id].filter(Boolean).join('  ·  ');
        const id = { id: c.id };
        const service = { ...id, name: c.name };
        return c.source === 'Service' ? row(c.name, details, action('serviceLogs', service), action('stopService', service)) :
          row(c.name, details, action('logs', id), ...(running ?
            [action('terminal', id), action('restart', id), action('stop', id)] : [action('start', id), action('remove', id)]));
      });
      break;
    case 'images':
      result.rows = data.map(i => row(i.tag, i.digest || '', action('tag', { image: i.tag }, ['target'])));
      break;
    case 'volumes':
      result.actions = action('createVolume', {}, ['name']);
      result.rows = data.map(name => row(name, 'Local volume', action('removeVolume', { name })));
      break;
    case 'networks':
      result.actions = action('createNetwork', {}, ['name']);
      result.rows = data.map(n => row(n.Name, n.Driver + (n.Internal ? ' · Internal' : '') + ' · ' + n.Id,
        n.Driver === 'bridge' ? action('removeNetwork', { name: n.Name }) : []));
      break;
    case 'projects':
      result.rows = data.map(project => row(project, 'Host Compose project',
        ...['status','deploy','down'].map(key => action(key, { project }))));
      break;
    case 'approvals':
      result.rows = data.map(item => row(item.actor + ' · ' + item.op,
        'Expires ' + item.expires + '\n' + item.request + '\n' + (item.fingerprint ? item.fingerprint + '\n' : '') + JSON.stringify(item.args, null, 2)
          .replace(/[^\x20-\x7e\n]/g, ch => '\\u' + ch.charCodeAt(0).toString(16).padStart(4,'0')),
        ...(item.actor === actor ? [] : ['approve','reject'].map(key => action(key, { request: item.request })))));
      break;
    case 'audit':
      result.rows = data.map(e => row(e.actor + ' · ' + e.op + ' · ' + e.result,
        [e.time, e.action, e.requester, e.target, e.request !== e.target && e.request].filter(Boolean).join('  ·  ')));
      break;
    default:
      result.message = changes.includes(op) ? (data.pending ? 'Waiting for another administrator · ' + data.pending :
        titles[op] + ' completed') : String(data);
  }
  return result;
}

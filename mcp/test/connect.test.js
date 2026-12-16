import assert from 'node:assert/strict';
import { test } from 'node:test';
import { homedir, tmpdir } from 'node:os';
import { join } from 'node:path';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { configure, location } from '../connect.js';

for (const client of ['codex', 'cursor', 'claude', 'vscode']) {
  test('connect and disconnect ' + client + ' without overwriting user entries', t => {
    const dir = mkdtempSync(join(tmpdir(), 'bolt config '));
    t.after(() => rmSync(dir, { recursive: true, force: true }));
    const file = join(dir, 'client');
    const bin = join(dir, 'Bolt Desktop', 'bolt-mcp');
    const initial = client === 'codex' ? '# keep\n[mcp_servers.other]\ncommand="other"\n' :
      '{ "other": 1, "' + (client === 'vscode' ? 'servers' : 'mcpServers') + '": { "other": {"command":"test"} }}';
    writeFileSync(file, initial);
    assert.match(configure(client, true, file, bin), /Connected/);
    const added = readFileSync(file, 'utf8');
    assert.ok(added.includes('other') && added.includes('bolt-mcp'));
    assert.match(configure(client, true, file, bin), /Already/);
    assert.throws(() => configure(client, false, file, bin + '2'), /different/);
    assert.equal(readFileSync(file, 'utf8'), added);
    if (client === 'codex') {
      const modified = added + 'enabled = false\n';
      writeFileSync(file, modified);
      assert.throws(() => configure(client, false, file, bin), /different/);
      assert.equal(readFileSync(file, 'utf8'), modified);
      writeFileSync(file, added);
    }
    configure(client, false, file, bin);
    const removed = readFileSync(file, 'utf8');
    assert.ok(removed.includes('other') && !removed.includes('bolt-mcp'));
    writeFileSync(file, '???');
    assert.throws(() => configure(client, true, file, bin));
    assert.equal(readFileSync(file, 'utf8'), '???');
  });
}
test('client paths and unsupported clients', () => {
  assert.equal(location('codex', homedir(), { CODEX_HOME: tmpdir() }), join(tmpdir(), 'config.toml'));
  assert.throws(() => location('unknown'));
});

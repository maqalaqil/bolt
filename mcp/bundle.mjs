// Only the build machine needs npm. The worker source is fixed at build time.
// The agent's function crosses workerData and is evaluated only inside QuickJS.
import { build } from 'esbuild';
import { readFileSync, writeFileSync, readdirSync } from 'node:fs';
import { join } from 'node:path';

const [, , folder] = process.argv;
const common = {
  mainFields: ['module', 'main'],
  platform: 'node', target: 'node26', bundle: true, format: 'cjs',
  write: false, metafile: true, minify: true, legalComments: 'inline'
};
const worker = await build({ ...common, entryPoints: ['worker.js'] });
const server = await build({
  ...common, entryPoints: ['server.js'],
  define: { BOLT_WORKER_SOURCE: JSON.stringify(worker.outputFiles[0].text), 'import.meta.url': 'undefined' }
});
writeFileSync(join(folder, 'server.cjs'), server.outputFiles[0].contents);
const used = new Set();
for (const output of [worker, server]) {
  for (const path of Object.keys(output.metafile.inputs)) {
    const match = path.match(/^(.*node_modules\/(?:@[^/]+\/)?[^/]+)\//);
    if (match) used.add(match[1]);
  }
}
const notices = [];
for (const dir of [...used].sort()) {
  const { name, version, license } = JSON.parse(readFileSync(join(dir, 'package.json')));
  const file = readdirSync(dir).find(f => /^licen[cs]e(\.md|\.txt)?$/i.test(f));
  if (!file) throw new Error('Missing license text for ' + name);
  notices.push(name + ' ' + version + ' (' + license + ')\n' + readFileSync(join(dir, file), 'utf8'));
}
writeFileSync(join(folder, 'dependencies.txt'), notices.join('\n\n'));

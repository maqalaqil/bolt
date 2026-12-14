"""Independently check the shipped raw files and rebuild the offline HTML report."""
from pathlib import Path
import json
import math
import statistics

root = Path(__file__).resolve().parents[1]
results = root / 'results'
engines = ['bolt', 'kiri', 'docker']
labels = {'bolt': 'Bolt', 'kiri': 'Kiri Lite', 'docker': 'Docker'}
layer = '16507784be2fb32e3395d8c6b03437f13c33f0b9b649e14afc996dd38231b0ca'
binary = '1295ba1b1fd18320190a5d0b64ec47e09f13065af7da3c96a43b679dd0f5fd5d'


def check(ok, what):
    if not ok:
        raise ValueError(what)


def read(results, name):
    data = json.loads((results / name).read_text())
    check(data['complete'], 'incomplete ' + name)
    return data


def stats(xs, n, summary):
    check(len(xs) == n and all(x > 0 and math.isfinite(x) for x in xs), 'bad samples')
    median = statistics.median(xs)
    p95 = sorted(xs)[math.ceil(.95*n)-1]
    for key, value in [('median_ms', median), ('p95_ms', p95)]:
        check(math.isclose(summary[key], value, abs_tol=1e-8), 'mismatched ' + key)
    return median, p95, xs


def api(results, name, workload):
    data = read(results, name)
    check(data['workload'] == workload and data['runs'] == 20 and data['warmups'] == 3, name)
    check(data['job']['HostConfig']['NetworkMode'] == 'none', name)
    out = {}
    for key in engines:
        item = data['engines'][key]
        check(item['diff_ids'] == ['sha256:'+layer], 'layer mismatch')
        series = [x['elapsed_ms'] for x in data['iterations'] if x['engine'] == key]
        check(series == item['raw_ms'], 'raw samples')
        out[key] = stats(series, 20, item)
    return out


def cli(results, name, workload, native=False):
    data = read(results, name)
    n = 200 if native else 20
    check(data['options']['parallel'] == 1 and data['options']['runs'] == n, name)
    check(data['options']['warmups'] == (10 if native else 3), name)
    check(data['argv_after_prefix'] == ['run', '--rm', '--network', 'none', 'bolt-local:bench'], name)
    out = {}
    for key in (['bolt'] if native else engines):
        check(layer in data['engines'][key]['image'], 'wrong image')
        rows = [b for b in data['batches'] if b['engine'] == key and b['workload'] == workload]
        xs = [ns/1e6 for b in rows for ns in b['latencies_ns']]
        out[key] = stats(xs, n, data['results'][key][workload])
    return out


def details(data):
    header = '<tr><th scope="col">Round</th>'+''.join(f'<th scope="col">{labels[e]}</th>' for e in data)+'</tr>'
    rows = ''.join('<tr><td>'+str(i)+'</td>'+''.join(f'<td>{x:,.3f}</td>' for x in row)+'</tr>'
                   for i, row in enumerate(zip(*(s[2] for s in data.values())), 1))
    return f'<details><summary>Individual times in milliseconds</summary><div class="raw"><table>{header}{rows}</table></div></details>'


def panel(title, data):
    med = data['bolt'][0]
    rows = ''
    for engine, (m, slow, _) in data.items():
        ratio = '1.00×' if engine == 'bolt' else f'{m/med:,.2f}×'
        rows += f'<tr><th scope="row">{labels[engine]}</th><td>{m:,.2f}</td><td>{slow:,.2f}</td><td>{ratio}</td></tr>'
    print(title, {e: (round(v[0],3),round(v[1],3),round(v[0]/med,2)) for e,v in data.items()})
    return f"""<article><h3>{title}</h3><table><thead><tr><th>Engine</th><th>Median</th><th>p95</th><th>Time / Bolt</th></tr></thead>
    <tbody>{rows}</tbody></table>{details(data)}</article>"""


def pool_report(results):
    data = json.loads((results / 'pool.json').read_text())
    check(data['runs'] == data['successes'] == 200 and data['failures'] == 0 and data['size'] == 4,
          'wrong pool configuration or failures')
    check(math.isclose(data['wall_ms'] / data['runs'], data['wall_ms_per_job']), 'wrong pool timing')
    check(math.isclose(1000 / data['wall_ms_per_job'], data['successful_jobs_per_second']), 'pool rate')
    dispatch = data['dispatch_to_exec_ms']
    return f"""<h2>Prewarmed workers on native Linux</h2>
<p>All {data['successes']} jobs succeeded. With four prepared slots, median dispatch to observed exec was <strong>{dispatch['median']:.3f} ms</strong> and p95 was {dispatch['p95']:.3f} ms. This interval excludes worker setup.</p>
<p>Including initial preparation and refills, the batch averaged <strong>{data['wall_ms_per_job']:.2f} ms per job</strong> ({data['successful_jobs_per_second']:.1f} jobs/s). The batch ran <code>/bin/true</code> in a fresh child each time. These are Bolt-only measurements.</p>
"""


def render(results, version, binary, pool=False):
    check(binary in (results/'console.txt').read_text(), 'missing historical binary digest')
    a = api(results, 'api.json', 'true')
    b = api(results, 'api-shell.json', 'shell')
    c, d = cli(results, 'cli.json','true'), cli(results, 'cli.json','shell')
    native = [cli(results, 'native.json', w, True)['bolt'] for w in ('true','shell')]
    print('Native Bolt median and p95', [v[:2] for v in native])
    t = a['bolt'][0]
    html = """<!doctype html><html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1"><title>Bolt VERSION | Linux container timings</title>
<style>
*{box-sizing:border-box}body{margin:0;background:#f5f7f6;color:#132b35;font:16px/1.55 system-ui,sans-serif}
main{max-width:1080px;margin:auto;padding:42px 30px}header{padding:0 0 22px;border-bottom:2px solid #163744}
.eyebrow{text-transform:uppercase;font-weight:750;letter-spacing:.12em;font-size:12px;color:#09705d}
h1,h2,h3{margin:0;letter-spacing:-.032em;line-height:1.15}h1{font-size:clamp(32px,5vw,52px);margin:12px 0 18px}
h2{font-size:26px;margin-top:36px}h3{font-size:18px}p{max-width:85ch;margin:10px 0 16px;color:#42565f}
strong{color:#054f43}section{display:grid;grid-template-columns:1fr 1fr;gap:18px;align-items:start}
article{background:white;padding:20px;border:1px solid #d8e2df;border-radius:12px;min-width:0}
table{width:100%;border-collapse:collapse;font-variant-numeric:tabular-nums;font-size:15px;margin-top:14px}
th,td{border-bottom:1px solid #e0e9e6;padding:9px 5px;text-align:right}th:first-child,td:first-child{text-align:left}
thead th,.raw th{font-size:12px;color:#52666b;font-weight:600}
article tbody tr:first-child{color:#006754;background:#e6f6ee;font-weight:700}
summary{cursor:pointer;color:#166151;margin-top:14px;font-size:13px;font-weight:600}
.raw{max-height:350px;overflow:auto}.raw th{position:sticky;top:0;background:white}
code{font-size:.9em}footer{border-top:1px solid #cdd8d6;margin-top:32px;padding-top:16px;font-size:13px;overflow-wrap:anywhere;color:#455965}
@media(max-width:810px){section{grid-template-columns:1fr}main{padding:26px 14px}article{padding:14px}th,td{padding:8px 3px}table{font-size:14px}}
@media print{details{display:none}body{background:white}main{padding:0}h2{margin-top:18px}article{break-inside:avoid}p{font-size:13px}}
</style></head><body><main>"""
    html = html.replace('VERSION', version)
    html += f"""<header><div class="eyebrow">Bolt {version} &nbsp; / &nbsp; 14 December 2026 &nbsp; / &nbsp; Linux x86-64</div>
<h1>Container launch to removal</h1>
<p>On a cached Alpine image in the same software-emulated Linux VM, Bolt completed the no-op API lifecycle in <strong>{t:.2f} ms</strong> at the median. Kiri took {a['kiri'][0]/t:.2f}× as long and Docker took {a['docker'][0]/t:.2f}× as long.</p>
<p><strong>Scope</strong> &nbsp; QEMU software emulation can magnify startup costs and change the ranking. Bolt implements fewer features and controls. These results apply to the two short jobs tested here. All durations are milliseconds. Lower is faster.</p></header>
<h2>Direct engine API</h2>
<p>A single Python client per engine called create, start, wait and remove over private Unix sockets. The harness checked the layer digest, engine identity and successful exit. No CLI started during these trials.</p>
<section>{panel('No-op · /bin/true',a)}{panel('Shell · write, read and verify',b)}</section>
<h2>Command line</h2>
<p>The stopwatch included the client process, output collection and return after requesting removal. Bolt used its own CLI. Kiri and Docker used Docker CLI 29.10.2. The shell trial checked a different token each round and verified the returned output.</p>
<section>{panel('No-op · /bin/true',c)}{panel('Shell · write, read and verify',d)}</section>
<h2>Separate native check</h2>
<p>Bolt ran without QEMU on the outer Linux host. Its Unix socket policy prevented the other two daemons from running there. These values have no same-host competitor baseline.</p>
<section>{panel('No-op · Bolt CLI',{'bolt':native[0]})}{panel('Shell · Bolt CLI',{'bolt':native[1]})}</section>
{pool_report(results) if pool else ''}<h2>How to read the results</h2>
<p>The emulated guest ran Linux 6.12.117 with 2 virtual CPUs and 2,304 MiB RAM on QEMU 10.0.13 TCG. Each engine used the same preloaded Alpine 3.22.8 layer with external networking disabled. Docker Engine 29.10.2 used overlay2. Kiri Lite 0.3.3 and Bolt {version} ran in the same guest.</p>
<p>Each emulated test includes 3 warmups and 20 measured runs per engine. The API order rotated. CLI trials used shuffled order and an extra functional check. Native Bolt trials used 10 warmups and 200 measurements per workload. The p95 is the nearest-rank 95th percentile. The time ratio divides each median by Bolt’s median in the same test.</p>
<p>Image import, the initial VM boot and daemon startup were outside the timed interval. The experiment covers no image builds, real service readiness, external networking, sustained throughput or memory usage.</p>
<footer>Tested executable · SHA-256 <code>{binary}</code><br>Alpine filesystem layer · SHA-256 <code>{layer}</code></footer></main></body></html>"""
    (results/'Bolt-benchmarks.html').write_text(html, encoding='utf-8')


if __name__ == '__main__':
    render(results, '0.1.0', binary)
    render(results / '0.2-dev', '0.2.0-dev',
           'f99acc7e598fa924e64150e26c9bd5d6e97f407e9361947aaf6d8ecbb58a0d3f', pool=True)

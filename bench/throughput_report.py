"""Offline summary of a single run of throughput.py."""
from html import escape

if __package__:
    from .host_info import tunnel_policy
else:
    from host_info import tunnel_policy

LABELS = {"bolt": "Bolt", "docker": "Docker", "kiri": "Kiri Lite"}
WORKLOADS = {"true": "No-op", "shell": "Shell write, read and verify"}


def panel(rows, workload):
    body = []
    for level in sorted({r["level"] for r in rows}):
        group = [r for r in rows if r["level"] == level and r["workload"] == workload]
        group.sort(key=lambda r: -r["jobs_per_sec"])
        for row in group:
            rates = row["block_jobs_per_sec"]
            body.append(
                f'<tr><td>{level}</td><th scope="row">{LABELS[row["engine"]]}</th>'
                f'<td><b>{row["jobs_per_sec"]:,.1f}</b></td>'
                f'<td>{min(rates):,.1f}–{max(rates):,.1f}</td>'
                f'<td>{row["median_ms"]:,.3f}</td><td>{row["p95_ms"]:,.3f}</td>'
                f'<td>{row["p99_ms"]:,.3f}</td></tr>')
    return f"""<section><h2>{WORKLOADS[workload]}</h2><div class="scroll">
<table><thead><tr><th>Clients</th><th>Engine</th><th>Jobs/s</th><th>Block range (jobs/s)</th>
<th>Median (ms)</th><th>p95 (ms)</th><th>p99 (ms)</th></tr></thead>
<tbody>{''.join(body)}</tbody></table></div></section>"""


def render(data):
    host = data["host"]
    heading = f"""<!doctype html><html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>Container API throughput</title>
<style>
body{{margin:auto;max-width:1024px;padding:4vw;background:#f5f7f6;color:#132b35;font:16px/1.5 system-ui,sans-serif}}
h1,h2{{letter-spacing:-.025em;line-height:1.15}}h1{{font-size:clamp(32px,5vw,48px);margin:12px 0}}
h2{{margin-top:36px;font-size:23px}}p{{max-width:85ch;color:#42565f}}strong,b{{color:#056650}}
small{{font-weight:650;letter-spacing:.04em;color:#056650}}.scroll{{overflow:auto}}
table{{border-collapse:collapse;width:100%;background:white;font-variant-numeric:tabular-nums;white-space:nowrap}}
th,td{{text-align:right;border-bottom:1px solid #d7e1dc;padding:10px}}
th:nth-child(2){{text-align:left}}thead{{font-size:13px;color:#48616a}}footer{{margin-top:34px;border-top:1px solid #adbfba}}
footer,code{{font-size:14px;overflow-wrap:anywhere}}.error{{color:#95211c}}
</style></head><body><main>
<small>{escape(data['utc'])} · {escape(host['arch'])} · Kernel {escape(host['kernel'])} · {host['cpus']} logical CPUs</small>
<h1>Container API throughput</h1>"""
    policy = tunnel_policy(host)
    if policy:
        heading += f"<p>{escape(policy)}</p>"
    if not data["complete"]:
        return heading + (f'<h2 class="error">Incomplete trial</h2>'
                          f'<p>{escape(data.get("error", "Interrupted"))}</p>'
                          '<p>No ranking is available. See the JSON file for completed blocks.</p>'
                          '</main></body></html>')
    engines = data["engines"]
    versions = " · ".join(f"{LABELS[name]} {escape(str(info['version']))}"
                          for name, info in engines.items())
    layers = ", ".join(next(iter(engines.values()))["diff_ids"])
    order = ("Rows are sorted by throughput within each client count." if len(engines) > 1
             else "This trial measured a single engine. It cannot establish a lead over other engines.")
    panels = "".join(panel(data["results"], name) for name in data["workloads"])
    return heading + f"""
<p><strong>{versions}</strong></p>
<p>Each client creates, starts, waits for and removes one container before taking the next job.
Higher throughput and lower latency are better. {order}</p>
<p>Each row covers {data['repeats']} blocks of {data['runs']} jobs after {data['warmups_per_worker']}
warmups per client per block. The range shows the slowest and fastest block.</p>
{panels}
<footer><h2>Measurement scope</h2><p>{escape(data['method'])}</p>
<p>Only cached images with external networking disabled were tested. Setup, payload output collection
and pool dispatch are outside this comparison. The client and server may compete for CPU.
Small samples make tail percentiles sensitive to a single slow job.</p>
<p>Image layers &nbsp; <code>{escape(layers)}</code></p></footer></main></body></html>"""

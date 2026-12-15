#!/usr/bin/env python3
"""Verify a completed native.sh run and write a standalone HTML report."""
import argparse
import json
import math
import re
import statistics
from html import escape
from pathlib import Path

if __package__:
    from .api_control import API, IMAGE, WORKLOADS
    from .throughput import summary
    from .throughput_report import LABELS
else:
    from api_control import API, IMAGE, WORKLOADS
    from throughput import summary
    from throughput_report import LABELS

TITLES = {"true": "No-op", "shell": "Shell check"}


def check(condition, message):
    if not condition:
        raise ValueError(message)


def samples(values, count):
    check(len(values) == count and all(
        type(x) in (int, float) and math.isfinite(x) and x > 0 for x in values),
        "missing or invalid samples")
    return values


def serial_row(engine, values, expected, count):
    ordered = sorted(samples(values, count))
    median, p95 = statistics.median(ordered), ordered[math.ceil(count * .95) - 1]
    check(expected["status"] == "ok" and math.isclose(expected["median_ms"], median)
          and math.isclose(expected["p95_ms"], p95), "serial summary disagrees with samples")
    return dict(engine=engine, median_ms=median, p95_ms=p95,
                p99_ms=ordered[math.ceil(count * .99) - 1], raw_ms=values)


def load(directory):
    def read(filename):
        data = json.loads((directory / filename).read_text(encoding="utf-8"))
        check(data["complete"] is True, "incomplete trial in " + filename)
        return data

    matrix, cli = read("throughput.json"), read("cli.json")
    api = {"true": read("api.json"), "shell": read("api-shell.json")}
    digest = (directory / "bolt.sha256").read_text(encoding="utf-8").split()[0]
    check(re.fullmatch("[0-9a-f]{64}", digest), "invalid Bolt digest")
    engines = matrix["engines"]
    names, levels = matrix["selected"], matrix["levels"]
    count, repeats = matrix["runs"], matrix["repeats"]
    check("bolt" in names and set(names) == set(engines) == set(cli["engines"])
          and set(names) <= LABELS.keys() and len(set(names)) == len(names), "engine mismatch")
    check(all(d["host"] == matrix["host"] for d in [cli, *api.values()]), "host mismatch")
    check(count > 0 and repeats > 0 and levels and len(set(levels)) == len(levels)
          and all(type(n) is int and 1 <= n <= count for n in levels), "invalid run settings")
    check(matrix["network"] == "none" and matrix["image"] == IMAGE and matrix["api"] == API
          and matrix["workloads"] == cli["commands"] == WORKLOADS
          and cli["options"]["parallel"] == 1 and cli["options"]["runs"] == count
          and cli["argv_after_prefix"] == ["run", "--rm", "--network", "none", IMAGE],
          "workloads or run settings differ")
    layer, = engines["bolt"]["diff_ids"]
    check(re.fullmatch(r"sha256:[0-9a-f]{64}", layer), "invalid image layer")
    for name, info in engines.items():
        check(info["diff_ids"] == [layer] and layer in (cli["engines"][name]["image"] or ""),
              "different root filesystems")
    serial = {"API": {}, "CLI": {}}
    for work, data in api.items():
        check(data["workload"] == work and data["runs"] == count and data["api"] == API
              and set(data["names"]) == set(names)
              and data["warmups"] == cli["options"]["warmups"] == matrix["warmups_per_worker"]
              and data["job"] == {"Image": IMAGE, "Cmd": WORKLOADS[work],
                                  "HostConfig": {"NetworkMode": "none"}}, "API settings differ")
        serial["API"][work], serial["CLI"][work] = [], []
        for name, info in engines.items():
            measured = data["engines"][name]
            check(all(measured[k] == info[k] for k in ("version", "image_id", "diff_ids")),
                  "engine version or image changed")
            values = [r["elapsed_ms"] for r in data["iterations"] if r["engine"] == name]
            check(values == measured["raw_ms"], "API samples disagree")
            serial["API"][work].append(serial_row(name, values, measured, count))
            values = [ns / 1e6 for b in cli["batches"] if (b["engine"], b["workload"]) == (name, work)
                      for ns in b["latencies_ns"]]
            serial["CLI"][work].append(serial_row(name, values, cli["results"][name][work], count))

    groups = {}
    for block in matrix["blocks"]:
        samples(block["raw_ms"], count)
        check(type(block["elapsed_ns"]) is int and block["elapsed_ns"] > 0, "invalid block time")
        key = (block["workload"], block["level"], block["engine"])
        groups.setdefault(key, []).append(block)
    expected = {(w, n, e) for w in WORKLOADS for n in levels for e in names}
    check(set(groups) == expected and len(matrix["results"]) == len(expected), "incomplete matrix")
    rates = {w: [] for w in WORKLOADS}
    for row in matrix["results"]:
        key = (row["workload"], row["level"], row["engine"])
        check(key in expected, "unexpected or duplicate matrix row")
        expected.remove(key)
        blocks = groups[key]
        check(sorted(b["repeat"] for b in blocks) == list(range(repeats)), "missing block")
        stats = summary(blocks)
        check(all(math.isclose(stats[k], row[k]) for k in
                  ("count", "median_ms", "p95_ms", "p99_ms", "jobs_per_sec")),
              "throughput summary disagrees with samples")
        rates[key[0]].append(dict(stats, engine=key[2], level=key[1], blocks=blocks))
    return matrix, serial, rates, digest, api["true"]["utc"]


def highlights(work, serial, rates):
    cells = []
    for title, rows, metric in [
            ("API median", serial["API"][work], "median_ms"),
            ("CLI median", serial["CLI"][work], "median_ms"),
            ("Peak API rate", rates[work], "jobs_per_sec")]:
        rate = metric == "jobs_per_sec"
        best = (max if rate else min)(r[metric] for r in rows)
        leaders = []
        for row in rows:
            if row[metric] == best:
                suffix = f' · {row["level"]} client' + ("s" if row["level"] != 1 else "") if rate else ""
                leaders.append(LABELS[row["engine"]] + suffix)
        value = f'{best:,.1f} <small>jobs/s</small>' if rate else f'{best:,.3f} <small>ms</small>'
        cells.append(f'<div><dt>{title}</dt><dd>{value}</dd><dd>{" / ".join(leaders)}</dd></div>')
    return f'<article><h3>{TITLES[work]}</h3><dl>{"".join(cells)}</dl></article>'


def matched_results(serial, rates, engines):
    """Count first places separately for each metric and matched workload."""
    if len(engines) < 2:
        return ""
    single = [rows for workloads in serial.values() for rows in workloads.values()]
    matrix = [[r for r in rows if r["level"] == level]
              for rows in rates.values() for level in sorted({r["level"] for r in rows})]
    latency = single + matrix
    metrics = [("Median", "median_ms", latency, min), ("p95", "p95_ms", latency, min),
               ("p99", "p99_ms", latency, min), ("Throughput", "jobs_per_sec", matrix, max)]
    cells = {name: [] for name in engines}
    for _, key, groups, best in metrics:
        counts = dict.fromkeys(engines, 0)
        for group in groups:
            winner = best(row[key] for row in group)
            for row in group:
                if row[key] == winner:
                    counts[row["engine"]] += 1
        for name, count in counts.items():
            value = f"{count} / {len(groups)}"
            if count == max(counts.values()):
                value = f"<strong>{value}</strong>"
            cells[name].append(f"<td>{value}</td>")
    headings = "".join(f'<th scope="col">{title}</th>' for title, *_ in metrics)
    body = "".join(f'<tr><th class="name" scope="row">{LABELS[name]}</th>{"".join(columns)}</tr>'
                   for name, columns in cells.items())
    return f"""<section><h2>First places by metric</h2>
<p>Engines compete on the same workload, interface and client count. Latency covers
{len(single)} serial tests and {len(matrix)} API tests at fixed client counts.
Only the latter contribute to throughput. Exact ties count for every leader.
Rankings use unrounded values.</p>
<article class="standings"><div class="scroll" tabindex="0">
<table><thead><tr><th class="name" scope="col">Engine</th>{headings}</tr></thead>
<tbody>{body}</tbody></table></div></article></section>"""


def raw(rows, concurrent):
    values = []
    for row in rows:
        label = LABELS[row["engine"]]
        if concurrent:
            label += f' · {row["level"]} clients'
        for b in row["blocks"] if concurrent else [row]:
            suffix = f' · Block {b["repeat"] + 1} · {b["elapsed_ns"]/1e6:,.3f} ms total' if concurrent else ""
            values.append(f'<b>{label}{suffix}</b><samp>' +
                          " &nbsp; ".join(f"{v:.6f}" for v in b["raw_ms"]) + "</samp>")
    return '<details><summary>Individual times in ms</summary><div>' + "".join(values) + "</div></details>"


def table(work, rows, concurrent=False):
    fields = {"median_ms": "Median", "p95_ms": "p95", "p99_ms": "p99"}
    if concurrent:
        fields = {"jobs_per_sec": "Jobs/s", **fields}
    heading = ("<th>Clients</th>" if concurrent else "") + '<th class="name">Engine</th>'
    heading += "".join(f'<th>{h}</th>' for h in fields.values())
    body = []
    for level in sorted({r.get("level", 0) for r in rows}):
        group = [r for r in rows if r.get("level", 0) == level]
        group.sort(key=lambda r: -r["jobs_per_sec"] if concurrent else r["median_ms"])
        for row in group:
            cells = [f"<td>{level}</td>"] if concurrent else []
            cells.append(f'<th class="name" scope="row">{LABELS[row["engine"]]}</th>')
            for metric in fields:
                rate = metric == "jobs_per_sec"
                value = row[metric]
                best = (max if rate else min)(r[metric] for r in group)
                number = f"{value:,.1f}" if rate else f"{value:,.3f}"
                if len(group) > 1 and value == best:
                    number = f'<strong>{number}</strong>'
                cells.append(f"<td>{number}</td>")
            body.append("<tr>" + "".join(cells) + "</tr>")
    return f"""<article><h3>{TITLES[work]}</h3><div class="scroll" tabindex="0">
<table><thead><tr>{heading}</tr></thead><tbody>{''.join(body)}</tbody></table></div>
{raw(rows, concurrent)}</article>"""


def render(directory, environment):
    data, serial, rates, digest, start = load(directory)
    host = data["host"]
    engines = data["engines"]
    versions = " &nbsp; / &nbsp; ".join(f"{LABELS[k]} {escape(str(v['version']))}" for k, v in engines.items())
    scope = ("Bold green marks the best value in each column at the same client count. "
             "Lower times and higher rates are better." if len(engines) > 1 else
             "Only Bolt ran in this trial. These figures cannot establish a lead over other engines.")
    cards = "".join(highlights(work, serial, rates) for work in WORKLOADS)
    comparison = ""
    for method, description in [
            ("API", "One client per engine calls create, start, wait and remove over a Unix socket. "
                    "Engine order rotates. The client checks the exit status without collecting output."),
            ("CLI", "The timer includes process startup and output capture with removal requested. "
                    "The client verifies the shell token. Engine and workload order is shuffled.")]:
        panels = "".join(table(w, serial[method][w]) for w in WORKLOADS)
        comparison += f"<section><h2>{method} latency <small>ms</small></h2><p>{description}</p><div class='pair'>{panels}</div></section>"
    matrix = "".join(table(w, rates[w], True) for w in WORKLOADS)
    css = Path(__file__).with_suffix(".css").read_text(encoding="utf-8")
    n, warmups, repeats = data["runs"], data["warmups_per_worker"], data["repeats"]
    return f"""<!doctype html><html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>Bolt | Container launch to removal</title><style>{css}</style></head><body><main>
<header><div class="brand"><b><svg width="20" height="23" viewBox="0 0 20 23" aria-hidden="true">
<path fill="currentColor" d="M11 0 0 13h8l-1 10L20 8h-9l3-8z"/></svg> Bolt</b>
<span>Performance report &nbsp; / &nbsp; {escape(start[:10])} UTC</span></div>
<h1>Container launch to removal</h1>
<p class="meta">{escape(environment)} &nbsp; · &nbsp; {escape(host['arch'])} &nbsp; · &nbsp; {int(host['cpus'])} logical CPUs</p>
<p>{versions}</p></header>
<section><h2>Lowest medians and peak throughput</h2>
<p>{scope} Peak rate is the highest aggregate result across the tested client counts.</p>
<div class="pair highlights">{cards}</div></section>
{matched_results(serial, rates, engines)}
<p class="note">Each serial row covers {n:,} jobs after {warmups} warmups. The no-op runs <code>/bin/true</code>.
The shell job checks for a clean filesystem, writes a unique token, reads it back and verifies the value.</p>
{comparison}
<section><h2>Concurrent API <small>jobs/s and ms</small></h2>
<p>Each row covers {repeats} measured blocks of {n:,} jobs, with {warmups} warmups per client before each block.
Each client starts a new job after the previous removal. Only one engine runs at a time.</p>
<div class="pair">{matrix}</div></section>
<footer><h2>How to read this trial</h2>
<p>The client counts completed jobs and divides by the sum of block durations. Each block starts when clients
are released together and ends after the final removal. Percentiles use nearest rank across individual jobs.
Small samples make p95 and p99 sensitive to a single slow job.</p>
<p>All jobs use the same cached Alpine layer with external networking disabled. The engines provide different features
and controls. These figures exclude daemon startup, image pulls, prewarmed dispatch and real service readiness.
Host load, virtualization and client scheduling can change the results.</p>
<p>Started {escape(start)} &nbsp; · &nbsp; Linux {escape(host['kernel'])} &nbsp; · &nbsp; Python {escape(host['python'])}</p>
<p>Bolt executable SHA-256 <code>{digest}</code><br>
Image layer <code>{escape(engines['bolt']['diff_ids'][0])}</code></p></footer>
</main></body></html>"""


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--environment", default="Linux host", help="describe the host or guest")
    args = parser.parse_args(argv)
    output = args.directory / "Bolt-benchmarks.html"
    output.write_text(render(args.directory, args.environment), encoding="utf-8")
    print(output)


if __name__ == "__main__":
    main()

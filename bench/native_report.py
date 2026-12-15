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
    from .host_info import tunnel_policy
    from .api_control import API, IMAGE, WORKLOADS
    from .throughput import summary
    from .throughput_report import LABELS
else:
    from host_info import tunnel_policy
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


def serial_stats(engine, values, count):
    ordered = sorted(samples(values, count))
    return dict(engine=engine, median_ms=statistics.median(ordered),
                p95_ms=ordered[math.ceil(count * .95) - 1],
                p99_ms=ordered[math.ceil(count * .99) - 1], raw_ms=values)


def serial_row(engine, values, expected, count):
    row = serial_stats(engine, values, count)
    check(expected["status"] == "ok" and math.isclose(expected["median_ms"], row["median_ms"])
          and math.isclose(expected["p95_ms"], row["p95_ms"]), "serial summary disagrees with samples")
    return row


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
    for data in (matrix, cli, *api.values()):
        tunnel_policy(data["host"])  # Reject invalid values, including JSON booleans.
        check(data["host"] == matrix["host"], "host mismatch")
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
    check(all(b["engine"] in names and b["workload"] in WORKLOADS for b in cli["batches"]),
          "unexpected CLI batch")
    serial = {"API": {}, "CLI": {}}
    for work, data in api.items():
        check(len(data["iterations"]) == len(names) * count, "wrong number of API samples")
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
    matrix["clients"] = {name: cli["engines"][name].get("client") for name in names}
    return matrix, serial, rates, digest, api["true"]["utc"]


def combine(trials):
    """Pool observations only after validating every individual trial with load()."""
    check(trials, "missing trial")
    if len(trials) == 1:
        return trials[0]
    first, _, _, digest, start = trials[0]
    names = first["selected"]
    fields = ("host", "runs", "levels", "repeats", "warmups_per_worker", "selected", "clients")
    nonces = set()
    for data, _, _, binary, _ in trials:
        check(binary == digest and all(data[f] == first[f] for f in fields),
              "different host, clients, Bolt binary or run settings")
        for name in names:
            # Each daemon launch gets its own temporary socket.
            check(all(data["engines"][name].get(k) == first["engines"][name].get(k)
                      for k in ("version", "api_version", "image_id", "diff_ids")),
                  "different engine versions or images")
        check(isinstance(data.get("nonce"), str) and data["nonce"] and data["nonce"] not in nonces,
              "missing or repeated trial nonce")
        nonces.add(data["nonce"])

    serial = {"API": {}, "CLI": {}}
    rates = {w: [] for w in WORKLOADS}
    count = first["runs"] * len(trials)
    for work in WORKLOADS:
        for method in serial:
            serial[method][work] = []
            for name in names:
                values = [v for _, rows, _, _, _ in trials for row in rows[method][work]
                          if row["engine"] == name for v in row["raw_ms"]]
                serial[method][work].append(serial_stats(name, values, count))
        for level in first["levels"]:
            for name in names:
                blocks = [block for _, _, rows, _, _ in trials for row in rows[work]
                          if row["engine"] == name and row["level"] == level for block in row["blocks"]]
                numbered = [dict(block, repeat=i) for i, block in enumerate(blocks)]
                rates[work].append(dict(summary(numbered), engine=name, level=level, blocks=numbered))
    # Return only metadata common to all trials. Original block IDs stay in each JSON file.
    info = {key: first[key] for key in (*fields, "engines")}
    return info, serial, rates, digest, start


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


def metric_groups(serial, rates):
    single = [rows for workloads in serial.values() for rows in workloads.values()]
    matrix = [[r for r in rows if r["level"] == level]
              for rows in rates.values() for level in sorted({r["level"] for r in rows})]
    latency = single + matrix
    metrics = [("Median", "median_ms", latency, min), ("p95", "p95_ms", latency, min),
               ("p99", "p99_ms", latency, min), ("Throughput", "jobs_per_sec", matrix, max)]
    return single, matrix, metrics


def trial_breakdown(trials):
    """Keep intermittent losses visible beside a pooled result."""
    if len(trials) < 2 or len(trials[0][0]["engines"]) < 2:
        return ""
    rows = []
    for index, (_, serial, rates, _, start) in enumerate(trials, 1):
        _, _, metrics = metric_groups(serial, rates)
        counts = []
        for _, key, groups, best in metrics:
            wins = 0
            for group in groups:
                bolt = next(r[key] for r in group if r["engine"] == "bolt")
                peer = best(r[key] for r in group if r["engine"] != "bolt")
                wins += int(bolt != peer and best(bolt, peer) == bolt)
            counts.append(f"<td>{wins} / {len(groups)}</td>")
        rows.append(f'<tr><th class="name" scope="row">{index} · {escape(start)}</th>'
                    + "".join(counts) + '</tr>')
    return f"""<section><h2>Bolt in each trial</h2>
<p>Only outright wins over all other engines count here. A brief stall can affect a single
trial’s p99 even when Bolt leads across the combined samples.</p>
<article class="standings"><div class="scroll"><table><thead><tr>
<th class="name" scope="col">Trial and start time</th>
<th scope="col">Median</th><th scope="col">p95</th><th scope="col">p99</th><th scope="col">Throughput</th>
</tr></thead><tbody>{"".join(rows)}</tbody></table></div></article></section>"""


def comparisons(serial, rates, peer):
    """Yield the per-metric gaps without rounding or pooling client counts."""
    for work, title in TITLES.items():
        groups = [(f"{method} serial", rows[work]) for method, rows in serial.items()]
        for level in sorted({r["level"] for r in rates[work]}):
            groups.append((f"API clients={level}", [r for r in rates[work] if r["level"] == level]))
        for label, rows in groups:
            by_engine = {r["engine"]: r for r in rows}
            bolt, other = by_engine["bolt"], by_engine[peer]
            for key in ("median_ms", "p95_ms", "p99_ms", "jobs_per_sec"):
                if key == "jobs_per_sec" and "level" not in bolt:
                    continue
                a, b = bolt[key], other[key]
                ahead = a > b if key == "jobs_per_sec" else a < b
                yield f"{title} {label} {key}", a, b, ahead


def omission_check(trials):
    """Show the effect of one whole guest on the combined comparison."""
    if len(trials) < 3 or len(trials[0][0]["engines"]) < 2:
        return ""
    body = []
    peers = [e for e in trials[0][0]["engines"] if e != "bolt"]
    for i in range(len(trials)):
        _, serial, rates, _, _ = combine(trials[:i] + trials[i + 1:])
        cells = []
        for peer in peers:
            matches = list(comparisons(serial, rates, peer))
            wins = sum(ahead for _, _, _, ahead in matches)
            cells.append(f"<td>{wins} / {len(matches)}</td>")
        body.append(f'<tr><th class="name" scope="row">Trial {i + 1}</th>{"".join(cells)}</tr>')
    headings = "".join(f'<th scope="col">vs {LABELS[e]}</th>' for e in peers)
    return f"""<section><h2>What changes if one trial is left out?</h2>
<p>Each row counts Bolt’s strict wins after recalculating rates and percentiles from the
other {len(trials) - 1} trials. These checks reuse the same jobs. They show sensitivity
to one run and cannot establish performance on another machine.</p>
<article class="standings"><div class="scroll" tabindex="0"><table>
<thead><tr><th class="name" scope="col">Trial left out</th>{headings}</tr></thead>
<tbody>{"".join(body)}</tbody></table></div></article></section>"""


def matched_results(serial, rates, engines):
    """Count first places separately for each metric and matched workload."""
    if len(engines) < 2:
        return ""
    single, matrix, metrics = metric_groups(serial, rates)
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


def render(directory, environment, additional=()):
    trials = [load(d) for d in (directory, *additional)]
    data, serial, rates, digest, start = combine(trials)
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
        if method == "CLI":
            clients = [f"{LABELS[e]} · {escape(v)}" for e, v in data.get("clients", {}).items()
                       if isinstance(v, str) and v]
            if clients:
                description += " Client versions by engine are " + " / ".join(clients) + "."
        panels = "".join(table(w, serial[method][w]) for w in WORKLOADS)
        comparison += f"<section><h2>{method} latency <small>ms</small></h2><p>{description}</p><div class='pair'>{panels}</div></section>"
    matrix = "".join(table(w, rates[w], True) for w in WORKLOADS)
    css = Path(__file__).with_suffix(".css").read_text(encoding="utf-8")
    n, warmups, repeats = data["runs"], data["warmups_per_worker"], data["repeats"]
    policy = tunnel_policy(host)
    note = f'<p>{escape(policy)}</p>' if policy else ""
    if additional:
        note += (f'<p>Combined {len(trials)} trials. Each trial used {n} jobs per serial row and '
                 f'{repeats} blocks per API row, with its own warmups. Percentiles use all samples. '
                 'Rates use total jobs divided by total measured time.</p>')
    return f"""<!doctype html><html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>Bolt | Container launch to removal</title><style>{css}</style></head><body><main>
<header><div class="brand"><b><svg width="20" height="23" viewBox="0 0 20 23" aria-hidden="true">
<path fill="currentColor" d="M11 0 0 13h8l-1 10L20 8h-9l3-8z"/></svg> Bolt</b>
<span>Performance report &nbsp; / &nbsp; {escape(start[:10])} UTC</span></div>
<h1>Container launch to removal</h1>
<p class="meta">{escape(environment)} &nbsp; · &nbsp; Linux {escape(host['kernel'])} &nbsp; · &nbsp; {escape(host['arch'])} &nbsp; · &nbsp; {int(host['cpus'])} logical CPUs</p>
<p>{versions}</p>{note}</header>
<section><h2>Lowest medians and peak throughput</h2>
<p>{scope} Peak rate is the highest aggregate result across the tested client counts.</p>
<div class="pair highlights">{cards}</div></section>
{matched_results(serial, rates, engines)}
{trial_breakdown(trials)}
{omission_check(trials)}
<p class="note">Each serial row covers {n:,} jobs per trial after {warmups} warmups. The no-op runs <code>/bin/true</code>.
The shell job checks that the target file is absent, writes a unique token, reads it back and verifies the value.</p>
{comparison}
<section><h2>Concurrent API <small>jobs/s and ms</small></h2>
<p>Each row covers {repeats} measured blocks of {n:,} jobs per trial, with {warmups} warmups per client before each block.
Each client starts a new job after the previous removal. Only one engine runs at a time.</p>
<div class="pair">{matrix}</div></section>
<footer><h2>How to read this trial</h2>
<p>The client counts completed jobs and divides by the sum of block durations. Each block starts when clients
are released together and ends after the final removal acknowledgement. The p95 and p99 columns use nearest rank across individual jobs.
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
    parser.add_argument("--combine", nargs="+", type=Path, default=[],
                        help="additional independent report directories from the same configuration")
    parser.add_argument("--output", type=Path, help="destination HTML file (required with --combine)")
    args = parser.parse_args(argv)
    if args.combine and not args.output:
        parser.error("--combine requires a separate --output HTML file")
    output = args.output or args.directory / "Bolt-benchmarks.html"
    if output.suffix.lower() != ".html":
        parser.error("output must be an HTML file")
    if args.combine and any(output.resolve() == (d / "Bolt-benchmarks.html").resolve()
                            for d in (args.directory, *args.combine)):
        parser.error("keep the individual reports when combining trials")
    output.write_text(render(args.directory, args.environment, args.combine), encoding="utf-8")
    print(output)


if __name__ == "__main__":
    main()

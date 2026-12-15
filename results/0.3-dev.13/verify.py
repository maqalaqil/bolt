#!/usr/bin/env python3
"""Recalculate the published scores locally. No container engines or network needed."""
import hashlib
import json
from pathlib import Path
import sys

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parents[1]))
from bench import check_lead, check_sustained, native_report, throughput

METRICS = check_sustained.METRICS


def verify(condition, message):
    if not condition:
        raise ValueError(message)


def read(path):
    return json.loads(path.read_text(encoding="utf-8"))


def manifest(directory):
    lines = (directory / "SHA256SUMS").read_text(encoding="utf-8").splitlines()
    expected = {}
    for line in lines:
        digest, name = line.split("  ", 1)
        verify(name not in expected, f"duplicate checksum for {name}")
        expected[name] = digest
    actual = {p.relative_to(directory).as_posix(): hashlib.sha256(p.read_bytes()).hexdigest()
              for p in directory.rglob("*") if p.is_file() and p != directory / "SHA256SUMS"
              and "__pycache__" not in p.parts}
    verify(actual == expected, f"file list or checksum mismatch in {directory.name}")


def short_jobs():
    directory = HERE / "stock"
    manifest(directory)
    setup, report = read(directory / "setup.json"), read(directory / "summary.json")
    trials = [native_report.load(directory / f"trial-{i}") for i in (1, 2, 3)]
    verify(all(t[3] == setup["bolt_sha256"] for t in trials), "mismatched Bolt executable")
    verify(len(setup["trials"]) == 3 and report["total_timed_jobs"] == 25200, "wrong trial count")
    for peer in ("kiri", "docker"):
        expected = {}
        for sample, comparisons in check_lead.repeatability(trials, peer):
            rows = [dict(metric=name, bolt=a, peer=b, bolt_ahead=ok) for name, a, b, ok in comparisons]
            verify(len(rows) == 44, f"{peer} {sample} has missing rows")
            expected[sample] = dict(total=len(rows), wins=sum(r["bolt_ahead"] for r in rows),
                                    comparisons=rows)
        verify(expected == report["peers"][peer], f"short-job result differs for {peer}")
        print(f"Short jobs vs {peer} · {expected['Combined']['wins']}/44, all subsets verified")
    return setup


def aggregate(blocks):
    row = throughput.summary(blocks)
    del row["block_jobs_per_sec"]
    row["elapsed_ns"] = sum(b["elapsed_ns"] for b in blocks)
    row["max_ms"] = max(max(b["raw_ms"]) for b in blocks)
    return row


def sustained(setup):
    directory = HERE / "stress"
    manifest(directory)
    report = read(directory / "summary.json")
    verify(report["builds"]["dev13"]["bolt_sha256"] == setup["bolt_sha256"]
           and report["builds"]["dev13"]["source_commit"] == setup["source_commit"],
           "short and sustained trials used different builds")
    groups = {}
    for build in ("dev12", "dev13"):
        paths = [directory / f"pair-{i}" / build for i in (1, 2, 3)]
        verify(all(read(p / "setup.json")["bolt_sha256"] == report["builds"][build]["bolt_sha256"]
                   for p in paths), f"unexpected binary for {build}")
        for label, blocks in check_sustained.samples(paths, "kiri"):
            name = label.replace("Combined", "Pooled").replace("Guest", "Pair").replace("guest", "pair")
            groups.setdefault(name, {})[build] = {
                engine: {f"{work}-{level}": aggregate([b[engine, work, level] for b in blocks])
                         for work, level in check_sustained.CELLS}
                for engine in ("bolt", "kiri")
            }
    verify(groups.keys() == report["samples"].keys(), "missing or extra sustained samples")
    for name, data in groups.items():
        sample = report["samples"][name]
        verify(sample["metrics"] == data, f"raw and published timings differ in {name}")
        for scenario, keys in report["comparison_keys"].items():
            a, b = [data[build][engine] for build, engine in
                    (keys[key].split("/") for key in ("first", "reference"))]
            wins = {m: sum(a[c][m] > b[c][m] if m == "jobs_per_sec" else a[c][m] < b[c][m]
                           for c in a) for m in METRICS}
            ties = {m: sum(a[c][m] == b[c][m] for c in a) for m in METRICS}
            delta = {c: {m: 100 * (a[c][m] / b[c][m] - 1) for m in METRICS} for c in a}
            verify(sample["comparisons"][scenario] ==
                   dict(strict_leads=wins, ties=ties, change_percent=delta), f"{name} {scenario} differs")
        if name == "Pooled":
            print("Sustained vs kiri ·", sample["comparisons"]["dev13_vs_kiri"]["strict_leads"])


def sustained_docker(setup):
    directory = HERE / "docker-stress"
    manifest(directory)
    config = read(directory / "setup.json")
    for key in ("kernel_sha256", "bolt_sha256", "docker_archive_sha256", "source_commit"):
        verify(config[key] == setup[key], f"Docker guest differs in {key}")
    raw = list(check_sustained.samples([directory], "docker"))[0][1]
    summary = read(directory / "summary.json")
    expected = []
    for (engine, work, level), block in raw[0].items():
        expected.append(dict(engine=engine, workload=work, level=level, max_ms=max(block["raw_ms"]),
                             **throughput.summary([block])))
    verify(len(summary) == len(expected) and all(r in summary for r in expected),
           "Docker guest summary differs")
    report = read(directory / "comparisons.json")
    rows = [dict(command=w, clients=n, metric=m, bolt=a, docker=b, bolt_ahead=won)
            for w, n, m, a, b, won in check_sustained.comparisons(raw, "docker")]
    leads = {m: sum(r["bolt_ahead"] for r in rows if r["metric"] == m) for m in METRICS}
    verify(rows == report["comparisons"] and leads == report["strict_leads"],
           "Docker guest comparisons differ")
    print("Sustained vs docker · one guest ·", leads)


if __name__ == "__main__":
    config = short_jobs()
    sustained(config)
    sustained_docker(config)

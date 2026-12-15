#!/usr/bin/env python3
"""Recalculate the published scores locally. No container engines or network needed."""
import argparse
from datetime import datetime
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


def verify_matrix(data, setup, engines, repeats):
    """Check actual engine versions, image layer and every timed block's order."""
    verify(data["selected"] == engines and set(data["engines"]) == set(engines)
           and data["levels"] == [1, 2, 4, 8] and data["repeats"] == repeats
           and data["warmups_per_worker"] == 5, "unexpected benchmark configuration")
    for name in engines:
        record = data["engines"][name]
        verify(record["version"] == setup["versions"][name]
               and record["diff_ids"] == [
                   "sha256:2ba6e0c6091bbf5f0d106ec673cfd4cd0fa5911f75f632ea149b3a81e4dad65d"
               ], f"unexpected {name} engine or Alpine layer")
    expected = []
    for i, clients in enumerate(data["levels"]):
        for j, job in enumerate(("true", "shell")):
            for repeat in range(repeats):
                offset = (i + j + repeat) % len(engines)
                expected.extend((clients, job, repeat, name)
                                for name in engines[offset:] + engines[:offset])
    observed = [(b["level"], b["workload"], b["repeat"], b["engine"]) for b in data["blocks"]]
    verify(observed == expected, "unexpected workload order")


def short_jobs(misses):
    directory = HERE / "stock"
    manifest(directory)
    setup, report = read(directory / "setup.json"), read(directory / "summary.json")
    verify(setup["source_commit"] == "8df714a7eced9b55c4661c3f708013360c318a38"
           and setup["bolt_sha256"] == "fdd40764825e36df393629895b2dc91ae6a0d7c93150deae7f09409c9cb50ea7"
           and setup["kernel_sha256"] == "b173cdaca283c3534b0cba66be0f950e3ce2ccda2ca6e8e1db1b7b440461aed8",
           "different engine build, source revision or kernel")
    trials = [native_report.load(directory / f"trial-{i}") for i in (1, 2, 3)]
    verify(all(t[3] == setup["bolt_sha256"] for t in trials), "mismatched Bolt executable")
    verify(len(setup["trials"]) == 3 and report["total_timed_jobs"] == 25200, "wrong trial count")
    verify(setup["additional_boot_option"] is None and setup["levels"] == [1, 2, 4, 8]
           and setup["versions"] == {"bolt": "0.3.0-dev.17", "kiri": "0.3.3", "docker": "29.10.2"},
           "unexpected short-job setup")
    for index, (trial, meta) in enumerate(zip(trials, setup["trials"]), 1):
        data, _, _, _, start = trial
        verify_matrix(data, setup, ["bolt", "docker", "kiri"], 3)
        verify(meta["trial"] == index and meta["start_utc"] == start
               and data["nonce"] == meta["throughput_nonce"]
               and data["runs"] == 100 and data["repeats"] == 3
               and data["selected"] == ["bolt", "docker", "kiri"]
               and meta["jobs"] == 8400, f"unexpected short trial {index}")
    for peer in ("kiri", "docker"):
        expected = {}
        for sample, comparisons in check_lead.repeatability(trials, peer):
            rows = [dict(metric=name, bolt=a, peer=b, bolt_ahead=ok) for name, a, b, ok in comparisons]
            verify(len(rows) == 44, f"{peer} {sample} has missing rows")
            misses.extend((peer, sample, row["metric"], row["bolt"], row["peer"])
                          for row in rows if not row["bolt_ahead"])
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


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def sustained(setup, peer, folder, misses):
    directory = HERE / folder
    manifest(directory)
    config = read(directory / "setup.json")
    report = read(directory / "summary.json")
    for key in ("kernel_sha256", "bolt_sha256", "kiri_sha256", "docker_archive_sha256", "source_commit"):
        verify(setup[key] == config[key], f"{peer} guest differs in {key}")
    for name, expected in setup["versions"].items():
        verify(config[name + "_version"] == expected, f"inconsistent {name} version")
    verify(config["throughput_sha256"] == setup["script_sha256"]["bench/throughput.py"]
           and config["guest_wrapper_sha256"] == digest(directory / "guest_measure.py"),
           "unexpected measurement scripts")
    verify(report["peer"] == peer and report["total_timed_jobs"] == 57600
           and report["jobs_per_engine"] == 28800 and len(report["guests"]) == 3,
           f"incomplete {peer} series")
    paths = [directory / f"trial-{i}" for i in (1, 2, 3)]
    groups = dict(check_sustained.samples(paths, peer))
    verify(len(groups) == 7 and groups.keys() == report["samples"].keys(),
           f"missing or extra {peer} sample")
    for index, (path, meta) in enumerate(zip(paths, report["guests"]), 1):
        data = read(path / "throughput.json")
        verify_matrix(data, setup, ["bolt", peer], 1)
        verify(read(path / "setup.json") == config and meta["nonce"] == data["nonce"]
               and meta["start_utc"] == data["utc"] and meta["timed_jobs"] == 19200
               and meta["bolt_sha256"] == config["bolt_sha256"], f"unexpected {peer} trial {index}")
        for name in ("setup.json", "summary.json", "throughput.json", "throughput.html"):
            verify(meta["files"][name] == digest(path / name), f"{path.name} {name} hash mismatch")
        blocks = data["blocks"]
        verify(min(b["idle_ns"] for b in blocks) == meta["min_idle_ns"] >= 500_000_000
               and all(b["bolt_idle"]["network_fds"] == 0 for b in blocks)
               and sum(b["elapsed_ns"] for b in blocks) == meta["measured_ns"],
               f"incorrect idle or measured time in {peer} {index}")
        expected = [dict(engine=b["engine"], workload=b["workload"], level=b["level"],
                         max_ms=max(b["raw_ms"]), **throughput.summary([b])) for b in blocks]
        verify(read(path / "summary.json") == expected, f"{peer} {index} block summary differs")
    for label, blocks in groups.items():
        numbers = [i for i, guest in enumerate(groups["Combined"], 1) if guest in blocks]
        metrics = {
            engine: {f"{work}-{level}": aggregate([b[engine, work, level] for b in blocks])
                     for work, level in check_sustained.CELLS}
            for engine in ("bolt", peer)
        }
        rows = [dict(command=w, clients=n, metric=m, bolt=a, peer=b, bolt_ahead=won)
                for w, n, m, a, b, won in check_sustained.comparisons(blocks, peer)]
        misses.extend((peer, label, f'{r["command"]} {r["clients"]} clients {r["metric"]}',
                       r["bolt"], r["peer"]) for r in rows if not r["bolt_ahead"])
        leads = {m: sum(r["bolt_ahead"] for r in rows if r["metric"] == m) for m in METRICS}
        ties = {m: sum(r["bolt"] == r["peer"] for r in rows if r["metric"] == m) for m in METRICS}
        verify(len(rows) == 40 and report["samples"][label] ==
               dict(included_guests=numbers, strict_leads=leads, ties=ties, metrics=metrics,
                    comparisons=rows), f"raw and published results differ for {peer} {label}")
        if label == "Combined":
            print(f"Sustained vs {peer} · {sum(leads.values())}/40, including maxima · {leads}")
    return [(g["start_utc"], g["nonce"]) for g in report["guests"]]


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--strict", action="store_true", help="fail on any tie or loss in any subset")
    args = parser.parse_args()
    misses = []
    schedule_path = HERE / "schedule.json"
    verify(digest(schedule_path) == "a8ccba0fcc834d8b7dbae53bd0e8ffbf9e053bbb659f88479cdad0442e37a7d2",
           "unexpected guest plan or launcher hashes")
    plan = read(schedule_path)
    stock = short_jobs(misses)
    for field in ("bolt_sha256", "kernel_sha256", "source_commit"):
        verify(stock[field] == plan[field], f"schedule differs in {field}")
    for folder in ("stress", "docker-stress"):
        verify(read(HERE / folder / "setup.json")["driver_sha256"] == plan["driver_sha256"],
               f"{folder} used a different benchmark driver")
    series = {
        "short": [(t["start_utc"], t["throughput_nonce"]) for t in stock["trials"]],
        "kiri": sustained(stock, "kiri", "stress", misses),
        "docker": sustained(stock, "docker", "docker-stress", misses),
    }
    schedule = (("short", "kiri", "docker"), ("kiri", "docker", "short"), ("docker", "short", "kiri"))
    order = [f"{'stock' if name == 'short' else name}-{i}"
             for i, group in enumerate(schedule, 1) for name in group]
    verify(order == plan["order"], "unexpected series order")
    runs = [series[name][i] for i, order in enumerate(schedule) for name in order]
    starts = [datetime.fromisoformat(time.replace("Z", "+00:00")) for time, _ in runs]
    verify(sorted(starts) == starts and len(set(starts)) == len({nonce for _, nonce in runs}) == 9,
           "duplicated or out-of-order guest")
    print("Verified 140,400 timed jobs across 9 guests, including all single-guest and omission scores.")
    for peer, sample, metric, bolt, other in misses:
        print(f"{sample} · {metric} · Bolt {bolt} · {peer} {other}")
    if args.strict and misses:
        sys.exit(1)

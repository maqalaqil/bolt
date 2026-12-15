#!/usr/bin/env python3
"""Recompute the score from raw timings without importing Bolt's benchmark code.

Run this file directly to check its own directory, or pass a results directory
using the same nine-guest format. Use verify.py for provenance and hashes.
"""
from collections import defaultdict
from itertools import product
import json
import math
from pathlib import Path
import sys

WORK = {"true": "No-op", "shell": "Shell check"}
LEVELS = [1, 2, 4, 8]
IDS = [1, 2, 3]
METRICS = ("median_ms", "p95_ms", "p99_ms", "jobs_per_sec", "max_ms")


def require(ok, what):
    if not ok:
        raise ValueError(what)


def read(path):
    return json.loads(path.read_text())


def load_trial(path, engines, short):
    runs, repeats = (100, 3) if short else (1200, 1)
    d = read(path / "throughput.json")
    require(d["complete"] is True and d["selected"] == engines and d["levels"] == LEVELS
            and d["runs"] == runs and d["repeats"] == repeats and d["warmups_per_worker"] == 5, path)
    blocks = defaultdict(list)
    unseen = set(product(engines, WORK, LEVELS, range(repeats)))
    for b in d["blocks"]:
        key = b["engine"], b["workload"], b["level"]
        unseen.remove((*key, b["repeat"]))
        require(len(b["raw_ms"]) == runs and b["elapsed_ns"] > 0, (path, key))
        blocks[key].append((b["raw_ms"], b["elapsed_ns"]))
    require(not unseen, (path, unseen))
    if short:
        for job, filename in [("true", "api.json"), ("shell", "api-shell.json")]:
            api = read(path / filename)
            require(api["complete"] is True and api["runs"] == 100 and api["warmups"] == 5
                    and api["workload"] == job, (path, job))
            unseen = set(product(engines, range(100)))
            for it in api["iterations"]:
                unseen.remove((it["engine"], it["round"]))
                blocks[it["engine"], job, "API"].append(([it["elapsed_ms"]], 0))
            require(not unseen, (path, unseen))
        cli = read(path / "cli.json")
        require(cli["complete"] is True and cli["options"]["runs"] == 100
                and cli["options"]["warmups"] == 5, path)
        unseen = set(product(engines, WORK, range(100)))
        for b in cli["batches"]:
            unseen.remove((b["engine"], b["workload"], b["first"]))
            ns, = b["latencies_ns"]
            require(0 < ns <= b["elapsed_ns"], (path, ns))
            blocks[b["engine"], b["workload"], "CLI"].append(([ns / 1_000_000], 0))
        require(not unseen, (path, unseen))
    require(all(math.isfinite(x) and x > 0 for group in blocks.values() for xs, _ in group for x in xs), path)
    require(sum(len(xs) for group in blocks.values() for xs, _ in group) == (8400 if short else 19200), path)
    return blocks, d["nonce"]


def stats(pieces):
    values = sorted(x for v, _ in pieces for x in v)
    n = len(values)
    ns = sum(t for _, t in pieces)
    # Middle-pair median, nearest-rank percentiles, ratio of totals for throughput.
    row = dict(count=n, elapsed_ns=ns, median_ms=(values[(n - 1)//2] + values[n//2]) / 2,
               p95_ms=values[(95*n - 1)//100], p99_ms=values[(99*n - 1)//100], max_ms=values[-1])
    if ns:
        row["jobs_per_sec"] = n * 1_000_000_000 / ns
    return row


def same(a, b):
    return a == b or math.isclose(a, b, rel_tol=1e-14, abs_tol=1e-15)


def audit(path, peers, short):
    file = read(path / "summary.json")
    engines = ["bolt", *peers]
    trials = [load_trial(path / f"trial-{i}", engines, short) for i in IDS]
    jobs = 25200 if short else 57600
    require(file["total_timed_jobs"] == jobs and file["jobs_per_engine"] == jobs//len(engines), path)
    require(set(file["peers"]) == set(peers) if short else file["peer"] == peers[0], path)
    noun = "trial" if short else "guest"
    sets = {"Combined": IDS, **{f"{noun.title()} {i}": [i] for i in IDS},
            **{f"Omit {noun} {i}": [j for j in IDS if j != i] for i in IDS}}
    total = 44 if short else 40
    counts = {p: [] for p in peers}
    guest_wins = {p: defaultdict(int) for p in peers}
    for label, ids in sets.items():
        keys = list(product(engines, WORK, LEVELS + (["API", "CLI"] if short else [])))
        calc = {k: stats([b for i in ids for b in trials[i - 1][0][k]]) for k in keys}
        for peer in peers:
            report = file["peers"][peer] if short else file["samples"]
            require(set(report) == set(sets), (path, peer))
            data = report[label]
            rows = data["comparisons"]
            require(len(rows) == total, (path, label, peer))
            by_key = {(r["metric"] if short else (r["command"], r["clients"], r["metric"])): r for r in rows}
            wins = dict.fromkeys(METRICS, 0)
            ties = wins.copy()
            for work, level in product(WORK, LEVELS + (["API", "CLI"] if short else [])):
                if not short:
                    for eng in engines:
                        raw = calc[eng, work, level]
                        saved = data["metrics"][eng][f"{work}-{level}"]
                        require(raw.keys() == saved.keys() and all(same(raw[k], saved[k]) for k in raw),
                                (path, label, eng, work, level))
                serial = isinstance(level, str)
                kind = f"{level} serial" if serial else f"API clients={level}"
                for metric in METRICS[:3 if serial else 4 if short else 5]:
                    key = f"{WORK[work]} {kind} {metric}" if short else (work, level, metric)
                    row = by_key.pop(key)
                    a, b = (calc[e, work, level][metric] for e in ("bolt", peer))
                    won = a > b if metric == "jobs_per_sec" else a < b
                    require(same(a, row["bolt"]) and same(b, row["peer"]) and row["bolt_ahead"] is won,
                            (path, label, peer, key, a, b, row))
                    if len(ids) == 1:
                        guest_wins[peer][key] += won
                    wins[metric] += won
                    ties[metric] += a == b
            require(not by_key, (path, label, by_key.keys()))
            if short:
                require(data["wins"] == sum(wins.values()) and data["total"] == 44, (path, label))
            else:
                require(data["included_guests"] == ids and data["strict_leads"] == wins and data["ties"] == ties,
                        (path, label))
            counts[peer].append(sum(wins.values()))
    for peer, (whole, *rest) in counts.items():
        consistent = sum(n == 3 for n in guest_wins[peer].values())
        print(f"{path.name:13} {peer:6} {whole}/{total}   individual {rest[:3]}   "
              f"leave-one-out {rest[3:]}   won in all three {consistent}/{total}")
    if peers == ["kiri"]:
        for name in engines:
            over = [sum(t > 10 for times, _ in raw[name, "true", 1] for t in times)
                    for raw, _ in trials]
            print(f"{name} single-client no-op > 10 ms per guest {over}, total {sum(over)}/3600")
    return {nonce for _, nonce in trials}


if __name__ == "__main__":
    if len(sys.argv) > 2:
        sys.exit("usage: independent.py [RESULTS_DIR]")
    root = Path(sys.argv[1]) if len(sys.argv) == 2 else Path(__file__).resolve().parent
    nonces = audit(root / "stock", ["docker", "kiri"], True)
    nonces |= audit(root / "stress", ["kiri"], False)
    nonces |= audit(root / "docker-stress", ["docker"], False)
    require(len(nonces) == 9, "reused trial nonce")
    print("Matched all 1,176 paired comparisons across 140,400 observations and 9 distinct guests.")

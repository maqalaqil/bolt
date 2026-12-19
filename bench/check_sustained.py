#!/usr/bin/env python3
"""Recompute sustained results from raw paired-engine guest directories."""
import argparse
import json
import math
from pathlib import Path

if __package__:
    from .throughput import WORKLOADS, summary
else:
    from throughput import WORKLOADS, summary

CELLS = [(name, level) for name in ("true", "shell") for level in (1, 2, 4, 8)]
METRICS = ("jobs_per_sec", "median_ms", "p95_ms", "p99_ms", "max_ms")


def require(ok, reason):
    if not ok:
        raise ValueError(reason)


def read_guest(directory, peer):
    setup = json.loads((directory / "setup.json").read_text(encoding="utf-8"))
    data = json.loads((directory / "throughput.json").read_text(encoding="utf-8"))
    names = ["bolt", peer]
    require(data["complete"] is True and setup["engines"] == data["selected"] == names,
            "expected a complete two-engine guest")
    require(data["workloads"] == WORKLOADS and data["network"] == "none",
            "unexpected workload or network")
    for key, expected in {"levels": [1, 2, 4, 8], "runs": 1200, "repeats": 1,
                          "warmups_per_worker": 5}.items():
        require(setup[key] == data[key] == expected, f"incorrect {key}")
    require(setup["rest_ms"] == 500, "unexpected rest time")
    for key in ("bolt_sha256", "kernel_sha256", "throughput_sha256"):
        require(len(setup[key]) == 64, f"missing {key}")
    engines = {}
    for name in names:
        info = data["engines"][name]
        require(info["diff_ids"] == [setup["layer"]], f"wrong layer for {name}")
        engines[name] = {k: info[k] for k in ("version", "api_version", "diff_ids")}
    settings = setup, engines, data["host"], data["api"], data["method"], data["image"]
    blocks = {}
    for block in data["blocks"]:
        key = block["engine"], block["workload"], block["level"]
        require(key not in blocks and block["repeat"] == 0, f"duplicate block {key}")
        ms = block["raw_ms"]
        require(type(block["elapsed_ns"]) is int and block["elapsed_ns"] > 0
                and len(ms) == setup["runs"]
                and all(type(n) in (float, int) and math.isfinite(n) and n > 0 for n in ms),
                f"invalid timings for {key}")
        blocks[key] = block
    require(set(blocks) == {(e, w, n) for e in names for w, n in CELLS}, "incomplete matrix")
    return settings, data["nonce"], data["utc"], blocks


def samples(directories, peer):
    guests = [read_guest(path, peer) for path in directories]
    require(all(g[0] == guests[0][0] for g in guests), "different builds or guest settings")
    # Parallel runners can start in the same UTC second. Check the trial
    # identities and the actual samples independently of that coarse clock.
    nonces, observations = set(), set()
    for _, nonce, utc, measurements in guests:
        require(isinstance(utc, str) and utc.strip(), "missing guest timestamp")
        require(isinstance(nonce, str) and nonce.strip() and nonce not in nonces,
                "missing or repeated guest ID")
        nonces.add(nonce)
        sample = tuple(tuple(measurements[k]["raw_ms"]) for k in sorted(measurements))
        require(sample not in observations, "repeated guest observations")
        observations.add(sample)
    blocks = [guest[3] for guest in guests]
    yield "Combined", blocks
    if len(blocks) > 1:
        for i, guest in enumerate(blocks):
            yield f"Guest {i+1}", [guest]
    if len(blocks) >= 3:
        for i in range(len(blocks)):
            yield f"Omit guest {i+1}", blocks[:i] + blocks[i+1:]


def comparisons(blocks, peer):
    for work, level in CELLS:
        rows = []
        for name in ("bolt", peer):
            selected = [b[name, work, level] for b in blocks]
            row = summary(selected)
            row["max_ms"] = max(max(b["raw_ms"]) for b in selected)
            rows.append(row)
        for metric in METRICS:
            a, b = (r[metric] for r in rows)
            yield work, level, metric, a, b, a > b if metric == "jobs_per_sec" else a < b


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directories", nargs="+", type=Path)
    parser.add_argument("--peer", choices=("kiri", "docker"), required=True)
    parser.add_argument("--strict", action="store_true",
                        help="return 1 on any tie or loss, including maxima, individual guests and subsets")
    args = parser.parse_args(argv)
    failed = False
    try:
        print("Bolt vs", args.peer, "· strict leads out of 8 per column")
        print(f'{"Sample":15}', *(f"{m:>12}" for m in METRICS))
        for label, blocks in samples(args.directories, args.peer):
            rows = list(comparisons(blocks, args.peer))
            print(f"{label:15}", *(f"{sum(r[-1] for r in rows if r[2] == m):12}" for m in METRICS))
            for work, level, metric, a, b, ahead in rows:
                if not ahead:
                    failed = True
                    print(f"  {'Tie' if a == b else 'Behind'}  {work} clients={level} {metric}  Bolt {a}  {args.peer} {b}")
    except (KeyError, OSError, TypeError, ValueError, OverflowError) as exc:
        parser.error(str(exc))
    return int(args.strict and failed)


if __name__ == "__main__":
    raise SystemExit(main())

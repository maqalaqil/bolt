#!/usr/bin/env python3
"""Audit the post-dev.25 source build, scored trials, preflights and separate phase measurements."""
import argparse
from hashlib import sha256
import json
import math
from pathlib import Path
import runpy
import statistics
import sys

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
sys.path.insert(0, str(ROOT))
from bench import check_sustained, native_report
from bench.idle.quiet import idle

prior = runpy.run_path(str(ROOT / "results/0.3-dev.21-idle/verify.py"))
require, read = prior["require"], prior["read"]
independent = runpy.run_path(str(ROOT / "results/0.3-dev.21/independent.py"))
FOLDERS, VERSIONS = prior["FOLDERS"], prior["VERSIONS"]
COMMIT = "0319958e41a8ed380386e24abed46921056740e1"
HARNESS = COMMIT
VERSIONS = dict(VERSIONS, bolt="0.3.0-dev.25")
RUNS = {"fixed": "50460837018", "repeat": "50460840393", "paired": "50460843356"}
BINARY = "c7deb9c4e604cb40419da3df2bebeded11addd012480328eb1fbf423dd5875f1"
BASELINE = "f3927a94ce5d29b902de88a1d1c3fee3b08c94e489d813be90930b63afb18db6"
ARCHIVE = "8ffd3473176de56df7ddee31a33fed33c74bd4addcffebc947638c8ff9839646"
IMAGE = "20261213.219.1"
KERNEL = "6.8.0-1077-azure"
NOTES = "bab155f8b7ea5f8502038c0de0063f374bcd778577dea97c149126730887ae05"


def digest(path):
    return sha256(path.read_bytes()).hexdigest()


def preflight(path, group, series, i, filename="preflight.json"):
    p = read(path / filename)
    require(p["run"] == RUNS[group] and p["trial"] == i and p["series"] == series
            and p["build"] == "source"
            and p["commit"] == HARNESS and p["cpus"] == 4 and p["cpu"]["CPU part"], path)
    require(1 <= len(p["windows"]) <= 6, path)
    for n, window in enumerate(p["windows"], 1):
        observed = idle(window["before"], window["after"])
        require(window["seconds"] >= 30 and observed == window["idle"]
                and (observed >= .95) == (n == len(p["windows"])), path)
    if group == "fixed":
        require(p["image"] == IMAGE and p["kernel"] == KERNEL
                and p["kernel_notes_sha256"] == NOTES, path)
    hashes = [line.split()[0] for line in (path / "bolt.sha256").read_text().splitlines()]
    require(len(hashes) == (2 if group == "paired" else 1), path)
    if series == "phases":
        require(hashes[0] == BASELINE, path)
    require(hashes[-1] == BINARY, path)
    return p, hashes[-1]


def diagnostic(path, filename="phases.json", pairs=6, runs=1200):
    data = read(path / filename)
    require(data["fields_ns"] == ["total", "create", "start", "wait", "remove"], path)
    builds = ["dev.25", "source"]
    plan = [(i, name) for i in range(pairs) for name in builds[::1 if i % 2 == 0 else -1]]
    require([(b["pair"], b["build"]) for b in data["blocks"]] == plan, path)
    result = {}
    for build in builds:
        samples = []
        for b in data["blocks"]:
            if b["build"] != build:
                continue
            require(len(b["warmups"]) == 5 and len(b["samples"]) == runs, path)
            for row in b["warmups"] + b["samples"]:
                require(len(row) == 5 and all(type(n) is int and n > 0 for n in row)
                        and row[0] >= sum(row[1:]), path)
            samples.extend(b["samples"])
        result[build] = describe(samples)
    return result


def describe(samples):
    def stats(column):
        times = sorted(row[column] / 1e6 for row in samples)
        return dict(median=statistics.median(times), p99=times[math.ceil(len(times)*.99)-1],
                    maximum=max(times), over10=sum(t > 10 for t in times))
    slow = [row for row in samples if row[0] > 10_000_000]
    dominant = {label: sum(row[i] == max(row[1:]) for row in slow)
                for i, label in enumerate(("create", "start", "wait", "remove"), 1)}
    return dict(total=stats(0), start=stats(2), slowest_request_over10=dominant)


def trial(path, meta, binary, series):
    raw = read(path / "throughput.json")
    short = series == "short"
    engines = ["bolt", "docker", "kiri"] if short else ["bolt", series]
    observations, nonce = independent["load_trial"](path, engines, short)
    host = raw["host"]
    require(host["kernel"] == meta["kernel"] and host["cpus"] == 4
            and host["arch"] == "aarch64" and raw["network"] == "none", path)
    for name in engines:
        e = raw["engines"][name]
        require(e["version"] == VERSIONS[name] and e["diff_ids"] == [prior["LAYER"]], path)
    order = []
    for i, level in enumerate(raw["levels"]):
        for j, work in enumerate(("true", "shell")):
            for r in range(raw["repeats"]):
                n = (i+j+r) % len(engines)
                order.extend((e, work, level, r) for e in engines[n:]+engines[:n])
    require(order == [(b["engine"], b["workload"], b["level"], b["repeat"]) for b in raw["blocks"]], path)
    for b in raw["blocks"]:
        times, ns = b["raw_ms"], b["elapsed_ns"]
        require(max(times)*1e6 <= ns+1 and sum(times)*1e6 <= b["level"]*ns+len(times), path)
        if not short:
            require(b["idle_ns"] >= 500_000_000 and b["bolt_idle"]["network_fds"] == 0
                    and b["bolt_idle"]["fds"] <= b["bolt_before"]["fds"] + 1, path)
    if short:
        native_report.load(path)
    else:
        setup = read(path / "setup.json")
        require(setup["source_commit"] == COMMIT and setup["bolt_sha256"] == binary
                and setup["host"] == host and setup["layer"] == prior["LAYER"]
                and setup["kernel_sha256"] == meta["kernel_notes_sha256"], path)
        check_sustained.read_guest(path, series)
    return nonce, observations


def round_values(observations, series):
    """Recompute chart values from raw samples without pooling independent runners."""
    short = series == "short"
    peers = ("kiri", "docker") if short else (series,)
    measurements = {peer: {} for peer in peers}
    levels = independent["LEVELS"] + (["API", "CLI"] if short else [])
    for work, title in independent["WORK"].items():
        for level in levels:
            serial = isinstance(level, str)
            kind = f"{level} serial" if serial else f"API clients={level}"
            stats = {name: independent["stats"](observations[name, work, level])
                     for name in ("bolt", *peers)}
            for metric in independent["METRICS"][:3 if serial else 4 if short else 5]:
                for peer in peers:
                    label = (f"{title} {kind} {metric}" if short
                             else f"{work}-{level} {metric} {peer}")
                    measurements[peer][label] = [stats["bolt"][metric], stats[peer][metric]]
    return measurements


def compute(here):
    report = {}
    nonces = set()
    for group in RUNS:
        info = report[group] = {"machines": []}
        phases = group == "paired"
        if phases:
            info["diagnostics"] = []
        else:
            info["scores"] = {"kiri": [0]*3, "docker": [0]*3}
            info["target"] = []
            info["over10"] = {"bolt": 0, "kiri": 0}
            info["rounds"] = [{"kiri": {}, "docker": {}} for _ in range(3)]
        for series, sub in ({"phases": ""} if phases else FOLDERS).items():
            paths = []
            for i in range(1, 4):
                path = here / group / sub / f"trial-{i}"
                p, binary = preflight(path, group, series, i)
                info["machines"].append(dict(series=series, trial=i, kernel=p["kernel"], image=p["image"],
                    cpu=p["cpu"], idle=p["windows"][-1]["idle"], binary=binary, attempt=p["attempt"]))
                if phases:
                    info["diagnostics"].append(diagnostic(path))
                    second, _ = preflight(path, group, series, i, "long-preflight.json")
                    require({k: val for k, val in p.items() if k != "windows"} ==
                            {k: val for k, val in second.items() if k != "windows"}, path)
                    info.setdefault("long", []).append(diagnostic(path, "long.json", 2, 6400))
                    continue
                nonce, observations = trial(path, p, binary, series)
                require(nonce and nonce not in nonces, path)
                nonces.add(nonce)
                paths.append(path)
                for peer, measurements in round_values(observations, series).items():
                    require(len(measurements) == (44 if series == "short" else 40), path)
                    info["rounds"][i-1][peer].update(measurements)
                if series == "kiri":
                    rows = read(path / "throughput.json")["blocks"]
                    for block in rows:
                        if block["level"] == 1 and block["workload"] == "true":
                            info["over10"][block["engine"]] += sum(t > 10 for t in block["raw_ms"])
                    info["target"].append({b["engine"]: max(b["raw_ms"]) for b in rows
                                           if b["level"] == 1 and b["workload"] == "true"})
            if phases:
                continue
            for peer, scores in prior["scores"](series, paths).items():
                info["scores"][peer] = [a+b for a, b in zip(info["scores"][peer], scores)]
            if group == "fixed":
                setup = read(here / group / sub / "setup.json")
                require(setup["bolt_sha256"] == binary and setup["source_commit"] == COMMIT
                        and setup["versions"] == VERSIONS and setup["layer"] == prior["LAYER"]
                        and all(read(p / "throughput.json")["host"] == setup["host"] for p in paths), sub)
                calc = prior["short_jobs"](paths) if series == "short" else prior["sustained"](paths, series)
                require(calc == read(here / group / sub / "summary.json"), sub)
        # Verify the recorded CPU allocation and keep every measured VM.
        other_cpu = {'fixed': [('docker', 1), ('kiri', 3)], 'repeat': [], 'paired': []}
        for machine in info["machines"]:
            alternate = (machine["series"], machine["trial"]) in other_cpu[group]
            expected = {"CPU implementer": "0x41", "CPU architecture": "8", "CPU variant": "0x0",
                        "CPU part": "0xd84" if alternate else "0xd49",
                        "CPU revision": "1" if alternate else "0"}
            require(machine["cpu"] == expected and machine["binary"] == BINARY, machine)
        if group == "fixed":
            info["docker_by_cpu"] = {}
            for part in sorted({m["cpu"]["CPU part"] for m in info["machines"] if m["series"] == "docker"}):
                paths = [here / group / FOLDERS["docker"] / f'trial-{m["trial"]}'
                         for m in info["machines"] if m["series"] == "docker" and m["cpu"]["CPU part"] == part]
                blocks = [check_sustained.read_guest(path, "docker")[3] for path in paths]
                comparisons = list(check_sustained.comparisons(blocks, "docker"))
                require(len(comparisons) == 40, part)
                info["docker_by_cpu"][part] = sum(row[-1] for row in comparisons)
    for peer in ("kiri", "docker"):
        rounds = [row[peer] for group in ("fixed", "repeat") for row in report[group]["rounds"]]
        require(all(len(row) == 84 and row.keys() == rounds[0].keys() for row in rounds), peer)
        wins = [{metric for metric, (a, b) in row.items()
                 if (a > b if "jobs_per_sec" in metric else a < b)} for row in rounds]
        require([len(r) for r in wins] == report["fixed"]["scores"][peer] +
                report["repeat"]["scores"][peer], peer)
        report.setdefault("all_six", {})[peer] = len(set.intersection(*wins))
    paired = {}
    for build in ("dev.25", "source"):
        observations = [sample for path in sorted((here / "paired").glob("trial-*/phases.json"))
                        for block in read(path)["blocks"] if block["build"] == build
                        for sample in block["samples"]]
        require(len(observations) == 21600, "incomplete paired diagnostics")
        paired[build] = describe(observations)
        long = [sample for path in sorted((here / "paired").glob("trial-*/long.json"))
                for block in read(path)["blocks"] if block["build"] == build
                for sample in block["samples"]]
        require(len(long) == 38400, "incomplete long diagnostics")
        report["paired"].setdefault("long_pooled", {})[build] = describe(long)
    report["paired"]["pooled"] = paired
    return report


def check_local():
    """Recompute the local diagnostics independently of the hosted scores."""
    log = (HERE / "long-stream.txt").read_text().splitlines()
    require(any(line.split() == [BASELINE, "release"] for line in log), "local release")
    idle_checks = [float(line.split()[1]) for line in log if line.startswith("Preflight ")]
    require(len(idle_checks) >= 3 and all(0.95 <= t <= 1 for t in idle_checks), "local VM load")
    results = read(HERE / "mac-times.json")
    order = ["release", "steady", "pulse", "pulse", "steady", "release"]
    order += ["steady", "pulse", "release", "release", "pulse", "steady"]
    order += ["pulse", "release", "steady", "steady", "release", "pulse"]
    require([block["build"] for block in results] == order, "local order")
    lines = [line.split() for line in log if line.startswith("PROBE ")]
    require(len(lines) == len(order), "local summary")
    for block, row in zip(results, lines):
        times = sorted(block["raw_ms"])
        require(len(times) == 6400 and all(math.isfinite(t) and t > 0 for t in times), "local samples")
        stats = [statistics.median(times), times[6079], times[6335], times[-1]]
        rate = 6400 * 1e9 / block["elapsed_ns"]
        require(row == ["PROBE", block["build"], "1t6400", f"{rate:.0f}",
                        ",".join(f"{v:.3f}" for v in stats)], "local statistics")
    for name in ("release", "steady", "pulse"):
        pooled = sorted(t for r in results if r["build"] == name for t in r["raw_ms"])
        p99 = pooled[math.ceil(0.99 * len(pooled)) - 1]
        print(f"{name} local pooled p99 {p99:.3f} ms, max {pooled[-1]:.3f} ms")
    print("Verified 115,200 additional Mac-hosted job timings.")


def verify(args):
    inventory = sorted(f"{digest(p)}  {p.relative_to(HERE)}" for p in HERE.rglob("*")
                       if p.is_file() and p != HERE / "SHA256SUMS" and "__pycache__" not in p.parts)
    require(inventory == sorted((HERE / "SHA256SUMS").read_text().splitlines()), "checksum or file set changed")
    if args.archive:
        import tarfile
        require(digest(args.archive) == ARCHIVE, "archive digest mismatch")
        with tarfile.open(args.archive, "r:gz") as tar:
            with tar.extractfile("bolt-0.3.0-dev.25-linux-aarch64/bolt") as binary:
                require(sha256(binary.read()).hexdigest() == BASELINE, "engine digest mismatch")
        print("Verified published archive and extracted executable.")
    check_local()
    summary = compute(HERE)
    require(summary == read(HERE / "review.json"), "review mismatch")
    clean = True
    for group in ("fixed", "repeat"):
        print(group, summary[group]["scores"])
        clean &= all(n == 84 for scores in summary[group]["scores"].values() for n in scores)
    for series, sub in FOLDERS.items():
        report = read(HERE / "fixed" / sub / "summary.json")
        for samples in (report["peers"].values() if series == "short" else [report["samples"]]):
            clean &= all(row["bolt_ahead"] for item in samples.values() for row in item["comparisons"])
    print("Verified 280,800 scored jobs and 120,000 separate diagnostic jobs.")
    return clean


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--strict", action="store_true", help="also reject any tied or lost comparison")
    parser.add_argument("--archive", type=Path, help="also verify the dev.25 baseline archive and engine")
    args = parser.parse_args()
    sys.exit(int(not verify(args) and args.strict))
